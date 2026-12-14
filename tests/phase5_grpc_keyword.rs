use status_page::crypto::{Key, Secret};
use status_page::monitor::{Endpoint, GrpcKeywordSpec, GrpcSchema, TlsMode};
use status_page::probe::{grpc_keyword, Failure, ProbeCtx, ProbeResult, Verdict};
use std::net::Ipv4Addr;
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(3);
const REQUEST: &str = r#"{"note":"fixture-request-secret"}"#;
const PROTO: &str = r#"
    syntax = "proto3";
    package fixture;
    message Request { string note = 1; }
    message Reply { string text = 1; }
    service Check {
        rpc Unary(Request) returns (Reply);
        rpc Stream(Request) returns (stream Reply);
        rpc Upload(stream Request) returns (Reply);
    }
"#;

fn spec(port: u16) -> GrpcKeywordSpec {
    GrpcKeywordSpec {
        address: Endpoint {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port,
        },
        service: "fixture.Check".into(),
        method: "Unary".into(),
        tls: TlsMode::Plain,
        schema: GrpcSchema::ProtoFiles {
            files: [("check.proto".into(), PROTO.into())].into(),
        },
        keyword: "matching-word".into(),
        inverted: false,
        request: Some(Secret::new(REQUEST)),
        authorization: None,
    }
}

fn ctx() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[7; 32])).unwrap()
}

fn assert_down(result: &ProbeResult, failure: Failure) {
    assert_eq!(result.verdict, Verdict::Down);
    assert!(result.msg == failure.message(), "unexpected failure classification");
    assert_eq!(result.ping_ms, None);
}

#[cfg(not(feature = "probe-grpc-keyword"))]
#[tokio::test]
async fn unavailable_without_the_feature() {
    assert!(!grpc_keyword::available());
    let result = grpc_keyword::check(&spec(50051), BUDGET, &ctx()).await;
    assert_down(&result, Failure::Unavailable);
    assert_eq!(result.tls, None);
}

#[cfg(feature = "probe-grpc-keyword")]
mod enabled {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use prost_reflect::prost::Message;
    use prost_reflect::prost_types::FileDescriptorSet;
    use protox::file::File;
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    async fn assert_invalid(spec: &GrpcKeywordSpec, field: &str) {
        let errors = grpc_keyword::validate(spec).expect_err("configuration accepted");
        assert!(errors.iter().any(|error| error.field == field));
        let result = grpc_keyword::check(spec, BUDGET, &ctx()).await;
        assert_down(&result, Failure::InvalidConfiguration);
        assert!(result.tls.is_none());
    }

    fn sources(files: impl IntoIterator<Item = (String, String)>) -> GrpcSchema {
        GrpcSchema::ProtoFiles {
            files: files.into_iter().collect(),
        }
    }

    #[tokio::test]
    async fn invalid_schema_method_and_request_never_connect() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let base = spec(listener.local_addr().unwrap().port());

        let mut bad = base.clone();
        bad.schema = GrpcSchema::DescriptorSet { data: "%%%".into() };
        assert_invalid(&bad, "schema").await;

        bad.schema = sources([("syntax.proto".into(), "message {".into())]);
        assert_invalid(&bad, "schema").await;

        for name in ["Absent", "Stream", "Upload"] {
            let mut bad = base.clone();
            bad.method = name.into();
            assert_invalid(&bad, "grpc_method").await;
        }

        let mut bad = base.clone();
        bad.service = "fixture.Absent".into();
        assert_invalid(&bad, "service").await;

        for request in [r#"{"note":7}"#, r#"{"note":"valid"}{}"#, r#"{"unknown":7}"#] {
            let mut bad = base.clone();
            bad.request = Some(Secret::new(request));
            assert_invalid(&bad, "request").await;
        }

        let mut bad = base;
        bad.authorization = Some(Secret::new("bad\nmetadata"));
        assert_invalid(&bad, "authorization").await;

