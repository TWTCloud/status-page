use md5::{Digest, Md5};
use status_page::crypto::{Key, Secret};
use status_page::monitor::RadiusSpec;
use status_page::probe::{radius, Failure, ProbeCtx, ProbeResult, Verdict};
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::{sleep, timeout, Instant};

const USER: &str = "monitor";
const PASSWORD: &str = "fixture-password-spans-more-than-one-block";
const SHARED_SECRET: &[u8] = b"fixture-radius-key";
const REPLY_TEXT: &[u8] = b"fake-secret-in-the-reply";
const MESSAGE_AUTHENTICATOR: [u8; 18] = [80, 18, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const REPLY_BUDGET: Duration = Duration::from_secs(2);
const TIMEOUT_BUDGET: Duration = Duration::from_millis(150);

fn spec(port: u16) -> RadiusSpec {
    RadiusSpec {
        host: "127.0.0.1".into(),
        port,
        username: Some(Secret::new(USER)),
        password: Some(Secret::new(PASSWORD)),
        shared_secret: Some(Secret::new(std::str::from_utf8(SHARED_SECRET).unwrap())),
    }
}

// The fake peer builds the wire vectors from RFC 2865 and RFC 3579, using only
// the request Identifier and the unpredictable Request Authenticator as input.
fn hmac_md5(data: &[u8]) -> [u8; 16] {
    let mut inner = [0x36; 64];
    let mut outer = [0x5c; 64];
    for (index, key_byte) in SHARED_SECRET.iter().enumerate() {
        inner[index] ^= key_byte;
        outer[index] ^= key_byte;
    }
    let inner_hash = Md5::new().chain_update(inner).chain_update(data).finalize();
    Md5::new()
        .chain_update(outer)
        .chain_update(inner_hash)
        .finalize()
        .into()
}

fn packet(code: u8, id: u8, auth: &[u8], attributes: &[u8]) -> Vec<u8> {
    let length = u16::try_from(20 + attributes.len()).unwrap().to_be_bytes();
    let mut wire = vec![code, id, length[0], length[1]];
    wire.extend_from_slice(auth);
    wire.extend_from_slice(attributes);
    wire
}

fn response_authenticator(wire: &mut [u8]) {
    let digest = Md5::new().chain_update(&*wire).chain_update(SHARED_SECRET).finalize();
    wire[4..20].copy_from_slice(&digest);
}

fn signed_reply(code: u8, id: u8, auth: &[u8], attributes: &[u8], tags: &[usize]) -> Vec<u8> {
    let mut wire = packet(code, id, auth, attributes);
    let hmac = hmac_md5(&wire);
    for offset in tags {
        wire[*offset..*offset + 16].copy_from_slice(&hmac);
    }
    response_authenticator(&mut wire);
    wire
}

fn reply(code: u8, request: &[u8]) -> Vec<u8> {
    signed_reply(code, request[1], &request[4..20], &MESSAGE_AUTHENTICATOR, &[22])
}

async fn exchange(budget: Duration, respond: impl AsyncFnOnce(&UdpSocket, SocketAddr, &[u8])) -> ProbeResult {
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let spec = spec(server.local_addr().unwrap().port());
    let ctx = ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap();
    let (result, ()) = tokio::join!(radius::check(&spec, budget, &ctx), async {
        let mut wire = [0; 4096];
        let (size, peer) = timeout(REPLY_BUDGET, server.recv_from(&mut wire))
            .await
            .expect("probe did not send an Access-Request")
            .unwrap();
        assert!(size >= 20 && wire[0] == 1, "invalid Access-Request header");
        respond(&server, peer, &wire[..size]).await;
    });
    assert!(
        matches!(server.try_recv_from(&mut [0; 4096]), Err(e) if e.kind() == ErrorKind::WouldBlock),
        "probe sent more than one request"
    );
    result
}

fn assert_up(result: ProbeResult) {
    assert_eq!(result.verdict, Verdict::Up);
    assert!(result.msg == "ok", "success message was not sanitized");
    assert!(result.ping_ms.is_some());
    assert!(result.tls.is_none());
}

fn assert_down(result: ProbeResult, failure: Failure) {
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == failure.message(), "unexpected failure class");
    assert!(result.ping_ms.is_none());
    assert!(result.tls.is_none());
}

