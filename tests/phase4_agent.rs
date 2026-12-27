#[path = "../src/agent/mod.rs"]
mod agent;

use agent::{installation, spool::Spool};
use agent::{run, run_with_config};
use axum::extract::{Json, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use status_page::collector_contract::fixtures::{self, NOW};
use status_page::collector_contract::{
    AckOutcome, BatchAck, BeatAck, BeatEnvelope, HeartbeatBatch, ReplayAck, AGENT_PAIR_PATH, HEARTBEATS_PATH,
    MAX_BATCH_BEATS, MAX_BATCH_BYTES, MONITORS_PATH, OPTIONS_HEADER, PROTOCOL_HEADER, REPLAY_HORIZON_S,
    SELF_UPDATE_OPTION, TARGETS_HEADER, TARGET_POLICY_OPTION, UPDATE_FAILED_HEADER, UPDATE_HEADER,
};
use status_page::collector_update::{CollectorUpdate, Replacement};
use status_page::crypto::Secret;
use status_page::http::setup::{CollectorSetupError, Contact};
use status_page::update_docker::UpdateProgress;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;
use tokio::time::{timeout, Instant};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

const LIMIT: u32 = 100_000_000;
const COLLECTOR: i64 = 10;
const ORIGIN: &str = "https://example.com";

fn beat(at: i64) -> BeatEnvelope {
    let mut value = fixtures::batch()["beats"][0].clone();
    value["uuid"] = Uuid::new_v4().to_string().into();
    value["observed_at"] = at.into();
    serde_json::from_value(value).unwrap()
}

fn ack(batch: &HeartbeatBatch, outcome: AckOutcome) -> BatchAck {
    BatchAck {
        results: batch
            .beats
            .iter()
            .map(|beat| BeatAck {
                uuid: beat.uuid(),
                outcome,
            })
            .collect(),
        replay: batch.replay_complete.map(|marker| ReplayAck { id: marker.id, outcome }),
    }
}

fn bound(dir: &Path) -> Spool {
    let mut queue = Spool::open(dir, LIMIT).unwrap();
    queue.bind(ORIGIN, COLLECTOR).unwrap();
    queue
}

#[test]
fn spool_reopens_at_head() {
    let dir = tempdir().unwrap();
    let mut queue = bound(dir.path());
    let first = beat(NOW - 1);
    let second = beat(NOW);
    queue.append(first.clone(), NOW).unwrap();
    let committed_file = dir.path().join("00000000000000000001.beat");
    let first_bytes = fs::read(&committed_file).unwrap();
    let sent = queue.prepare(NOW, false).unwrap();
    queue.append(second.clone(), NOW).unwrap();
    assert!(queue.apply(&sent, ack(&sent.batch, AckOutcome::Accepted)).unwrap());
    drop(queue);

    // Interrupted append, before the atomic rename made the record visible.
    fs::write(dir.path().join("beat.tmp"), b"{").unwrap();
    // Interrupted cleanup, after the checkpoint made the removal durable.
    fs::write(&committed_file, first_bytes).unwrap();
    let mut queue = bound(dir.path());
    let sent = queue.prepare(NOW, false).unwrap();
    assert_eq!(sent.batch.beats, std::slice::from_ref(&second));
    assert!(!dir.path().join("beat.tmp").exists());
    assert!(!committed_file.exists());
    // HTTP success with a mismatched receipt cannot advance the FIFO.
    let mut wrong_ack = ack(&sent.batch, AckOutcome::Accepted);
    wrong_ack.results[0].uuid = first.uuid();
    assert!(!queue.apply(&sent, wrong_ack).unwrap());
    drop(queue);

    let mut queue = bound(dir.path());
    let sent = queue.prepare(NOW + 1, false).unwrap();
    assert_eq!(sent.batch.beats, [second]);
    assert!(queue.apply(&sent, ack(&sent.batch, AckOutcome::Refused)).unwrap());
    assert!(queue.prepare(NOW + 1, false).unwrap().batch.beats.is_empty());
}

#[test]
fn spool_counts_age_and_size_losses_across_reopen() {
    let dir = tempdir().unwrap();
    let mut queue = bound(dir.path());
    let first = beat(NOW - REPLAY_HORIZON_S as i64);
    let second = beat(NOW);
    queue.append(first, NOW).unwrap();
    let one_record_bytes = queue.prepare(NOW, false).unwrap().batch.queue.bytes;
    drop(queue);

    let mut queue = Spool::open(dir.path(), one_record_bytes).unwrap();
    queue.bind(ORIGIN, COLLECTOR).unwrap();
    queue.append(second, NOW).unwrap();
    let third = beat(NOW + 1);
    queue.append(third.clone(), NOW + 1).unwrap();
    let batch = queue.prepare(NOW + 1, false).unwrap().batch;
    assert_eq!(batch.queue.dropped_total, 2);
    assert_eq!(batch.queue.oldest_observed_at, Some(NOW + 1));
    assert!(batch.queue.bytes <= one_record_bytes);
    assert_eq!(batch.beats, [third]);
    drop(queue);

    let mut queue = bound(dir.path());
    let batch = queue.prepare(NOW + 2 + REPLAY_HORIZON_S as i64, false).unwrap().batch;
    assert!(batch.beats.is_empty());
    assert_eq!(batch.queue.dropped_total, 3);
    assert_eq!(batch.queue.oldest_observed_at, None);
}

#[test]
fn spool_has_one_process_owner() {
    const CHILD: &str = "AGENT_TEST_LOCK_DIRECTORY";
    if let Some(path) = std::env::var_os(CHILD) {
        assert!(Spool::open(Path::new(&path), LIMIT).is_err());
        return;
    }
    let dir = tempdir().unwrap();
    let owner = bound(dir.path());
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "spool_has_one_process_owner"])
        .env(CHILD, dir.path())
        .output()
        .unwrap();
    assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stdout));
    drop(owner);
    assert!(Spool::open(dir.path(), LIMIT).is_ok());
}

