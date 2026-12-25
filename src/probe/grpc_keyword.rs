use super::{Failure, ProbeCtx, ProbeResult};
use crate::monitor::{FieldError, GrpcKeywordSpec};
use std::time::Duration;

pub const fn available() -> bool {
    cfg!(feature = "probe-grpc-keyword")
}

#[cfg(not(feature = "probe-grpc-keyword"))]
pub fn validate(_spec: &GrpcKeywordSpec) -> Result<(), Vec<FieldError>> {
    Ok(())
}

#[cfg(feature = "probe-grpc-keyword")]
pub fn validate(spec: &GrpcKeywordSpec) -> Result<(), Vec<FieldError>> {
    enabled::validate(spec).map_err(|error| vec![error])
}

#[cfg(not(feature = "probe-grpc-keyword"))]
pub async fn check(_spec: &GrpcKeywordSpec, _timeout: Duration, _ctx: &ProbeCtx) -> ProbeResult {
    Failure::Unavailable.result()
}

#[cfg(feature = "probe-grpc-keyword")]
pub async fn check(spec: &GrpcKeywordSpec, timeout: Duration, ctx: &ProbeCtx) -> ProbeResult {
    use super::Deadline;
    use tracing::instrument::WithSubscriber;

    let Ok(pool) = enabled::prepare_schema(&spec.schema).await else {
        return Failure::InvalidConfiguration.result();
    };
    let deadline = Deadline::new(timeout);
    deadline
        .run(enabled::probe(spec, pool, deadline, ctx).with_subscriber(tracing::Dispatch::none()))
        .await
        .and_then(std::convert::identity)
        .unwrap_or_else(Failure::result)
}