        assert!(timeout(Duration::from_millis(50), listener.accept()).await.is_err());
    }

    #[tokio::test]
    async fn rejects_external_imports_and_schema_limits() {
        let mut spec = spec(50051);
        for import in ["missing.proto", "../check.proto", "https://example.com/check.proto"] {
            spec.schema = sources([(
                "check.proto".into(),
                format!(r#"syntax = "proto3"; import "{import}";"#),
            )]);
            assert_invalid(&spec, "schema").await;
        }

        spec.schema = sources([("check.proto".into(), format!("{PROTO}{}", " ".repeat(256 * 1024)))]);
        assert_invalid(&spec, "schema").await;

        spec.schema = sources((0..33).map(|i| (format!("f{i}.proto"), PROTO.into())));
        assert_invalid(&spec, "schema").await;

        spec.schema = sources((0..25).map(|i| {
            let source = if i < 24 {
                format!(r#"syntax = "proto3"; import "f{}.proto";"#, i + 1)
            } else {
                PROTO.into()
            };
            (format!("f{i}.proto"), source)
        }));
        assert_invalid(&spec, "schema").await;

        let nested = (0..40).map(|i| format!("message M{i} {{")).collect::<String>();
        spec.schema = sources([("check.proto".into(), format!("{PROTO}{nested}{}", "}".repeat(40)))]);
        assert_invalid(&spec, "schema").await;
    }

    #[test]
    fn resolves_supplied_and_builtin_imports_in_both_formats() {
        let model = r#"syntax = "proto3";
            package fixture;
            import "google/protobuf/timestamp.proto";
            message Request { google.protobuf.Timestamp timestamp = 1; }
            message Reply { string text = 1; }"#;
        let service = r#"syntax = "proto3";
            package fixture;
            import "model.proto";
            service Check { rpc Unary(Request) returns (Reply); }"#;

        let mut spec = spec(50051);
        spec.request = Some(Secret::new(r#"{"timestamp":"2020-01-02T03:04:05Z"}"#));
        let files = [("check.proto", service), ("model.proto", model)];
        spec.schema = sources(files.map(|(name, contents)| (name.into(), contents.into())));
        assert!(grpc_keyword::validate(&spec).is_ok());

        let file = files
            .map(|(name, contents)| {
                File::from_source(name, contents)
                    .unwrap()
                    .file_descriptor_proto()
                    .clone()
            })
            .into();
        let data = STANDARD.encode(FileDescriptorSet { file }.encode_to_vec());
        spec.schema = GrpcSchema::DescriptorSet { data };
        assert!(grpc_keyword::validate(&spec).is_ok());
    }

    use http_body::{Body, Frame};
    use hyper::body::Incoming;
    use hyper::server::conn::http2;
    use hyper::service::service_fn;
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use prost_reflect::bytes::{BufMut, Bytes, BytesMut};
    use rustls::ServerConfig;
    use status_page::probe::{tls, TlsInfo};
    use std::task::{Context, Poll};
    use std::{collections::VecDeque, convert::Infallible, future::poll_fn, pin::Pin, sync::Arc};
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::task::JoinHandle;
    use tokio::time::Instant;
    use tokio_rustls::TlsAcceptor;
    use tonic::{Code, Status};

    const AUTHORIZATION: &str = "Bearer fixture-authorization-secret";
    const REPLY: &str = "matching-word fixture-response-secret";
    const PEER_SECRET: &str = "fixture-status-secret";

    #[derive(Clone, Copy)]
    enum Ending {
        Status(Code),
        Missing,
        Stalled,
        InvalidDetails,
    }

    struct Peer {
        port: u16,
        task: JoinHandle<()>,
    }

    impl Peer {
        async fn start(ending: Ending, text: &str, tls: Option<ServerConfig>, authorized: bool) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let text = text.to_owned();
            let task = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                if let Some(tls) = tls {
                    if let Ok(socket) = TlsAcceptor::from(Arc::new(tls)).accept(socket).await {
                        serve(socket, text, ending, authorized).await;
                    }
                } else {
                    serve(socket, text, ending, authorized).await;
                }
            });
            Self { port, task }
        }

        async fn closed(self, by: Instant) {
            tokio::time::timeout_at(by, self.task).await.unwrap().unwrap();
        }
    }

    #[derive(Clone, PartialEq, Message)]
    #[prost(prost_path = "prost_reflect::prost")]
    struct Payload {
        #[prost(string, tag = "1")]
        text: String,
    }

    struct ReplyBody {
        frames: VecDeque<Frame<Bytes>>,
        stall: bool,
    }

    impl Body for ReplyBody {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            match self.frames.pop_front() {
                Some(frame) => Poll::Ready(Some(Ok(frame))),
                None if self.stall => Poll::Pending,
                None => Poll::Ready(None),
            }
        }

        fn is_end_stream(&self) -> bool {
            self.frames.is_empty() && !self.stall
        }
    }

    async fn serve(
        socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        text: String,
        ending: Ending,
        authorized: bool,
    ) {
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let witnessed = called.clone();
        let reply = service_fn(move |request| respond(request, text.clone(), ending, authorized, witnessed.clone()));
        let _ = http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(socket), reply)
            .await;
        assert!(
            called.load(std::sync::atomic::Ordering::Relaxed),
            "fixture did not receive a valid call"
        );
    }

    async fn respond(
        request: http::Request<Incoming>,
        text: String,
        ending: Ending,
        authorized: bool,
        called: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<http::Response<ReplyBody>, Infallible> {
        assert_eq!(request.uri().path(), "/fixture.Check/Unary");
        assert_eq!(request.method(), http::Method::POST);
        let auth = request.headers().get("authorization").map(http::HeaderValue::as_bytes);
        assert!(auth == authorized.then_some(AUTHORIZATION.as_bytes()));
        let limit = request.headers()["grpc-timeout"].to_str().unwrap();
        assert!(limit.len() >= 2 && limit[..limit.len() - 1].parse::<u64>().unwrap() > 0);
        let mut incoming = request.into_body();
        let mut bytes = BytesMut::new();
        while let Some(frame) = poll_fn(|cx| Pin::new(&mut incoming).poll_frame(cx)).await {
            if let Ok(data) = frame.unwrap().into_data() {
                bytes.extend_from_slice(&data);
            }
        }
        let expected = Payload {
            text: "fixture-request-secret".into(),
        };
        assert!(bytes.as_ref() == grpc_frame(expected).as_ref());
        called.store(true, std::sync::atomic::Ordering::Relaxed);

        let mut frames = VecDeque::from([Frame::data(grpc_frame(Payload { text }))]);
        if !matches!(ending, Ending::Missing | Ending::Stalled) {
            let mut fields = http::HeaderMap::new();
            let mut metadata = tonic::metadata::MetadataMap::new();
            metadata.insert("fixture-trailer", "fixture-trailer-secret".parse().unwrap());
            let code = match ending {
                Ending::Status(code) => code,
                _ => Code::Ok,
            };
            Status::with_details_and_metadata(
                code,
                PEER_SECRET,
                Bytes::from_static(b"fixture-status-details"),
                metadata,
            )
            .add_header(&mut fields)
            .unwrap();
            if matches!(ending, Ending::InvalidDetails) {
                fields.insert(
                    "grpc-status-details-bin",
                    http::HeaderValue::from_static("fixture-invalid-details!%"),
                );
            }
            frames.push_back(Frame::trailers(fields));
        }
        Ok(http::Response::builder()
            .header("content-type", "application/grpc")
            .body(ReplyBody {
                frames,
                stall: matches!(ending, Ending::Stalled),
            })
            .unwrap())
    }

    fn grpc_frame(payload: Payload) -> Bytes {
        let mut frame = BytesMut::new();
        frame.put_u8(0);
        frame.put_u32(payload.encoded_len() as u32);
        payload.encode(&mut frame).unwrap();
        frame.freeze()
    }

    fn assert_up(result: &ProbeResult) {
        assert_eq!(result.verdict, Verdict::Up);
        assert!(result.msg == "ok", "unexpected success message");
        assert!(result.ping_ms.is_some());
    }

    #[tokio::test]
    async fn matches_the_json_keyword_and_its_inverse() {
        for (inverted, keyword, up) in [
            (false, "matching-word", true),
            (false, "absent-word", false),
            (true, "absent-word", true),
            (true, "matching-word", false),
            (false, r#""text":"matching"#, true),
        ] {
            let peer = Peer::start(Ending::Status(Code::Ok), REPLY, None, true).await;
            let mut spec = spec(peer.port);
            spec.keyword = keyword.into();
            spec.inverted = inverted;
            spec.authorization = Some(Secret::new(AUTHORIZATION));
            let result = grpc_keyword::check(&spec, BUDGET, &ctx()).await;
            if up {
                assert_up(&result);
            } else {
                assert_down(&result, Failure::ConditionMismatch);
            }
            assert!(result.tls.is_none());
            peer.closed(Instant::now() + BUDGET).await;
        }
    }

    #[tokio::test]
    async fn classifies_final_status_without_reply_or_trailer_text() {
        for (code, failure) in [
            (Code::Unauthenticated, Failure::AuthenticationFailed),
            (Code::PermissionDenied, Failure::AuthenticationFailed),
            (Code::Internal, Failure::UnexpectedReply),
            (Code::DeadlineExceeded, Failure::Timeout),
        ] {
            let peer = Peer::start(Ending::Status(code), REPLY, None, false).await;
            let result = grpc_keyword::check(&spec(peer.port), BUDGET, &ctx()).await;
            assert_down(&result, failure);
            peer.closed(Instant::now() + BUDGET).await;
        }
    }

    #[tokio::test]
    async fn rejects_a_clean_end_without_final_status() {
        let peer = Peer::start(Ending::Missing, REPLY, None, false).await;
        let result = grpc_keyword::check(&spec(peer.port), BUDGET, &ctx()).await;
        assert_down(&result, Failure::UnexpectedReply);
        peer.closed(Instant::now() + BUDGET).await;
    }

    #[tokio::test]
    async fn malformed_status_details_do_not_escape_or_panic() {
        let peer = Peer::start(Ending::InvalidDetails, REPLY, None, false).await;
        let result = grpc_keyword::check(&spec(peer.port), BUDGET, &ctx()).await;
        assert_down(&result, Failure::UnexpectedReply);
        peer.closed(Instant::now() + BUDGET).await;
    }

    #[tokio::test]
    async fn oversized_response_is_rejected() {
        let peer = Peer::start(Ending::Status(Code::Ok), &"a".repeat(2 * 1024 * 1024 + 1), None, false).await;
        let result = grpc_keyword::check(&spec(peer.port), BUDGET, &ctx()).await;
        assert_down(&result, Failure::UnexpectedReply);
        peer.closed(Instant::now() + BUDGET).await;
    }

    #[tokio::test]
    async fn stalled_trailers_time_out_and_close_the_connection() {
        let budget = Duration::from_millis(450);
        let peer = Peer::start(Ending::Stalled, REPLY, None, false).await;
        let spec = spec(peer.port);
        assert!(grpc_keyword::validate(&spec).is_ok());
        let start = Instant::now();
        let by = start + budget + Duration::from_millis(250);
        let result = grpc_keyword::check(&spec, budget, &ctx()).await;
        assert_down(&result, Failure::Timeout);
        assert!(Instant::now() >= start + budget);
        peer.closed(by).await;
        assert!(Instant::now() < by);
    }

    fn test_tls(name: &str, expired: bool) -> (String, ServerConfig, TlsInfo) {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let ca = params.self_signed(&key).unwrap();
        let issuer = Issuer::new(params, key);
        let ca_pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(ca.der())
        );
        let mut params = CertificateParams::new(vec![name.into()]).unwrap();
        if expired {
            params.not_after = rcgen::date_time_ymd(2000, 1, 1);
        }
        let key = KeyPair::generate().unwrap();
        let leaf = params.signed_by(&key, &issuer).unwrap();
        let info = tls::info_from_der(leaf.der()).unwrap();
        let mut server = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![leaf.der().clone()], key.serialize_der().try_into().unwrap())
            .unwrap();
        server.alpn_protocols = vec![b"h2".to_vec()];
        (ca_pem, server, info)
    }

    #[tokio::test]
    async fn verified_tls_returns_the_target_leaf_only() {
        for (name, expired, trusted, up) in [
            ("127.0.0.1", false, true, true),
            ("127.0.0.1", false, false, false),
            ("example.com", false, true, false),
            ("127.0.0.1", true, true, false),
        ] {
            let (ca, tls, info) = test_tls(name, expired);
            let peer = Peer::start(Ending::Status(Code::Ok), REPLY, Some(tls), false).await;
            let mut spec = spec(peer.port);
            spec.tls = TlsMode::Verified {
                ca_pem: trusted.then_some(ca),
            };
            let result = grpc_keyword::check(&spec, BUDGET, &ctx()).await;
            if up {
                assert_up(&result);
                assert_eq!(result.tls, Some(info));
            } else {
                assert_down(&result, Failure::Tls);
                assert!(result.tls.is_none());
            }
            peer.closed(Instant::now() + BUDGET).await;
        }
    }
}