#[test]
fn spool_cannot_change_identity() {
    let dir = tempdir().unwrap();
    let mut queue = bound(dir.path());
    let result = beat(NOW);
    queue.append(result.clone(), NOW).unwrap();
    drop(queue);
    let mut queue = Spool::open(dir.path(), LIMIT).unwrap();
    assert!(queue.bind("https://example.org", COLLECTOR).is_err());
    assert!(queue.bind(ORIGIN, COLLECTOR + 1).is_err());
    queue.bind(ORIGIN, COLLECTOR).unwrap();
    assert_eq!(queue.prepare(NOW, false).unwrap().batch.beats, [result]);
}

#[test]
fn interrupted_drain_keeps_watermark_and_excludes_new_results() {
    let dir = tempdir().unwrap();
    let mut queue = bound(dir.path());
    let old = beat(NOW - 720);
    let new = beat(NOW);
    queue.append(old.clone(), NOW).unwrap();
    queue.begin_replay(NOW).unwrap();
    let attempted = queue.prepare(NOW, false).unwrap().batch;
    assert_eq!(attempted.beats, [old]);
    assert!(attempted.replay_id.is_some());
    queue.append(new.clone(), NOW).unwrap();
    drop(queue);

    let mut queue = bound(dir.path());
    queue.begin_replay(NOW + 1).unwrap();
    let retry = queue.prepare(NOW + 1, false).unwrap();
    assert_eq!(retry.batch.beats, attempted.beats);
    assert_eq!(retry.batch.replay_id, attempted.replay_id);
    assert!(retry.batch.replay_complete.is_none());
    assert!(queue.apply(&retry, ack(&retry.batch, AckOutcome::Duplicate)).unwrap());

    let marker = queue.prepare(NOW + 1, false).unwrap();
    assert!(marker.batch.beats.is_empty());
    assert_eq!(marker.batch.replay_complete.unwrap().id, attempted.replay_id.unwrap());
    drop(queue);

    let mut queue = bound(dir.path());
    let retry = queue.prepare(NOW + 2, false).unwrap();
    assert_eq!(retry.batch.replay_complete, marker.batch.replay_complete);
    assert!(queue.apply(&retry, ack(&retry.batch, AckOutcome::Duplicate)).unwrap());
    let live = queue.prepare(NOW + 2, false).unwrap();
    assert_eq!(live.batch.beats, [new]);
    assert!(live.batch.replay_id.is_none());
}

#[test]
fn replay_drains_multiple_bounded_batches_without_overtaking() {
    let dir = tempdir().unwrap();
    let mut queue = bound(dir.path());
    let entries: Vec<_> = (0..=MAX_BATCH_BEATS).map(|_| beat(NOW)).collect();
    for item in &entries {
        queue.append(item.clone(), NOW).unwrap();
    }
    queue.begin_replay(NOW).unwrap();
    let batch = queue.prepare(NOW, false).unwrap();
    assert_eq!(batch.batch.beats, &entries[..MAX_BATCH_BEATS]);
    assert!(serde_json::to_vec(&batch.batch).unwrap().len() <= MAX_BATCH_BYTES);
    let mut out_of_order = ack(&batch.batch, AckOutcome::Accepted);
    out_of_order.results.swap(0, 1);
    assert!(!queue.apply(&batch, out_of_order).unwrap());
    assert_eq!(queue.prepare(NOW, false).unwrap().batch, batch.batch);
    assert!(queue.apply(&batch, ack(&batch.batch, AckOutcome::Duplicate)).unwrap());
    let tail = queue.prepare(NOW, false).unwrap();
    assert_eq!(tail.batch.beats, &entries[MAX_BATCH_BEATS..]);
    assert_eq!(tail.batch.replay_id, batch.batch.replay_id);
    assert!(tail.batch.replay_complete.is_none());
    assert!(queue.apply(&tail, ack(&tail.batch, AckOutcome::Accepted)).unwrap());
    assert_eq!(
        queue
            .prepare(NOW, false)
            .unwrap()
            .batch
            .replay_complete
            .map(|marker| marker.id),
        batch.batch.replay_id
    );
}

