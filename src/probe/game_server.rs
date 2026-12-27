//! Status queries that game servers answer to anyone, without joining a game.

use super::{connect_udp, Deadline, Failure, ProbeCtx, ProbeResult, Verdict};
use crate::monitor::{FieldError, GameProtocol, GameServerSpec};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SOURCE_PREFIX: [u8; 4] = [0xff; 4];
const SOURCE_REQUEST: &[u8] = b"\xff\xff\xff\xffTSource Engine Query\0";
const SOURCE_CHALLENGE: u8 = b'A';
const SOURCE_INFO: u8 = b'I';
const GOLDSOURCE_INFO: u8 = b'm';
const MAX_CHALLENGES: usize = 3;
const MAX_DATAGRAM: usize = 4096;
/// The protocol caps the status text at 32767 characters.
const MAX_STATUS_LEN: usize = 256 * 1024;

pub const fn available() -> bool {
    true
}

pub fn validate(_spec: &GameServerSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

pub async fn check(spec: &GameServerSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    let deadline = Deadline::new(timeout);
    let answer = deadline
        .run(async {
            match spec.protocol {
                GameProtocol::Source => source(spec, deadline, ctx).await,
                GameProtocol::Minecraft => minecraft(spec, deadline, ctx).await,
            }
        })
        .await;
    match answer {
        Ok(Ok(())) => ProbeResult {
            verdict: Verdict::Up,
            msg: "ok".into(),
            ping_ms: Some(deadline.elapsed_ms()),
            tls: None,
        },
        Ok(Err(failure)) | Err(failure) => failure.result(),
    }
}

async fn source(spec: &GameServerSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<(), Failure> {
    let addresses = ctx.resolve(deadline, &spec.host, spec.port).await?;
    let socket = connect_udp(&addresses, deadline).await?;
    let mut request = SOURCE_REQUEST.to_vec();
    let mut reply = [0; MAX_DATAGRAM];
    for _ in 0..=MAX_CHALLENGES {
        socket.send(&request).await.map_err(|error| Failure::from_io(&error))?;
        let size = socket
            .recv(&mut reply)
            .await
            .map_err(|error| Failure::from_io(&error))?;
        let Some((kind, content)) = reply[..size].strip_prefix(&SOURCE_PREFIX).and_then(<[u8]>::split_first) else {
            return Err(Failure::UnexpectedReply);
        };
        match (*kind, content) {
            (SOURCE_INFO | GOLDSOURCE_INFO, _) => return Ok(()),
            (SOURCE_CHALLENGE, challenge) if challenge.len() == 4 => {
                request.truncate(SOURCE_REQUEST.len());
                request.extend_from_slice(challenge);
            }
            _ => return Err(Failure::UnexpectedReply),
        }
    }
    Err(Failure::UnexpectedReply)
}

async fn minecraft(spec: &GameServerSpec, deadline: Deadline, ctx: &ProbeCtx) -> Result<(), Failure> {
    let addresses = ctx.resolve(deadline, &spec.host, spec.port).await?;
    let mut stream = TcpStream::connect(addresses.as_slice())
        .await
        .map_err(|error| Failure::from_io(&error))?;
    stream
        .write_all(&minecraft_request(&spec.host, spec.port))
        .await
        .map_err(|error| Failure::from_io(&error))?;
    let status = minecraft_status(&mut stream)
        .await
        .map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => Failure::UnexpectedReply,
            _ => Failure::from_io(&error),
        })?;
    let status: serde_json::Value = serde_json::from_slice(&status).map_err(|_| Failure::UnexpectedReply)?;
    if status["version"].is_object() {
        Ok(())
    } else {
        Err(Failure::UnexpectedReply)
    }
}

/// Handshake towards the status state, then the empty status request.
fn minecraft_request(host: &str, port: u16) -> Vec<u8> {
    // Protocol version -1: the client only asks which version runs.
    let mut handshake = vec![0, 0xff, 0xff, 0xff, 0xff, 0x0f];
    push_varint(&mut handshake, host.len());
    handshake.extend_from_slice(host.as_bytes());
    handshake.extend_from_slice(&port.to_be_bytes());
    handshake.push(1);
    let mut request = Vec::new();
    push_varint(&mut request, handshake.len());
    request.extend_from_slice(&handshake);
    request.extend_from_slice(&[1, 0]);
    request
}

async fn minecraft_status(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let packet_len = read_varint(stream).await?;
    let packet_id = read_varint(stream).await?;
    let status_len = read_varint(stream).await?;
    if packet_id != 0 || status_len > MAX_STATUS_LEN || status_len >= packet_len {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut status = vec![0; status_len];
    stream.read_exact(&mut status).await?;
    Ok(status)
}

fn push_varint(output: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        output.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    output.push(value as u8);
}

async fn read_varint(stream: &mut (impl AsyncRead + Unpin)) -> io::Result<usize> {
    let mut value = 0;
    for shift in [0, 7, 14] {
        let byte = stream.read_u8().await?;
        value |= usize::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    // Longer numbers describe packets above the accepted size.
    Err(io::ErrorKind::InvalidData.into())
}