#[cfg(feature = "probe-grpc-keyword")]
mod enabled {
    use super::{Duration, Failure, FieldError, GrpcKeywordSpec, ProbeResult};
    use crate::monitor::GrpcSchema;
    use crate::probe::{tls, Deadline, ProbeCtx, Verdict};
    use aws_lc_rs::digest::{Context as Digest, SHA256};
    use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
    use base64::{alphabet, engine::DecodePaddingMode, Engine};
    use futures_util::{future::BoxFuture, stream::FuturesUnordered, StreamExt};
    use http::uri::PathAndQuery;
    use http::{HeaderMap, StatusCode, Uri};
    use http_body::{Body, Frame};
    use hyper::body::Incoming;
    use hyper::client::conn::http2::{Builder, SendRequest};
    use hyper::rt::Executor;
    use hyper_util::rt::TokioIo;
    use memchr::memmem::Finder;
    use prost_reflect::bytes::Bytes;
    use prost_reflect::prost::Message;
    use prost_reflect::prost_types::{Any, DescriptorProto, FileDescriptorSet};
    use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor, ReflectMessage, Value};
    use protox::file::{DescriptorSetFileResolver, File, FileResolver, GoogleFileResolver};
    use std::collections::{BTreeMap, HashMap, VecDeque};
    use std::future::Future;
    use std::io::{self, BufWriter, Write};
    use std::net::{IpAddr, Ipv6Addr};
    use std::pin::Pin;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::task::{ready, Context, Poll};
    use std::time::Instant;
    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::TcpStream;
    use tokio::sync::{mpsc, oneshot, Semaphore};
    use tonic::body::Body as TonicBody;
    use tonic::client::{Grpc, GrpcService};
    use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
    use tonic::metadata::{Ascii, MetadataValue};
    use tonic::{Code, Request, Status};

    const MAX_SOURCE_BYTES: usize = 256 * 1024;
    const MAX_DESCRIPTOR_BYTES: usize = 1024 * 1024; // Base64 length.
    const MAX_FILES: usize = 32;
    const MAX_IMPORT_DEPTH: usize = 16;
    const MAX_MESSAGE_NESTING: usize = 16;
    const MAX_VALUE_NESTING: usize = 64;
    const MAX_REQUEST_BYTES: usize = 256 * 1024;
    const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
    const SCHEMA_TIME: Duration = Duration::from_secs(2);
    const CACHE_ENTRIES: usize = 8;
    const STATUS: &str = "grpc-status";
    const DETAILS: &str = "grpc-status-details-bin";
    const GRPC_BASE64: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );

    type SchemaKey = [u8; 32];
    type SchemaCache = VecDeque<(SchemaKey, DescriptorPool)>;
    static CACHE: Mutex<SchemaCache> = Mutex::new(VecDeque::new());
    static SCHEMA_QUEUE: Semaphore = Semaphore::const_new(64);
    // Both synchronous validation and async checks use the same blocking pool.
    static SCHEMA_RUNTIME: LazyLock<Option<tokio::runtime::Runtime>> = LazyLock::new(|| {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(2)
            .thread_name("grpc-schema")
            .build()
            .ok()
    });

    pub(super) fn validate(spec: &GrpcKeywordSpec) -> Result<(), FieldError> {
        let key = schema_key(&spec.schema).ok_or_else(|| FieldError::invalid("schema"))?;
        let pool = if let Some(pool) = cached(&key) {
            pool
        } else {
            // Monitor validation is synchronous, including when called on a Tokio worker.
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            start_schema_worker(&spec.schema, key, move |pool| {
                let _ = send.send(pool);
            })
            .ok_or_else(|| FieldError::invalid("schema"))?;
            receive
                .recv_timeout(SCHEMA_TIME)
                .ok()
                .flatten()
                .ok_or_else(|| FieldError::invalid("schema"))?
        };
        prepare_call(spec, &pool).map(|_| ())
    }

    pub(super) async fn prepare_schema(schema: &GrpcSchema) -> Result<DescriptorPool, Failure> {
        let key = schema_key(schema).ok_or(Failure::InvalidConfiguration)?;
        if let Some(pool) = cached(&key) {
            return Ok(pool);
        }
        let (send, receive) = oneshot::channel();
        start_schema_worker(schema, key, move |pool| {
            let _ = send.send(pool);
        })
        .ok_or(Failure::InvalidConfiguration)?;
        tokio::time::timeout(SCHEMA_TIME, receive)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
            .ok_or(Failure::InvalidConfiguration)
    }

    fn schema_key(schema: &GrpcSchema) -> Option<SchemaKey> {
        let mut hash = Digest::new(&SHA256);
        match schema {
            GrpcSchema::DescriptorSet { data } if !data.is_empty() && data.len() <= MAX_DESCRIPTOR_BYTES => {
                hash.update(&[0]);
                hash.update(data.as_bytes());
            }
            GrpcSchema::ProtoFiles { files }
                if !files.is_empty()
                    && files.len() <= MAX_FILES
                    && files.values().map(String::len).sum::<usize>() <= MAX_SOURCE_BYTES =>
            {
                hash.update(&[1]);
                for (name, source) in files {
                    if !valid_file_name(name) {
                        return None;
                    }
                    for value in [name, source] {
                        hash.update(&(value.len() as u64).to_be_bytes());
                        hash.update(value.as_bytes());
                    }
                }
            }
            _ => return None,
        }
        hash.finish().as_ref().try_into().ok()
    }

    fn cached(key: &SchemaKey) -> Option<DescriptorPool> {
        let cache = CACHE.lock().ok()?;
        cache
            .iter()
            .find(|(digest, _)| digest == key)
            .map(|(_, pool)| pool.clone())
    }

    fn start_schema_worker(
        schema: &GrpcSchema,
        key: SchemaKey,
        complete: impl FnOnce(Option<DescriptorPool>) + Send + 'static,
    ) -> Option<()> {
        let permit = SCHEMA_QUEUE.try_acquire().ok()?;
        let started = Instant::now();
        let schema = schema.clone();
        SCHEMA_RUNTIME.as_ref()?.spawn_blocking(move || {
            // A running blocking job cannot be preempted. Retain its slot until
            // it exits, even if the caller has already timed out.
            let _permit = permit;
            let pool = (started.elapsed() < SCHEMA_TIME)
                .then(|| cached(&key).or_else(|| compile_schema(&schema)))
                .flatten()
                .filter(|_| started.elapsed() < SCHEMA_TIME);
            if let Some(pool) = &pool {
                if let Ok(mut cache) = CACHE.lock() {
                    if !cache.iter().any(|(digest, _)| *digest == key) {
                        if cache.len() == CACHE_ENTRIES {
                            cache.pop_front();
                        }
                        cache.push_back((key, pool.clone()));
                    }
                }
            }
            complete(pool);
        });
        Some(())
    }

    struct MemoryFiles(BTreeMap<String, File>);

    impl FileResolver for MemoryFiles {
        fn open_file(&self, name: &str) -> Result<File, protox::Error> {
            self.0
                .get(name)
                .cloned()
                .ok_or_else(|| protox::Error::file_not_found(name))
        }
    }

    fn compile_schema(schema: &GrpcSchema) -> Option<DescriptorPool> {
        let google = GoogleFileResolver::new();
        let mut files = BTreeMap::new();
        match schema {
            GrpcSchema::DescriptorSet { data } => {
                let bytes = STANDARD.decode(data).ok()?;
                let set = FileDescriptorSet::decode(bytes.as_slice()).ok()?;
                if set.file.is_empty() || set.file.len() > MAX_FILES {
                    return None;
                }
                let resolver = DescriptorSetFileResolver::decode(bytes.as_slice()).ok()?;
                for file in set.file {
                    let name = file.name();
                    if !valid_file_name(name) {
                        return None;
                    }
                    let file = google.open_file(name).or_else(|_| resolver.open_file(name)).ok()?;
                    if files.insert(name.to_owned(), file).is_some() {
                        return None;
                    }
                }
            }
            GrpcSchema::ProtoFiles { files: sources } => {
                for (name, source) in sources {
                    // Built-in types get their canonical definitions in either format.
                    let file = match google.open_file(name) {
                        Ok(file) => file,
                        Err(_) => {
                            let mut parsed = File::from_source(name, source).ok()?.file_descriptor_proto().clone();
                            parsed.source_code_info = None;
                            File::from_file_descriptor_proto(parsed)
                        }
                    };
                    files.insert(name.clone(), file);
                }
            }
        }

        let roots: Vec<_> = files.keys().cloned().collect();
        let mut pending = roots.clone();
        while let Some(name) = pending.pop() {
            let imports = files.get(&name)?.file_descriptor_proto().dependency.clone();
            for dependency in imports {
                if !files.contains_key(&dependency) {
                    if files.len() == MAX_FILES {
                        return None;
                    }
                    let builtin = google.open_file(&dependency).ok()?;
                    pending.push(dependency.clone());
                    files.insert(dependency, builtin);
                }
            }
        }
        let mut depths = HashMap::new();
        for (name, file) in &files {
            import_depth(name, &files, &mut depths, MAX_IMPORT_DEPTH)?;
            if !nested_within_limit(&file.file_descriptor_proto().message_type, MAX_MESSAGE_NESTING) {
                return None;
            }
        }

        let mut compiler = protox::Compiler::with_file_resolver(MemoryFiles(files));
        compiler.open_files(roots).ok()?;
        let pool = compiler.descriptor_pool();
        let builtin = DescriptorPool::global();
        if pool.all_messages().any(|msg| {
            builtin
                .get_message_by_name(msg.full_name())
                .is_some_and(|standard| standard.parent_file().name() != msg.parent_file().name())
        }) {
            return None;
        }
        Some(pool)
    }

    fn valid_file_name(name: &str) -> bool {
        name.len() <= 256
            && name.ends_with(".proto")
            && name.split('/').all(|part| {
                !part.is_empty()
                    && !matches!(part, "." | "..")
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            })
    }

    fn import_depth<'a>(
        name: &'a str,
        files: &'a BTreeMap<String, File>,
        memo: &mut HashMap<&'a str, Option<usize>>,
        remaining: usize,
    ) -> Option<usize> {
        if remaining == 0 {
            return None;
        }
        if let Some(depth) = memo.get(name) {
            return depth.filter(|depth| *depth <= remaining);
        }
        memo.insert(name, None); // An edge into a file being visited is a cycle.
        let mut depth = 1;
        for import in &files.get(name)?.file_descriptor_proto().dependency {
            depth = depth.max(1 + import_depth(import, files, memo, remaining - 1)?);
        }
        memo.insert(name, Some(depth));
        Some(depth)
    }

    fn nested_within_limit(messages: &[DescriptorProto], remaining: usize) -> bool {
        messages.is_empty()
            || (remaining > 0
                && messages
                    .iter()
                    .all(|message| nested_within_limit(&message.nested_type, remaining - 1)))
    }

    struct Call {
        request: Request<DynamicMessage>,
        path: PathAndQuery,
        output: MessageDescriptor,
    }

    fn prepare_call(spec: &GrpcKeywordSpec, pool: &DescriptorPool) -> Result<Call, FieldError> {
        let service = pool
            .get_service_by_name(&spec.service)
            .ok_or_else(|| FieldError::invalid("service"))?;
        let method = service
            .methods()
            .find(|method| {
                method.name() == spec.method && !method.is_client_streaming() && !method.is_server_streaming()
            })
            .ok_or_else(|| FieldError::invalid("grpc_method"))?;
        let path = format!("/{}/{}", service.full_name(), method.name())
            .parse()
            .map_err(|_| FieldError::invalid("grpc_method"))?;
        let invalid_request = || FieldError::invalid("request");
        let json = spec
            .request
            .as_ref()
            .map(crate::crypto::Secret::expose)
            .ok_or_else(invalid_request)?;
        if json.len() > MAX_REQUEST_BYTES {
            return Err(invalid_request());
        }
        let mut reader = serde_json::Deserializer::from_str(json);
        let message = DynamicMessage::deserialize(method.input(), &mut reader).map_err(|_| invalid_request())?;
        reader.end().map_err(|_| invalid_request())?;
        let mut request = Request::new(message);
        if let Some(authorization) = &spec.authorization {
            let value = authorization.expose();
            let invalid = || FieldError::invalid("authorization");
            if value.trim().is_empty() || value.len() > 4096 {
                return Err(invalid());
            }
            let mut value = value.parse::<MetadataValue<Ascii>>().map_err(|_| invalid())?;
            value.set_sensitive(true);
            request.metadata_mut().insert("authorization", value);
        }
        Ok(Call {
            request,
            path,
            output: method.output(),
        })
    }

    pub(super) async fn probe(
        spec: &GrpcKeywordSpec,
        pool: DescriptorPool,
        deadline: Deadline,
        ctx: &ProbeCtx,
    ) -> Result<ProbeResult, Failure> {
        let call = prepare_call(spec, &pool).map_err(|_| Failure::InvalidConfiguration)?;
        if spec.address.port == 0 || spec.keyword.trim().is_empty() || spec.keyword.len() > 4096 {
            return Err(Failure::InvalidConfiguration);
        }
        let host = match spec.address.host.parse::<IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => match url::Host::parse(&spec.address.host).map_err(|_| Failure::InvalidConfiguration)? {
                url::Host::Ipv6(ip) => ip.to_string(),
                host => host.to_string(),
            },
        };
        let scheme = if spec.tls.is_verified() { "https" } else { "http" };
        let authority = if host.parse::<Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let origin = Uri::builder()
            .scheme(scheme)
            .authority(format!("{authority}:{}", spec.address.port))
            .path_and_query("/")
            .build()
            .map_err(|_| Failure::InvalidConfiguration)?;
        let tls_config = if spec.tls.is_verified() {
            let server_name = rustls::pki_types::ServerName::try_from(host.clone()).map_err(|_| Failure::Tls)?;
            let (mut config, leaf) = tls::recording_client_config(spec.tls.ca_pem())?;
            config.alpn_protocols = vec![b"h2".to_vec()];
            Some((server_name, config, leaf))
        } else {
            None
        };
        let addresses = ctx.resolve(deadline, &host, spec.address.port).await?;
        let socket = TcpStream::connect(addresses.as_slice())
            .await
            .map_err(|error| Failure::from_io(&error))?;
        socket.set_nodelay(true).map_err(|error| Failure::from_io(&error))?;

        let (outcome, tls) = if let Some((server_name, config, leaf)) = tls_config {
            let socket = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(server_name, socket)
                .await
                .map_err(|_| Failure::Tls)?;
            if socket.get_ref().1.alpn_protocol() != Some(b"h2") {
                return Err(Failure::Tls);
            }
            (dialogue(socket, call, origin, spec, deadline).await, leaf.info())
        } else {
            (dialogue(socket, call, origin, spec, deadline).await, None)
        };
        let mut result = match outcome {
            Ok(ping_ms) => ProbeResult {
                verdict: Verdict::Up,
                msg: "ok".into(),
                ping_ms: Some(ping_ms),
                tls: None,
            },
            Err(failure) => failure.result(),
        };
        result.tls = tls;
        Ok(result)
    }

    #[derive(Clone)]
    struct ScopedExecutor(mpsc::UnboundedSender<BoxFuture<'static, ()>>);

    impl<F: Future<Output = ()> + Send + 'static> Executor<F> for ScopedExecutor {
        fn execute(&self, future: F) {
            let _ = self.0.send(Box::pin(future));
        }
    }

    async fn dialogue(
        socket: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
        call: Call,
        origin: Uri,
        spec: &GrpcKeywordSpec,
        deadline: Deadline,
    ) -> Result<u32, Failure> {
        let (send, mut receive) = mpsc::unbounded_channel();
        let exec = ScopedExecutor(send);
        let exchange = async {
            let (send, connection) = Builder::new(exec.clone())
                .max_header_list_size(16 * 1024)
                .handshake(TokioIo::new(socket))
                .await
                .map_err(|_| Failure::UnexpectedReply)?;
            exec.execute(async move {
                let _ = connection.await;
            });

            let mut grpc = Grpc::with_origin(UnaryService(send), origin)
                .max_decoding_message_size(MAX_RESPONSE_BYTES)
                .max_encoding_message_size(MAX_RESPONSE_BYTES);
            grpc.ready().await.map_err(classify_status)?;
            let Call {
                mut request,
                path,
                output,
            } = call;
            let remaining = deadline.remaining();
            if remaining.is_zero() {
                return Err(Failure::Timeout);
            }
            request.set_timeout(remaining);
            let reply = grpc
                .unary(request, path, DynamicCodec(output))
                .await
                .map_err(classify_status)?
                .into_inner();
            check_value_depth(&reply, MAX_VALUE_NESTING, deadline)?;
            if json_contains(&reply, &spec.keyword, deadline)? == spec.inverted {
                return Err(Failure::ConditionMismatch);
            }
            Ok(deadline.elapsed_ms())
        };

        // Poll every Hyper worker within the check. Dropping this scope drops the
        // socket and all workers, including while a peer holds back its trailers.
        let drive = async {
            let mut workers = FuturesUnordered::new();
            loop {
                tokio::select! {
                    work = receive.recv() => match work {
                        Some(work) => workers.push(work),
                        None => break,
                    },
                    _ = workers.next(), if !workers.is_empty() => {}
                }
            }
        };
        tokio::select! {
            result = exchange => result,
            () = drive => Err(Failure::UnexpectedReply),
        }
    }

    fn json_contains(reply: &DynamicMessage, keyword: &str, deadline: Deadline) -> Result<bool, Failure> {
        let mut output = BufWriter::new(KeywordSearch {
            finder: Finder::new(keyword.as_bytes()),
            tail: Vec::new(),
            found: false,
            deadline,
        });
        serde_json::to_writer(&mut output, reply).map_err(|_| {
            if deadline.remaining().is_zero() {
                Failure::Timeout
            } else {
                Failure::UnexpectedReply
            }
        })?;
        output.flush().map_err(|_| Failure::Timeout)?;
        Ok(output.get_ref().found)
    }

    struct KeywordSearch<'a> {
        finder: Finder<'a>,
        tail: Vec<u8>,
        found: bool,
        deadline: Deadline,
    }

    impl Write for KeywordSearch<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.deadline.remaining().is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if !self.found {
                // Retain just enough bytes to detect a match spanning two writes.
                let overlap = self.finder.needle().len() - 1;
                self.tail.extend_from_slice(&bytes[..bytes.len().min(overlap)]);
                self.found = self.finder.find(bytes).is_some() || self.finder.find(&self.tail).is_some();
                if bytes.len() >= overlap {
                    self.tail.clear();
                    self.tail.extend_from_slice(&bytes[bytes.len() - overlap..]);
                } else {
                    self.tail.drain(..self.tail.len().saturating_sub(overlap));
                }
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn check_value_depth(message: &DynamicMessage, remaining: usize, deadline: Deadline) -> Result<(), Failure> {
        if deadline.remaining().is_zero() {
            return Err(Failure::Timeout);
        }
        if remaining == 0 {
            return Err(Failure::UnexpectedReply);
        }
        let descriptor = message.descriptor();
        if descriptor.full_name() == "google.protobuf.Any" {
            // Any starts a new protobuf decode inside the JSON serializer.
            // Bound those recursive unpackings as well as ordinary submessages.
            let any: Any = message.transcode_to().map_err(|_| Failure::UnexpectedReply)?;
            let (_, name) = any.type_url.rsplit_once('/').ok_or(Failure::UnexpectedReply)?;
            let packed = descriptor
                .parent_pool()
                .get_message_by_name(name)
                .ok_or(Failure::UnexpectedReply)?;
            let payload = DynamicMessage::decode(packed, any.value.as_slice()).map_err(|_| Failure::UnexpectedReply)?;
            check_value_depth(&payload, remaining - 1, deadline)?;
        }
        for value in message
            .fields()
            .map(|(_, value)| value)
            .chain(message.extensions().map(|(_, value)| value))
        {
            match value {
                Value::Message(message) => check_value_depth(message, remaining - 1, deadline)?,
                Value::List(items) => {
                    for value in items {
                        if let Value::Message(message) = value {
                            check_value_depth(message, remaining - 1, deadline)?;
                        }
                    }
                }
                Value::Map(items) => {
                    for value in items.values() {
                        if let Value::Message(message) = value {
                            check_value_depth(message, remaining - 1, deadline)?;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn classify_status(status: Status) -> Failure {
        match status.code() {
            Code::Unauthenticated | Code::PermissionDenied => Failure::AuthenticationFailed,
            Code::DeadlineExceeded => Failure::Timeout,
            _ => Failure::UnexpectedReply,
        }
    }

    struct UnaryService(SendRequest<TonicBody>);

    impl GrpcService<TonicBody> for UnaryService {
        type ResponseBody = SafeBody;
        type Error = Status;
        type Future = BoxFuture<'static, Result<http::Response<SafeBody>, Status>>;

        fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Status>> {
            self.0.poll_ready(cx).map_err(|_| invalid_reply())
        }

        fn call(&mut self, request: http::Request<TonicBody>) -> Self::Future {
            let response = self.0.send_request(request);
            Box::pin(async move {
                let (mut parts, body) = response.await.map_err(|_| invalid_reply())?.into_parts();
                if parts.status != StatusCode::OK || !grpc_content_type(&parts.headers) {
                    return Err(invalid_reply());
                }
                if parts
                    .headers
                    .get("grpc-encoding")
                    .is_some_and(|value| value != "identity")
                {
                    return Err(invalid_reply());
                }
                parts.headers = status_headers(&parts.headers, body.is_end_stream())?;
                Ok(http::Response::from_parts(parts, SafeBody(body)))
            })
        }
    }

    fn grpc_content_type(fields: &HeaderMap) -> bool {
        fields
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                let media_type = value.split(';').next().unwrap_or_default().trim();
                media_type == "application/grpc" || media_type.starts_with("application/grpc+")
            })
    }

    fn status_headers(fields: &HeaderMap, final_frame: bool) -> Result<HeaderMap, Status> {
        // Tonic 0.14.10 panics on invalid binary details. Validate the wire
        // metadata here and pass only the numeric status to the driver.
        let mut details = fields.get_all(DETAILS).iter();
        if details
            .next()
            .is_some_and(|value| GRPC_BASE64.decode(value.as_bytes()).is_err())
            || details.next().is_some()
        {
            return Err(invalid_reply());
        }

        let mut statuses = fields.get_all(STATUS).iter();
        let mut headers = HeaderMap::new();
        match statuses.next() {
            Some(code) if final_frame && statuses.next().is_none() => {
                if !matches!(code.as_bytes(), [b'0'..=b'9'] | [b'1', b'0'..=b'6']) {
                    return Err(invalid_reply());
                }
                headers.insert(STATUS, code.clone());
            }
            None if !final_frame => {}
            _ => return Err(invalid_reply()),
        }
        Ok(headers)
    }

    struct SafeBody(Incoming);

    impl Body for SafeBody {
        type Data = Bytes;
        type Error = Status;

        fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Status>>> {
            let frame = ready!(Pin::new(&mut self.0).poll_frame(cx));
            Poll::Ready(
                frame.map(|frame| match frame.map_err(|_| invalid_reply())?.into_trailers() {
                    Ok(fields) => status_headers(&fields, true).map(Frame::trailers),
                    Err(data) => Ok(data),
                }),
            )
        }

        fn is_end_stream(&self) -> bool {
            self.0.is_end_stream()
        }
    }

    struct DynamicCodec(MessageDescriptor);

    impl Codec for DynamicCodec {
        type Encode = DynamicMessage;
        type Decode = DynamicMessage;
        type Encoder = DynamicEncoder;
        type Decoder = DynamicDecoder;

        fn encoder(&mut self) -> Self::Encoder {
            DynamicEncoder
        }

        fn decoder(&mut self) -> Self::Decoder {
            DynamicDecoder(Some(self.0.clone()))
        }
    }

    struct DynamicEncoder;

    impl Encoder for DynamicEncoder {
        type Item = DynamicMessage;
        type Error = Status;

        fn encode(&mut self, message: DynamicMessage, dest: &mut EncodeBuf<'_>) -> Result<(), Status> {
            message
                .encode(dest)
                .map_err(|_| Status::internal("invalid gRPC request"))
        }
    }

    struct DynamicDecoder(Option<MessageDescriptor>);

    impl Decoder for DynamicDecoder {
        type Item = DynamicMessage;
        type Error = Status;

        fn decode(&mut self, source: &mut DecodeBuf<'_>) -> Result<Option<DynamicMessage>, Status> {
            let descriptor = self.0.take().ok_or_else(invalid_reply)?;
            DynamicMessage::decode(descriptor, source)
                .map(Some)
                .map_err(|_| invalid_reply())
        }
    }

    fn invalid_reply() -> Status {
        Status::internal("invalid gRPC reply")
    }
}