#[derive(Clone, Copy)]
enum Reply {
    Ack,
    Lost,
    ClockSkew,
    RateLimited,
    Refuse,
    Redirect,
}

struct Scenario {
    replies: Mutex<std::collections::VecDeque<Reply>>,
    seen: mpsc::UnboundedSender<(Instant, HeartbeatBatch)>,
    polled: mpsc::UnboundedSender<bool>,
    refused: Notify,
    receipts: Mutex<HashSet<Uuid>>,
    late: Mutex<HashSet<Uuid>>,
    completed: Mutex<HashSet<Uuid>>,
    summaries: Mutex<usize>,
    snapshot: Mutex<serde_json::Value>,
    hold_results: AtomicBool,
    organisation: AtomicI64,
    now: Arc<AtomicI64>,
    redirect_requests: mpsc::UnboundedSender<()>,
    expected_key: Mutex<Option<Secret>>,
    exchanges: AtomicI64,
    lose_pairing_reply: AtomicBool,
    order: Mutex<Option<String>>,
    failed_updates: Mutex<Vec<(String, String)>>,
    targets: Mutex<Option<&'static str>>,
}

async fn config(State(state): State<Arc<Scenario>>, headers: HeaderMap) -> Response {
    assert_eq!(headers[PROTOCOL_HEADER], "1");
    assert!(headers.contains_key(header::AUTHORIZATION));
    let options = headers[OPTIONS_HEADER].to_str().unwrap();
    assert!(options.split(',').any(|option| option == TARGET_POLICY_OPTION));
    if let Some(key) = state.expected_key.lock().unwrap().as_ref() {
        let received = headers[header::AUTHORIZATION].to_str().unwrap();
        if received.strip_prefix("Bearer ") != Some(key.expose()) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    if let Some(failed) = headers.get(UPDATE_FAILED_HEADER) {
        let report = (options.to_owned(), failed.to_str().unwrap().to_owned());
        state.failed_updates.lock().unwrap().push(report);
        state.order.lock().unwrap().take();
    }
    let ordered = state.order.lock().unwrap().clone();
    let conditional = headers.contains_key(header::IF_NONE_MATCH);
    state.polled.send(conditional).unwrap();
    let mut reply = if conditional {
        assert_eq!(headers[header::IF_NONE_MATCH], "\"fixture\"");
        tokio::select! {
            _ = state.refused.notified() => return StatusCode::UNAUTHORIZED.into_response(),
            _ = tokio::time::sleep(Duration::from_secs(1)) => (
                StatusCode::NOT_MODIFIED,
                [(header::ETAG.as_str(), "\"fixture\""), (PROTOCOL_HEADER, "1")],
            ).into_response(),
        }
    } else {
        let snapshot = state.snapshot.lock().unwrap().clone();
        (
            [(header::ETAG.as_str(), "\"fixture\""), (PROTOCOL_HEADER, "1")],
            Json(snapshot),
        )
            .into_response()
    };
    let organisation = state.organisation.load(Relaxed);
    if organisation > 0 {
        reply
            .headers_mut()
            .insert("status-page-agent-organisation", organisation.into());
    }
    if let Some(version) = ordered {
        reply.headers_mut().insert(UPDATE_HEADER, version.parse().unwrap());
    }
    if let Some(rules) = *state.targets.lock().unwrap() {
        reply.headers_mut().insert(TARGETS_HEADER, rules.parse().unwrap());
    }
    reply
}

async fn pair(
    State(state): State<Arc<Scenario>>,
    headers: HeaderMap,
    Json(payload): Json<serde_json::Value>,
) -> StatusCode {
    if headers[header::AUTHORIZATION] != "Bearer example-pairing-code" {
        return StatusCode::UNAUTHORIZED;
    }
    let key = payload["key"].as_str().unwrap();
    assert_eq!(key.len(), 43);
    state.expected_key.lock().unwrap().replace(Secret::new(key));
    state.exchanges.fetch_add(1, Relaxed);
    if state.lose_pairing_reply.swap(false, Relaxed) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
    }
}

