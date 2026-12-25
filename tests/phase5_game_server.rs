use status_page::crypto::Key;
use status_page::monitor::{GameProtocol, GameServerSpec};
use status_page::probe::{game_server, Failure, ProbeCtx, ProbeResult, Verdict};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

const BUDGET: Duration = Duration::from_secs(3);
const SHORT: Duration = Duration::from_millis(150);
const QUERY: &[u8] = b"\xff\xff\xff\xffTSource Engine Query\0";
const CHALLENGE: &[u8] = b"\xff\xff\xff\xffA\x01\x02\x03\x04";
const INFO: &[u8] = b"\xff\xff\xff\xffI\x11Fixture server\0";

async fn check(protocol: GameProtocol, port: u16, budget: Duration) -> ProbeResult {
    let spec = GameServerSpec {
        host: "127.0.0.1".into(),
        port,
        protocol,
    };
    game_server::check(&spec, budget, &ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap()).await
}

/// Send each reply in turn and return the requests.
async fn source(replies: &[&[u8]], budget: Duration) -> (ProbeResult, Vec<Vec<u8>>) {
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = peer.local_addr().unwrap().port();
    let serve = async {
        let mut requests = Vec::new();
        for reply in replies {
            let mut request = [0; 64];
            let (size, client) = peer.recv_from(&mut request).await.unwrap();
            requests.push(request[..size].to_vec());
            peer.send_to(reply, client).await.unwrap();
        }
        requests
    };
    tokio::join!(check(GameProtocol::Source, port, budget), serve)
}

async fn minecraft(reply: Vec<u8>) -> (ProbeResult, Vec<u8>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let serve = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        // The handshake for this host takes 20 bytes, and the status request 2.
        let mut request = vec![0; 22];
        stream.read_exact(&mut request).await.unwrap();
        stream.write_all(&reply).await.unwrap();
        request
    };
    tokio::join!(check(GameProtocol::Minecraft, port, BUDGET), serve)
}

fn status_packet(text: &str) -> Vec<u8> {
    let varint = |value: usize| [(value & 0x7f) as u8 | 0x80, (value >> 7) as u8];
    let mut packet = varint(text.len() + 3).to_vec();
    packet.push(0);
    packet.extend(varint(text.len()));
    packet.extend(text.as_bytes());
    packet
}

#[tokio::test]
async fn source_query_answers_the_challenge() {
    let (result, requests) = source(&[CHALLENGE, INFO], BUDGET).await;
    assert_eq!((result.verdict, result.msg.as_str()), (Verdict::Up, "ok"));
    assert_eq!(requests, [QUERY.to_vec(), [QUERY, &[1, 2, 3, 4]].concat()]);

    let (result, _) = source(&[INFO], BUDGET).await;
    assert_eq!(result.verdict, Verdict::Up);
}

#[tokio::test]
async fn unusable_source_replies_are_down() {
    for replies in [
        vec![b"fixture-reply".as_slice()],
        vec![b"\xff\xff\xff\xff".as_slice()],
        vec![b"\xff\xff\xff\xffA\x01".as_slice()],
        vec![CHALLENGE; 4],
    ] {
        let (result, _) = source(&replies, BUDGET).await;
        assert_eq!(result, Failure::UnexpectedReply.result());
    }
    let (result, _) = source(&[], SHORT).await;
    assert_eq!(result, Failure::Timeout.result());
}

#[tokio::test]
async fn minecraft_status_is_read() {
    let text = format!(
        r#"{{"version":{{"name":"fixture"}},"description":"{}"}}"#,
        "x".repeat(200)
    );
    let (result, request) = minecraft(status_packet(&text)).await;
    assert_eq!((result.verdict, result.msg.as_str()), (Verdict::Up, "ok"));
    assert_eq!(request[..7], [19, 0, 0xff, 0xff, 0xff, 0xff, 0x0f]);
    assert_eq!(&request[7..17], b"\x09127.0.0.1");
    assert_eq!(request[19..], [1, 1, 0]);
}

#[tokio::test]
async fn unusable_minecraft_replies_are_down() {
    for reply in [
        b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec(),
        status_packet(&format!("\"{}\"", "x".repeat(200))),
        vec![0xff; 16],
    ] {
        let (result, _) = minecraft(reply).await;
        assert_eq!(result, Failure::UnexpectedReply.result());
    }
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let result = check(GameProtocol::Minecraft, port, BUDGET).await;
    assert_eq!(result, Failure::ConnectionRefused.result());
}
