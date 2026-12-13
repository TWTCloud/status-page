//! PAP over UDP for trusted networks with Message-Authenticator support.

use super::{Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::crypto::Secret;
use crate::monitor::{FieldError, RadiusSpec};
use md5::{Digest, Md5};
use radius_tokio::{
    attributes, authenticator,
    header::{Code, Header, MAX_PACKET_LEN},
    message_authenticator::{self, Verification},
    PacketBuffer,
};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use zeroize::Zeroizing;

const USER_NAME: u8 = 1;
const USER_PASSWORD: u8 = 2;
const NAS_IDENTIFIER: u8 = 32;
const MAX_USERNAME_LEN: usize = 253;
const MAX_PASSWORD_LEN: usize = 128;
const MAX_SHARED_SECRET_LEN: usize = 4096;

pub const fn available() -> bool {
    true
}

pub fn validate(spec: &RadiusSpec) -> Result<(), Vec<FieldError>> {
    let errors: Vec<_> = [
        ("username", secret_bytes(spec.username.as_ref(), MAX_USERNAME_LEN)),
        ("password", secret_bytes(spec.password.as_ref(), MAX_PASSWORD_LEN)),
        (
            "shared_secret",
            secret_bytes(spec.shared_secret.as_ref(), MAX_SHARED_SECRET_LEN),
        ),
    ]
    .into_iter()
    .filter(|(_, value)| value.is_none())
    .map(|(field, _)| FieldError::invalid(field))
    .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub async fn check(spec: &RadiusSpec, timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    match deadline.run(probe(spec, deadline)).await {
        Ok(Ok(ping_ms)) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(ping_ms),
            tls: None,
        },
        Ok(Err(failure)) | Err(failure) => failure.result(),
    }
}

fn secret_bytes(secret: Option<&Secret>, max_len: usize) -> Option<&[u8]> {
    let bytes = secret?.expose().as_bytes();
    (!bytes.is_empty() && bytes.len() <= max_len && !bytes.contains(&0)).then_some(bytes)
}

async fn probe(spec: &RadiusSpec, deadline: Deadline) -> Result<u32, Failure> {
    let required = Failure::AuthenticationFailed;
    let username = secret_bytes(spec.username.as_ref(), MAX_USERNAME_LEN).ok_or(required)?;
    let password = secret_bytes(spec.password.as_ref(), MAX_PASSWORD_LEN).ok_or(required)?;
    let secret = secret_bytes(spec.shared_secret.as_ref(), MAX_SHARED_SECRET_LEN).ok_or(required)?;

    let addresses = deadline.resolve(&spec.host, spec.port).await?;
    let socket = connect(&addresses, deadline).await?;
    let mut random = [0; 17];
    aws_lc_rs::rand::fill(&mut random).map_err(|_| Failure::UnexpectedReply)?;
    let [identifier, request_authenticator @ ..] = random;
    let request = access_request(identifier, &request_authenticator, username, password, secret)?;
    let wire = request.as_bytes();
    let sent = deadline
        .run(socket.send(wire))
        .await?
        .map_err(|_| Failure::UnexpectedReply)?;
    if sent != wire.len() {
        return Err(Failure::UnexpectedReply);
    }

    let mut reply = [0; MAX_PACKET_LEN];
    loop {
        let size = deadline
            .run(socket.recv(&mut reply))
            .await?
            .map_err(|_| Failure::UnexpectedReply)?;
        match authenticated_code(&reply[..size], identifier, &request_authenticator, secret) {
            Some(Code::ACCESS_ACCEPT) => return Ok(deadline.elapsed_ms()),
            Some(Code::ACCESS_REJECT | Code::ACCESS_CHALLENGE) => return Err(Failure::AuthenticationFailed),
            Some(_) => return Err(Failure::UnexpectedReply),
            None => {}
        }
    }
}

async fn connect(addresses: &[SocketAddr], deadline: Deadline) -> Result<UdpSocket, Failure> {
    // Try other resolved addresses only if the socket cannot be connected.
    // Once connected, the kernel filters the peer and we send exactly once.
    for &peer in addresses {
        let local = if peer.is_ipv4() {
            SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
        } else {
            SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
        };
        let Ok(socket) = deadline.run(UdpSocket::bind(local)).await? else {
            continue;
        };
        if deadline.run(socket.connect(peer)).await?.is_ok() {
            return Ok(socket);
        }
    }
    Err(Failure::UnexpectedReply)
}

fn access_request(
    identifier: u8,
    request_authenticator: &[u8; 16],
    username: &[u8],
    password: &[u8],
    secret: &[u8],
) -> Result<PacketBuffer, Failure> {
    // RFC 2865 §5.2 pads the password and uses the previous ciphertext block
    // to derive each mask after the first. Validation caps the input at 128 bytes.
    let mut padded = Zeroizing::new([0; MAX_PASSWORD_LEN]);
    let ciphertext = &mut padded[..password.len().next_multiple_of(16)];
    ciphertext[..password.len()].copy_from_slice(password);
    let mut previous = *request_authenticator;
    let (blocks, _) = ciphertext.as_chunks_mut::<16>();
    for block in blocks {
        let mask = Md5::new().chain_update(secret).chain_update(previous).finalize();
        for (byte, mask_byte) in block.iter_mut().zip(mask.iter()) {
            *byte ^= mask_byte;
        }
        previous = *block;
    }

    let codec_failure = |_| Failure::UnexpectedReply;
    let mut packet = PacketBuffer::new(Code::ACCESS_REQUEST, identifier);
    packet.add_attribute(USER_NAME, username).map_err(codec_failure)?;
    packet.add_attribute(USER_PASSWORD, ciphertext).map_err(codec_failure)?;
    // RFC 2865 §4.1 requires a NAS identifier or address.
    packet
        .add_attribute(NAS_IDENTIFIER, b"status-page")
        .map_err(codec_failure)?;
    packet
        .seal_as_random_authenticator_request(request_authenticator, secret)
        .map_err(codec_failure)
}

fn authenticated_code(wire: &[u8], identifier: u8, request_authenticator: &[u8; 16], secret: &[u8]) -> Option<Code> {
    let (header, attrs) = Header::parse(wire).ok()?;
    if header.identifier != identifier {
        return None;
    }

    // Validate the entire TLV sequence. The library's authenticator scan
    // only counts well-formed slots, so reject wrong-length slots explicitly.
    for attribute in attributes::iter(attrs) {
        let attribute = attribute.ok()?;
        if attribute.attribute_type() == message_authenticator::TYPE
            && attribute.wire_len() != message_authenticator::TLV_LEN
        {
            return None;
        }
    }

    // Bytes beyond the declared length are UDP padding under RFC 2865.
    let packet = &wire[..usize::from(header.length)];
    (authenticator::verify_response(packet, request_authenticator, secret)
        && message_authenticator::verify(packet, request_authenticator, secret) == Verification::Valid)
        .then_some(header.code)
}