#[test]
fn validation_requires_all_three_secrets_and_checks_wire_limits() {
    let defaults: RadiusSpec = serde_json::from_str(r#"{"host":"example.com"}"#).unwrap();
    assert_eq!(defaults.port, 1812);
    let errors = radius::validate(&defaults).unwrap_err();
    for field in ["username", "password", "shared_secret"] {
        assert!(errors.iter().any(|error| error.field == field));
    }

    let mut input = spec(1812);
    input.username = Some(Secret::new("x".repeat(253)));
    input.password = Some(Secret::new("x".repeat(128)));
    assert!(radius::validate(&input).is_ok());
    input.username = Some(Secret::new("x".repeat(254)));
    input.password = Some(Secret::new("x".repeat(129)));
    input.shared_secret = Some(Secret::new(""));
    assert_eq!(radius::validate(&input).unwrap_err().len(), 3);
    assert!(radius::available());
}

#[tokio::test]
async fn authenticated_accept_is_up_and_reply_text_stays_private() {
    assert_up(
        exchange(REPLY_BUDGET, async |server, peer, request| {
            let mut attributes = MESSAGE_AUTHENTICATOR.to_vec();
            attributes.extend_from_slice(&[18, u8::try_from(REPLY_TEXT.len() + 2).unwrap()]);
            attributes.extend_from_slice(REPLY_TEXT);
            let response = signed_reply(2, request[1], &request[4..20], &attributes, &[22]);
            server.send_to(&response, peer).await.unwrap();
        })
        .await,
    );
}

#[tokio::test]
async fn authenticated_reject_is_down() {
    let result = exchange(REPLY_BUDGET, async |server, peer, request| {
        server.send_to(&reply(3, request), peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::AuthenticationFailed);
}

#[tokio::test]
async fn authenticated_challenge_is_down() {
    let result = exchange(REPLY_BUDGET, async |server, peer, request| {
        server.send_to(&reply(11, request), peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::AuthenticationFailed);
}

#[tokio::test]
async fn replies_from_another_peer_or_with_another_identifier_are_ignored() {
    assert_up(
        exchange(REPLY_BUDGET, async |server, peer, request| {
            let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            other.send_to(&reply(3, request), peer).await.unwrap();
            let wrong_id = signed_reply(
                3,
                request[1].wrapping_add(1),
                &request[4..20],
                &MESSAGE_AUTHENTICATOR,
                &[22],
            );
            server.send_to(&wrong_id, peer).await.unwrap();
            sleep(Duration::from_millis(20)).await;
            server.send_to(&reply(2, request), peer).await.unwrap();
        })
        .await,
    );
}

#[tokio::test]
async fn invalid_response_authenticator_times_out() {
    let result = exchange(TIMEOUT_BUDGET, async |server, peer, request| {
        let mut response = reply(2, request);
        response[4] ^= 1;
        server.send_to(&response, peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::Timeout);
}

#[tokio::test]
async fn invalid_message_authenticator_times_out() {
    let result = exchange(TIMEOUT_BUDGET, async |server, peer, request| {
        let mut response = reply(2, request);
        response[22] ^= 1;
        response[4..20].copy_from_slice(&request[4..20]);
        response_authenticator(&mut response);
        server.send_to(&response, peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::Timeout);
}

#[tokio::test]
async fn absent_message_authenticator_times_out() {
    let result = exchange(TIMEOUT_BUDGET, async |server, peer, request| {
        let response = signed_reply(2, request[1], &request[4..20], &[], &[]);
        server.send_to(&response, peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::Timeout);
}

#[tokio::test]
async fn duplicated_message_authenticator_times_out() {
    let result = exchange(TIMEOUT_BUDGET, async |server, peer, request| {
        let duplicates = [MESSAGE_AUTHENTICATOR, MESSAGE_AUTHENTICATOR].concat();
        let signed = signed_reply(2, request[1], &request[4..20], &duplicates, &[22, 40]);
        server.send_to(&signed, peer).await.unwrap();
        // A second occurrence with the wrong length must also count as invalid.
        let mut wrong_length = MESSAGE_AUTHENTICATOR.to_vec();
        wrong_length.extend_from_slice(&[80, 3, 0]);
        let signed = signed_reply(2, request[1], &request[4..20], &wrong_length, &[22]);
        server.send_to(&signed, peer).await.unwrap();
    })
    .await;
    assert_down(result, Failure::Timeout);
}

#[tokio::test]
async fn malformed_attribute_lengths_are_ignored_before_using_a_reply() {
    assert_up(
        exchange(REPLY_BUDGET, async |server, peer, request| {
            for malformed in [&[18, 0][..], &[18, 1], &[18, 9, 0], &[18]] {
                let mut attributes = MESSAGE_AUTHENTICATOR.to_vec();
                attributes.extend_from_slice(malformed);
                let response = signed_reply(3, request[1], &request[4..20], &attributes, &[22]);
                server.send_to(&response, peer).await.unwrap();
            }
            server.send_to(&reply(2, request), peer).await.unwrap();
        })
        .await,
    );
}

#[tokio::test]
async fn silence_ends_at_the_original_deadline_after_one_request() {
    let start = Instant::now();
    let result = exchange(TIMEOUT_BUDGET, async |_, _, _| {}).await;
    let elapsed = start.elapsed();
    assert_down(result, Failure::Timeout);
    assert!(elapsed >= TIMEOUT_BUDGET);
    assert!(elapsed < TIMEOUT_BUDGET + Duration::from_secs(1));
}

#[tokio::test]
async fn pap_request_matches_the_independent_wire_vector() {
    assert_up(
        exchange(REPLY_BUDGET, async |server, peer, request| {
            // RFC 2865 §5.2: each new mask uses the previous ciphertext block.
            let mut previous = request[4..20].to_vec();
            let mut expected = Vec::new();
            for plaintext in PASSWORD.as_bytes().chunks(16) {
                let mask = Md5::new()
                    .chain_update(SHARED_SECRET)
                    .chain_update(&previous)
                    .finalize();
                previous = mask
                    .iter()
                    .enumerate()
                    .map(|(index, byte)| byte ^ plaintext.get(index).copied().unwrap_or(0))
                    .collect();
                expected.extend_from_slice(&previous);
            }

            let mut attributes = vec![1, u8::try_from(USER.len() + 2).unwrap()];
            attributes.extend_from_slice(USER.as_bytes());
            attributes.extend_from_slice(&[2, u8::try_from(expected.len() + 2).unwrap()]);
            attributes.extend_from_slice(&expected);
            attributes.extend_from_slice(&[32, 13]);
            attributes.extend_from_slice(b"status-page");
            let offset = 20 + attributes.len() + 2;
            attributes.extend_from_slice(&MESSAGE_AUTHENTICATOR);
            let mut wire = packet(1, request[1], &request[4..20], &attributes);
            let hmac = hmac_md5(&wire);
            wire[offset..offset + 16].copy_from_slice(&hmac);
            assert!(wire == request, "Access-Request did not match the RFC wire vector");
            server.send_to(&reply(2, request), peer).await.unwrap();
        })
        .await,
    );
}