async fn upload(State(state): State<Arc<Scenario>>, headers: HeaderMap, Json(batch): Json<HeartbeatBatch>) -> Response {
    assert_eq!(headers[PROTOCOL_HEADER], "1");
    assert!(headers.contains_key(header::AUTHORIZATION));
    state.seen.send((Instant::now(), batch.clone())).unwrap();
    if !batch.beats.is_empty() && state.hold_results.load(Relaxed) {
        std::future::pending::<()>().await;
    }
    let reply = state.replies.lock().unwrap().pop_front().unwrap_or(Reply::Ack);
    match reply {
        Reply::ClockSkew => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
        Reply::RateLimited => return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "2")]).into_response(),
        Reply::Refuse => return StatusCode::UNAUTHORIZED.into_response(),
        Reply::Redirect => {
            return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, "/redirected")]).into_response();
        }
        Reply::Ack | Reply::Lost => {}
    }
    let mut response = ack(&batch, AckOutcome::Accepted);
    for (item, receipt) in batch.beats.iter().zip(&mut response.results) {
        if !state.receipts.lock().unwrap().insert(item.uuid()) {
            receipt.outcome = AckOutcome::Duplicate;
        } else if !item.is_live_at(state.now.load(Relaxed)) {
            state
                .late
                .lock()
                .unwrap()
                .insert(batch.replay_id.expect("late result belongs to a replay"));
        }
    }
    if let Some(marker) = response.replay.as_mut() {
        if !state.completed.lock().unwrap().insert(marker.id) {
            marker.outcome = AckOutcome::Duplicate;
        } else if state.late.lock().unwrap().contains(&marker.id) {
            *state.summaries.lock().unwrap() += 1;
        }
    }
    if matches!(reply, Reply::Lost) {
        // Commit succeeded. Simulate a lost response by ending the HTTP body
        // before the acknowledgement is delivered.
        let error = io::Error::other("connection closed before acknowledgement");
        return Response::new(axum::body::Body::from_stream(futures_util::stream::iter([Err::<
            String,
            _,
        >(
            error
        )])));
    }
    Json(response).into_response()
}

struct Https(TcpListener, TlsAcceptor, mpsc::UnboundedSender<bool>);

impl axum::serve::Listener for Https {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (socket, addr) = self.0.accept().await.unwrap();
            let handshake = self.1.accept(socket).await;
            let _ = self.2.send(handshake.is_ok());
            if let Ok(stream) = handshake {
                return (stream, addr);
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

struct Server {
    url: String,
    tls: rustls::ClientConfig,
    state: Arc<Scenario>,
    seen: mpsc::UnboundedReceiver<(Instant, HeartbeatBatch)>,
    polled: mpsc::UnboundedReceiver<bool>,
    redirects: mpsc::UnboundedReceiver<()>,
    handshakes: mpsc::UnboundedReceiver<bool>,
    task: JoinHandle<()>,
}

impl Server {
    async fn start(replies: impl IntoIterator<Item = Reply>, collector_id: i64) -> Self {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key.into())
            .unwrap();
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("https://localhost:{}", tcp.local_addr().unwrap().port());
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let (polled_tx, polled) = mpsc::unbounded_channel();
        let (redirect_tx, redirects) = mpsc::unbounded_channel();
        let (handshake_tx, handshakes) = mpsc::unbounded_channel();
        let mut snapshot = fixtures::snapshot();
        snapshot["collector_id"] = collector_id.into();
        snapshot["assignments"] = serde_json::json!([]);
        let state = Arc::new(Scenario {
            replies: Mutex::new(replies.into_iter().collect()),
            seen: seen_tx,
            polled: polled_tx,
            refused: Notify::new(),
            receipts: Mutex::default(),
            late: Mutex::default(),
            completed: Mutex::default(),
            summaries: Mutex::default(),
            snapshot: Mutex::new(snapshot),
            hold_results: AtomicBool::new(false),
            organisation: AtomicI64::new(0),
            now: Arc::new(AtomicI64::new(NOW)),
            redirect_requests: redirect_tx,
            expected_key: Mutex::default(),
            exchanges: AtomicI64::new(0),
            lose_pairing_reply: AtomicBool::new(false),
            order: Mutex::default(),
            failed_updates: Mutex::default(),
            targets: Mutex::default(),
        });
        let app = Router::new()
            .route(MONITORS_PATH, get(config))
            .route(AGENT_PAIR_PATH, post(pair))
            .route(HEARTBEATS_PATH, post(upload))
            .route(
                "/redirected",
                post(|State(state): State<Arc<Scenario>>| async move {
                    state.redirect_requests.send(()).unwrap();
                    StatusCode::NO_CONTENT
                }),
            )
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(Https(tcp, TlsAcceptor::from(Arc::new(server)), handshake_tx), app)
                .await
                .unwrap();
        });
        Self {
            url,
            tls: client,
            state,
            seen,
            polled,
            redirects,
            handshakes,
            task,
        }
    }

    fn seed(&self, dir: &Path, beats: impl IntoIterator<Item = BeatEnvelope>) {
        let mut queue = Spool::open(dir, LIMIT).unwrap();
        queue.bind(&self.url, COLLECTOR).unwrap();
        for beat in beats {
            queue.append(beat, NOW).unwrap();
        }
    }

    fn run(&self, dir: &Path) -> (oneshot::Sender<()>, JoinHandle<status_page::error::Result<()>>) {
        let token_file = dir.join("credential");
        fs::write(&token_file, Uuid::new_v4().to_string()).unwrap();
        let queue_dir = dir.join("queue");
        let (stop, shutdown) = oneshot::channel();
        let origin = self.url.clone();
        let now = self.state.now.clone();
        let tls = self.tls.clone();
        let task = tokio::spawn(async move {
            run_with_config(
                &origin,
                &token_file,
                &queue_dir,
                async {
                    let _ = shutdown.await;
                },
                Arc::new(move || now.load(Relaxed)),
                tls,
            )
            .await
        });
        (stop, task)
    }

    async fn next_batch(&mut self) -> (Instant, HeartbeatBatch) {
        timeout(Duration::from_secs(8), self.seen.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn pairing_key_survives_restart_and_a_lost_exchange_reply() {
    let mut server = Server::start([], COLLECTOR).await;
    let directory = tempdir().unwrap();
    let directory = directory.path();
    let _guard = installation::lock(directory).unwrap();
    assert!(installation::lock(directory).is_err());
    server.state.lose_pairing_reply.store(true, Relaxed);

    let installed = installation::Installation::pair(
        directory,
        &server.url,
        Some(Secret::new("example-pairing-code")),
        Some("fr"),
        server.tls.clone(),
    )
    .await
    .unwrap();
    assert_eq!(installed.locale(), Some("fr"));
    let record = fs::read_to_string(directory.join("collector.json")).unwrap();
    assert!(!record.contains("example-pairing-code"));
    drop(installed);

    // Simulate process interruption after the server accepted the candidate
    // and before the client published the installation.
    fs::rename(directory.join("collector.json"), directory.join("collector.pending")).unwrap();
    assert!(
        installation::Installation::resume(directory, false, || Ok(server.tls.clone()))
            .await
            .unwrap()
            .is_none()
    );
    installation::Installation::resume(directory, true, || Ok(server.tls.clone()))
        .await
        .unwrap()
        .expect("recoverable installation");

    let installed = installation::Installation::load(directory).unwrap().unwrap();
    let (stop, shutdown) = oneshot::channel();
    let directory_owned = directory.to_owned();
    let tls = server.tls.clone();
    let task = tokio::spawn(async move {
        installed
            .run(&directory_owned, tls, Contact::default(), async {
                let _ = shutdown.await;
            })
            .await
    });
    server.next_batch().await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(server.state.exchanges.load(Relaxed), 1);

    // Replacing a revoked key with an invalid code preserves the last saved
    // installation and its spool. A valid code then replaces only the key.
    *server.state.expected_key.lock().unwrap() = Some(Secret::new("revoked-fixture"));
    let refused = installation::Installation::pair(
        directory,
        &server.url,
        Some(Secret::new("example-refused-code")),
        None,
        server.tls.clone(),
    )
    .await;
    assert!(matches!(refused, Err(CollectorSetupError::Code)));
    assert_eq!(fs::read_to_string(directory.join("collector.json")).unwrap(), record);
    installation::Installation::pair(
        directory,
        &server.url,
        Some(Secret::new("example-pairing-code")),
        None,
        server.tls.clone(),
    )
    .await
    .unwrap();
    let active = directory.join("collector.json");
    let pending = directory.join("collector.pending");
    let rotated = fs::read_to_string(&active).unwrap();
    assert_ne!(rotated, record);
    for implicit_role in [true, false] {
        // The saved key may already be obsolete when a crash interrupts rotation.
        fs::rename(&active, &pending).unwrap();
        fs::write(&active, &record).unwrap();
        fs::set_permissions(&active, fs::Permissions::from_mode(0o600)).unwrap();
        if implicit_role {
            installation::Installation::resume(directory, false, || Ok(server.tls.clone()))
                .await
                .unwrap()
                .unwrap();
        } else {
            installation::Installation::pair(directory, &server.url, None, None, server.tls.clone())
                .await
                .unwrap();
        }
        assert_eq!(fs::read_to_string(&active).unwrap(), rotated);
        assert!(!pending.exists());
    }
    assert_eq!(server.state.exchanges.load(Relaxed), 2);
}

#[tokio::test]
async fn replay_marker_retry_has_one_summary() {
    let mut server = Server::start([Reply::Lost, Reply::Ack, Reply::Lost, Reply::Ack], COLLECTOR).await;
    let dir = tempdir().unwrap();
    let item = beat(NOW - 720);
    server.seed(&dir.path().join("queue"), [item.clone()]);
    let (stop, task) = server.run(dir.path());

    let (_, first) = server.next_batch().await;
    let (_, retry) = server.next_batch().await;
    assert_eq!(first.beats, [item]);
    assert_eq!(retry.beats, first.beats);
    assert_eq!(first.replay_id, retry.replay_id);
    let (_, marker) = server.next_batch().await;
    let (_, marker_retry) = server.next_batch().await;
    assert_eq!(marker.replay_complete, marker_retry.replay_complete);
    assert_eq!(marker.replay_complete.unwrap().id, first.replay_id.unwrap());
    assert_eq!(*server.state.summaries.lock().unwrap(), 1);
    assert_eq!(server.state.receipts.lock().unwrap().len(), 1);
    // A fresh authenticated configuration is requested after the replay ACK.
    let polls = async {
        assert!(!server.polled.recv().await.unwrap());
        assert!(server.polled.recv().await.unwrap());
        while server.polled.recv().await.unwrap() {}
    };
    timeout(Duration::from_secs(5), polls).await.unwrap();
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    let mut queue = Spool::open(&dir.path().join("queue"), LIMIT).unwrap();
    assert!(queue.prepare(NOW, false).unwrap().batch.replay_complete.is_none());
}

#[tokio::test]
async fn long_poll_runs_during_upload_backoff_and_renews_sent_at() {
    let mut server = Server::start([Reply::ClockSkew, Reply::RateLimited, Reply::Ack], COLLECTOR).await;
    let dir = tempdir().unwrap();
    server.seed(&dir.path().join("queue"), [beat(NOW)]);
    let (stop, task) = server.run(dir.path());

    let (_, first) = server.next_batch().await;
    assert!(!server.polled.recv().await.unwrap());
    assert!(server.polled.recv().await.unwrap());
    server.state.now.store(NOW + 1, Relaxed);
    let (rate_limited, second) = server.next_batch().await;
    let (accepted, third) = server.next_batch().await;
    assert!(accepted.duration_since(rate_limited) >= Duration::from_secs(2));
    assert_eq!(first.sent_at, NOW);
    assert_eq!(second.sent_at, NOW + 1);
    assert_eq!(third.beats, first.beats);
    assert_eq!(third.replay_id, first.replay_id);
    assert_eq!(*server.state.summaries.lock().unwrap(), 0);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn rejected_upload_and_wrong_collector_preserve_queue() {
    for (collector, replies) in [(COLLECTOR, vec![Reply::Refuse]), (COLLECTOR + 1, Vec::new())] {
        let mut server = Server::start(replies, collector).await;
        let dir = tempdir().unwrap();
        let queue_dir = dir.path().join("queue");
        let item = beat(NOW);
        server.seed(&queue_dir, [item.clone()]);
        let (_stop, task) = server.run(dir.path());
        assert!(timeout(Duration::from_secs(4), task).await.unwrap().unwrap().is_err());
        if collector != COLLECTOR {
            assert!(server.seen.try_recv().is_err());
        }
        let mut queue = Spool::open(&queue_dir, LIMIT).unwrap();
        assert_eq!(queue.prepare(NOW, false).unwrap().batch.beats, [item]);
    }
}

#[tokio::test]
async fn upload_does_not_follow_redirects() {
    let mut server = Server::start([Reply::Redirect, Reply::Ack], COLLECTOR).await;
    let dir = tempdir().unwrap();
    server.seed(&dir.path().join("queue"), [beat(NOW)]);
    let (stop, task) = server.run(dir.path());
    let (_, first) = server.next_batch().await;
    let (_, second) = server.next_batch().await;
    assert_eq!(first.beats, second.beats);
    assert!(server.redirects.try_recv().is_err());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn authenticated_private_agent_executes_phase5_assignment() {
    let mut server = Server::start([], COLLECTOR).await;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_all(b"220 example.com ready\r\n").await.unwrap();
        let mut ehlo = [0; 18];
        socket.read_exact(&mut ehlo).await.unwrap();
        assert_eq!(&ehlo, b"EHLO example.com\r\n");
        socket.write_all(b"250 example.com\r\n").await.unwrap();
        let mut quit = [0; 6];
        socket.read_exact(&mut quit).await.unwrap();
        assert_eq!(&quit, b"QUIT\r\n");
    });
    let mut snapshot = fixtures::snapshot();
    snapshot["collector_id"] = COLLECTOR.into();
    snapshot["assignments"][0]["probe"] = serde_json::json!({
        "type":"smtp", "spec":{"host":Ipv4Addr::LOCALHOST.to_string(), "port":port, "tls":"plain"}
    });
    let organisation = snapshot["assignments"][0]["settings"]["org_id"].as_i64().unwrap();
    let monitor = snapshot["assignments"][0]["settings"]["monitor_id"].as_i64().unwrap();
    *server.state.snapshot.lock().unwrap() = snapshot;
    server.state.organisation.store(organisation, Relaxed);
    server.state.now.store(status_page::clock::now(), Relaxed);
    let dir = tempdir().unwrap();
    let (stop, task) = server.run(dir.path());

    let result = timeout(Duration::from_secs(5), async {
        while let Some((_, batch)) = server.seen.recv().await {
            if let Some(beat) = batch.beats.into_iter().find(|beat| beat.monitor_id == monitor) {
                return beat;
            }
        }
        panic!("agent stopped before delivering the SMTP result")
    })
    .await;
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    let beat = result.expect("private agent did not execute its SMTP assignment");
    assert_eq!(beat.status, status_page::engine::Status::Up);
    assert_eq!(beat.diagnostic, status_page::collector_contract::Diagnostic::Up);
    peer.await.unwrap();
}

#[tokio::test]
async fn agent_without_authenticated_organisation_retains_shared_policy() {
    let mut server = Server::start([], COLLECTOR).await;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut snapshot = fixtures::snapshot();
    snapshot["collector_id"] = COLLECTOR.into();
    snapshot["assignments"][0]["probe"] = serde_json::json!({
        "type":"smtp",
        "spec":{"host":Ipv4Addr::LOCALHOST.to_string(), "port":listener.local_addr().unwrap().port(), "tls":"plain"}
    });
    *server.state.snapshot.lock().unwrap() = snapshot;
    server.state.now.store(status_page::clock::now(), Relaxed);
    let dir = tempdir().unwrap();
    let (stop, task) = server.run(dir.path());

    assert!(server.next_batch().await.1.beats.is_empty());
    assert!(timeout(Duration::from_millis(300), listener.accept()).await.is_err());
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_shared_agent_applies_the_target_rules_it_receives() {
    let restricted = Some(r#"{"checks_per_minute":12,"denied_networks":[]}"#);
    for rules in [None, restricted] {
        let mut server = Server::start([], COLLECTOR).await;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut snapshot = fixtures::snapshot();
        snapshot["collector_id"] = COLLECTOR.into();
        snapshot["assignments"][0]["settings"]["timing"]["max_retries"] = 0.into();
        snapshot["assignments"][0]["probe"] = serde_json::json!({
            "type":"port",
            "spec":{"host":Ipv4Addr::LOCALHOST.to_string(), "port":listener.local_addr().unwrap().port()}
        });
        let monitor = snapshot["assignments"][0]["settings"]["monitor_id"].as_i64().unwrap();
        *server.state.snapshot.lock().unwrap() = snapshot;
        *server.state.targets.lock().unwrap() = rules;
        server.state.now.store(status_page::clock::now(), Relaxed);
        let dir = tempdir().unwrap();
        let (stop, task) = server.run(dir.path());

        let beat = loop {
            let (_, batch) = server.next_batch().await;
            if let Some(beat) = batch.beats.into_iter().find(|beat| beat.monitor_id == monitor) {
                break beat;
            }
        };
        let contacted = timeout(Duration::from_millis(100), listener.accept()).await.is_ok();
        assert_eq!(contacted, rules.is_none());
        assert_eq!(beat.status == status_page::engine::Status::Up, rules.is_none());
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn an_agent_that_cannot_read_new_target_rules_stops() {
    let mut server = Server::start([], COLLECTOR).await;
    let dir = tempdir().unwrap();
    let (_stop, task) = server.run(dir.path());
    server.next_batch().await;
    *server.state.targets.lock().unwrap() = Some("12");
    assert!(timeout(Duration::from_secs(10), task).await.unwrap().unwrap().is_err());
}

#[tokio::test]
async fn production_entry_rejects_plaintext_control_url() {
    let dir = tempdir().unwrap();
    let error = run("http://example.com", dir.path(), dir.path(), std::future::pending())
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "invalid agent server URL");
}

#[tokio::test]
async fn control_tls_rejects_untrusted_certificates_and_wrong_hostnames() {
    for trusted in [false, true] {
        let mut server = Server::start([], COLLECTOR).await;
        let dir = tempdir().unwrap();
        let token_file = dir.path().join("credential");
        fs::write(&token_file, Uuid::new_v4().to_string()).unwrap();
        let queue_dir = dir.path().join("queue");
        let (stop, done) = oneshot::channel();
        let shutdown = async {
            let _ = done.await;
        };
        let url = if trusted {
            server.url.replace("localhost", &Ipv4Addr::LOCALHOST.to_string())
        } else {
            server.url.clone()
        };
        let tls = server.tls.clone();
        let task = tokio::spawn(async move {
            if trusted {
                run_with_config(&url, &token_file, &queue_dir, shutdown, Arc::new(|| NOW), tls).await
            } else {
                run(&url, &token_file, &queue_dir, shutdown).await
            }
        });
        assert!(!timeout(Duration::from_secs(3), server.handshakes.recv())
            .await
            .unwrap()
            .unwrap());
        assert!(server.polled.try_recv().is_err());
        assert!(server.seen.try_recv().is_err());
        stop.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn revoked_poll_stops_running_probe_and_preserves_safe_spool() {
    let mut server = Server::start([], COLLECTOR).await;
    let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut snapshot = fixtures::snapshot();
    let probe_secret = Uuid::new_v4().to_string();
    snapshot["assignments"][0]["probe"]["spec"] = serde_json::json!({
        "url": format!("http://{}/", probe.local_addr().unwrap()),
        "basic_auth": {"username":"fixture","password":probe_secret}
    });
    let config_bytes = serde_json::to_vec(&snapshot).unwrap();
    *server.state.snapshot.lock().unwrap() = snapshot;
    server.state.now.store(status_page::clock::now(), Relaxed);
    server.state.hold_results.store(true, Relaxed);
    let dir = tempdir().unwrap();
    let (_stop, task) = server.run(dir.path());
    let (mut socket, _) = timeout(Duration::from_secs(3), probe.accept()).await.unwrap().unwrap();
    let mut request = Vec::new();
    loop {
        let mut chunk = [0; 512];
        let n = timeout(Duration::from_secs(1), socket.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(n, 0);
        request.extend_from_slice(&chunk[..n]);
        if request.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    assert!(request
        .windows(b"authorization: Basic ".len())
        .any(|field| field == b"authorization: Basic "));
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let result = loop {
        let (_, batch) = server.next_batch().await;
        if let Some(result) = batch.beats.into_iter().next() {
            break result;
        }
    };
    server.state.refused.notify_one();
    let error = timeout(Duration::from_secs(4), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.to_string(), "agent credential refused");

    let queue_dir = dir.path().join("queue");
    let token_bytes = fs::read(dir.path().join("credential")).unwrap();
    for entry in fs::read_dir(&queue_dir).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        for secret in [probe_secret.as_bytes(), token_bytes.as_slice(), config_bytes.as_slice()] {
            assert!(!bytes.windows(secret.len()).any(|chunk| chunk == secret));
        }
    }
    let mut queue = Spool::open(&queue_dir, LIMIT).unwrap();
    assert_eq!(
        queue.prepare(status_page::clock::now(), false).unwrap().batch.beats,
        [result]
    );
}

#[derive(Default)]
struct Unpublished(Mutex<Vec<String>>);

#[async_trait::async_trait]
impl Replacement for Unpublished {
    async fn image(&self, version: &str) -> status_page::error::Result<String> {
        self.0.lock().unwrap().push(version.to_owned());
        Err(status_page::error::Error::Code("no such image"))
    }

    async fn start(&self, _: &str) -> status_page::error::Result<()> {
        unreachable!("nothing was downloaded")
    }

    fn progress(&self) -> Option<UpdateProgress> {
        None
    }
}

#[tokio::test]
async fn an_order_the_collector_cannot_apply_comes_back_to_the_server() {
    let server = Server::start([], 7).await;
    *server.state.order.lock().unwrap() = Some("9.0.0".into());
    let dir = tempdir().unwrap();
    let token_file = dir.path().join("credential");
    fs::write(&token_file, Uuid::new_v4().to_string()).unwrap();
    let published = Arc::new(Unpublished::default());
    let update = CollectorUpdate::new(dir.path(), "1.0.0", published.clone());
    let (stop, shutdown) = oneshot::channel();
    let (url, queue, tls) = (server.url.clone(), dir.path().join("queue"), server.tls.clone());
    let now = server.state.now.clone();
    let task = tokio::spawn(async move {
        let shutdown = async {
            let _ = shutdown.await;
        };
        let clock = Arc::new(move || now.load(Relaxed));
        agent::run_updating(&url, &token_file, &queue, shutdown, clock, tls, Some(update)).await
    });
    let reported = timeout(Duration::from_secs(8), async {
        loop {
            if let Some(report) = server.state.failed_updates.lock().unwrap().first() {
                break report.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(reported.1, "9.0.0");
    assert!(reported.0.split(',').any(|option| option == SELF_UPDATE_OPTION));
    assert_eq!(*published.0.lock().unwrap(), ["9.0.0"]);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
