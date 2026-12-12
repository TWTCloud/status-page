use async_trait::async_trait;
use status_page::collector_contract::fakes::{Agent, Ingestion};
use status_page::collector_contract::fixtures::{self, NOW};
use status_page::collector_contract::{
    AgentConfiguration, AgentGrant, AgentPrincipal, AssignmentGeneration, BeatEnvelope, Capabilities, CollectorContact,
    ConfigRead, ConfigRevision, ExecutionProbe, ExecutionSnapshot, HeartbeatIngestion, KindName, LiveObservation,
    Location, LocationKind, MaintenanceRule, MaintenanceSchedule, ReceiveClock, ScopedAssignment, Transport,
    UnavailableReason,
};
use status_page::crypto::{Key, Secret};
use status_page::engine::{
    AgentQueue, Beat, Checkpoint, LocalAssignment, LocalProbeResults, Notify, Registry, RemoteChild, Sink, Status,
};
use status_page::error::{Error, Result};
use status_page::monitor::{HttpSpec, Kind, Monitor, PortSpec};
use status_page::probe::{ProbeCtx, TlsInfo};
use status_page::store::OrgScope;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};

const SCOPE: OrgScope = OrgScope { org_id: 1 };
const LOCAL: i64 = 1;
const REMOTE: i64 = 10;

fn generation(value: i64) -> AssignmentGeneration {
    AssignmentGeneration::new(value).unwrap()
}

fn location() -> Location {
    Location {
        id: REMOTE,
        kind: LocationKind::Private { owner: SCOPE },
    }
}

fn context() -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[1; 32])).unwrap()
}

fn snapshot() -> ExecutionSnapshot {
    serde_json::from_value(fixtures::snapshot()).unwrap()
}

fn monitor(id: i64, kind: Kind) -> Monitor {
    let mut settings = snapshot().assignments.remove(0).settings;
    settings.monitor_id = id;
    settings.monitor(LOCAL, kind)
}

fn local(monitor: Monitor, value: i64) -> LocalAssignment {
    LocalAssignment {
        monitor,
        generation: generation(value),
        transport: Transport::Direct,
    }
}

async fn listener() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

fn port(listener: &TcpListener) -> Kind {
    Kind::Port(PortSpec {
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: listener.local_addr().unwrap().port(),
        tls: false,
    })
}

async fn next<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(3), receiver.recv())
        .await
        .expect("a scheduled result")
        .unwrap()
}

struct Queue(mpsc::UnboundedSender<BeatEnvelope>);

#[async_trait]
impl AgentQueue for Queue {
    async fn enqueue(&self, beat: BeatEnvelope) -> Result<()> {
        self.0.send(beat).map_err(|_| Error::Code("queue closed"))
    }
}

struct Recording(mpsc::UnboundedSender<Beat>);

#[async_trait]
impl Sink for Recording {
    async fn record(&self, beat: Beat, _: Option<Notify>) -> Result<()> {
        self.0.send(beat).map_err(|_| Error::Code("receiver closed"))
    }

    async fn last_beats(&self, _: &[i64]) -> Result<Vec<Beat>> {
        Ok(Vec::new())
    }
}

struct Fence {
    active: Mutex<ScopedAssignment>,
    attempted: mpsc::UnboundedSender<ScopedAssignment>,
    release: Semaphore,
    committed: mpsc::UnboundedSender<ScopedAssignment>,
}

#[async_trait]
impl LocalProbeResults for Fence {
    async fn is_current(&self, assignment: ScopedAssignment) -> Result<bool> {
        Ok(*self.active.lock().unwrap() == assignment)
    }

    async fn restore(&self, _: ScopedAssignment) -> Result<Checkpoint> {
        Ok(Checkpoint::default())
    }

    async fn record(&self, assignment: ScopedAssignment, _: Beat, _: Option<Notify>, _: Option<TlsInfo>) -> Result<()> {
        self.attempted.send(assignment).unwrap();
        if assignment.generation == AssignmentGeneration::INITIAL {
            self.release.acquire().await.unwrap().forget();
        }
        let current = self.active.lock().unwrap();
        if *current != assignment || current.location_id != LOCAL {
            return Err(Error::NotFound);
        }
        self.committed.send(assignment).unwrap();
        Ok(())
    }
}

#[tokio::test]
async fn local_remote_local_converges() {
    let listener = listener().await;
    let mut config = snapshot();
    config.assignments[0].probe = ExecutionProbe::Known(Box::new(port(&listener)));
    let probe = monitor(1, port(&listener));
    let initial = ScopedAssignment {
        scope: SCOPE,
        monitor_id: probe.id,
        location_id: LOCAL,
        generation: generation(1),
    };
    let (attempted, mut attempts) = mpsc::unbounded_channel();
    let (committed, mut commits) = mpsc::unbounded_channel();
    let fence = Arc::new(Fence {
        active: Mutex::new(initial),
        attempted,
        release: Semaphore::new(0),
        committed,
    });
    let (legacy, mut legacy_beats) = mpsc::unbounded_channel();
    let server = Registry::new(Recording(legacy), 1, context()).with_local_results(LOCAL, fence.clone());
    server
        .reconcile_server(SCOPE, vec![local(probe.clone(), 1)], vec![], NOW)
        .await
        .unwrap();
    assert_eq!(next(&mut attempts).await, initial);
    tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();

    let remote = ScopedAssignment {
        location_id: REMOTE,
        generation: generation(2),
        ..initial
    };
    *fence.active.lock().unwrap() = remote;
    config.assignments[0].settings.generation = remote.generation;
    let grant = AgentGrant::new(AgentPrincipal::private(REMOTE, SCOPE), [1; 32]);
    let config_api = Agent::new(
        grant.clone(),
        ConfigRead {
            snapshot: config,
            etag: "\"revision-1\"".into(),
        },
    );
    let (queue, mut queued) = mpsc::unbounded_channel();
    let agent = Registry::new_agent(Queue(queue), 1, context(), location()).unwrap();
    let capabilities = Capabilities::compiled();
    let read = config_api.read(&grant, &capabilities, NOW).await.unwrap();
    agent.reconcile_agent(read.snapshot, &capabilities).await.unwrap();
    assert_eq!(next(&mut queued).await.generation, remote.generation);
    tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    for _ in 0..3 {
        let read = config_api.read(&grant, &capabilities, NOW).await.unwrap();
        agent.reconcile_agent(read.snapshot, &capabilities).await.unwrap();
    }
    assert!(queued.try_recv().is_err());
    assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept())
        .await
        .is_err());

    let back = ScopedAssignment {
        generation: generation(3),
        ..initial
    };
    *fence.active.lock().unwrap() = back;
    fence.release.add_permits(1);
    server.reconcile_server(SCOPE, vec![], vec![], NOW).await.unwrap();
    let no_longer_assigned = ExecutionSnapshot {
        collector_id: REMOTE,
        revision: ConfigRevision(2),
        assignments: vec![],
        unavailable: vec![],
    };
    agent.reconcile_agent(no_longer_assigned, &capabilities).await.unwrap();
    assert!(server
        .start({
            let mut moved = probe.clone();
            moved.location_id = REMOTE;
            moved
        })
        .await
        .is_err());
    server
        .reconcile_server(SCOPE, vec![local(probe, 3)], vec![], NOW)
        .await
        .unwrap();
    assert_eq!(next(&mut attempts).await, back);
    assert_eq!(next(&mut commits).await, back);
    assert!(legacy_beats.try_recv().is_err());
    server.stop_all().await;
    agent.stop_all().await;
}

#[tokio::test]
async fn unsupported_kind_is_unavailable() {
    let (queue, mut queued) = mpsc::unbounded_channel();
    let agent = Registry::new_agent(Queue(queue), 1, context(), location()).unwrap();
    let mut config = snapshot();
    let known = config.assignments[0].clone();
    config.assignments[0].probe = ExecutionProbe::Unknown(KindName::try_from("future-probe".to_string()).unwrap());
    assert_eq!(
        agent
            .reconcile_agent(config.clone(), &Capabilities::compiled())
            .await
            .unwrap()[0]
            .reason,
        UnavailableReason::UnsupportedKind
    );
    config.assignments[0] = known;
    let mut capabilities = Capabilities::compiled();
    capabilities.kinds.retain(|kind| kind.as_str() != "http");
    assert_eq!(
        agent.reconcile_agent(config, &capabilities).await.unwrap()[0].reason,
        UnavailableReason::UnsupportedKind
    );
    agent.stop_all().await;
    assert!(queued.try_recv().is_err());
}

#[tokio::test]
async fn changed_assignment_restarts_but_unchanged_poll_keeps_its_retry() {
    let (queue, mut queued) = mpsc::unbounded_channel();
    let agent = Registry::new_agent(Queue(queue), 1, context(), location()).unwrap();
    let listener = listener().await;
    let mut config = snapshot();
    config.assignments[0].probe = ExecutionProbe::Known(Box::new(port(&listener)));
    config.assignments[0].settings.upside_down = true;
    config.assignments[0].settings.timing.retry_interval = 30;
    let mut capabilities = Capabilities::compiled();
    agent.reconcile_agent(config.clone(), &capabilities).await.unwrap();
    assert_eq!(next(&mut queued).await.status, Status::Pending);
    tokio::time::pause();
    agent.reconcile_agent(config.clone(), &capabilities).await.unwrap();
    tokio::time::advance(Duration::from_secs(29)).await;
    assert!(queued.try_recv().is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    assert_eq!(next(&mut queued).await.status, Status::Down);

    config.revision = ConfigRevision(2);
    config.assignments[0].settings.maintenance.push(MaintenanceRule {
        time_zone: "UTC".into(),
        schedule: MaintenanceSchedule::Manual,
        started_at: Some(0),
        ended_at: None,
    });
    // The projected rule may have been inherited from an ancestor.
    agent.reconcile_agent(config.clone(), &capabilities).await.unwrap();
    assert_eq!(next(&mut queued).await.status, Status::Maintenance);

    capabilities.kinds.retain(|kind| kind.as_str() != "port");
    assert_eq!(
        agent.reconcile_agent(config.clone(), &capabilities).await.unwrap()[0].reason,
        UnavailableReason::UnsupportedKind
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(120)).await;
    assert!(queued.try_recv().is_err());
    tokio::time::resume();

    let mut spec = HttpSpec::new("https://example.com/".parse().unwrap());
    spec.body = Some(Secret::new("first"));
    config.assignments[0].probe = ExecutionProbe::Known(Box::new(Kind::Http(spec.clone())));
    agent.reconcile_agent(config.clone(), &capabilities).await.unwrap();
    assert_eq!(next(&mut queued).await.status, Status::Maintenance);
    spec.body = Some(Secret::new("replacement"));
    config.assignments[0].probe = ExecutionProbe::Known(Box::new(Kind::Http(spec)));
    config.revision = ConfigRevision(3);
    agent.reconcile_agent(config, &capabilities).await.unwrap();
    assert_eq!(next(&mut queued).await.status, Status::Maintenance);
    agent.stop_all().await;
}

fn child(last_contact: Option<i64>, sample: Option<LiveObservation>, interrupted_at: Option<i64>) -> RemoteChild {
    RemoteChild {
        monitor_id: 1,
        parent: 2,
        generation: generation(2),
        last_contact,
        observation: sample,
        interrupted_at,
    }
}

fn observation(at: i64, status: Status) -> LiveObservation {
    LiveObservation {
        generation: generation(2),
        observed_at: at,
        status,
    }
}

#[tokio::test(start_paused = true)]
async fn public_group_uses_child_freshness() {
    let (beats, mut recorded) = mpsc::unbounded_channel();
    let server = Registry::new(Recording(beats), 1, context());
    let group = monitor(2, Kind::Group);
    let mut push = monitor(3, Kind::Push);
    push.parent = Some(group.id);
    let never_seen = child(None, None, None);
    assert_eq!(CollectorContact::at(None, NOW), CollectorContact::Pending);
    assert!(!never_seen.freshness_at(NOW).current);
    server
        .reconcile_server(SCOPE, vec![local(group.clone(), 1)], vec![never_seen], NOW)
        .await
        .unwrap();
    assert_eq!(server.group_observation(SCOPE, group.id), None);
    assert!(recorded.try_recv().is_err());

    let healthy = child(Some(NOW), Some(observation(NOW, Status::Up)), None);
    server
        .reconcile_server(SCOPE, vec![local(group.clone(), 1)], vec![healthy], NOW + 89)
        .await
        .unwrap();
    assert_eq!(next(&mut recorded).await.status, Status::Up);
    // The group's initial timer and the recovery event can both sample UP.
    tokio::time::advance(Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    while let Ok(beat) = recorded.try_recv() {
        assert_eq!(beat.status, Status::Up);
    }
    assert!(healthy.freshness_at(NOW + 89).current);
    assert_eq!(healthy.freshness_at(NOW + 90).observed, Some(Status::Up));
    assert!(healthy.freshness_at(NOW + 90).data_delayed);
    assert_eq!(healthy.freshness_at(NOW + 689).observed, Some(Status::Up));
    assert_eq!(healthy.freshness_at(NOW + 690).observed, None);
    server
        .reconcile_server(SCOPE, vec![local(group.clone(), 1)], vec![healthy], NOW + 90)
        .await
        .unwrap();
    assert_eq!(server.group_observation(SCOPE, group.id), None);
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    server.stop_all().await;
    assert!(recorded.try_recv().is_err());

    // A restart uses the committed clocks and watermark. Push still runs
    // locally and can establish a known failure alongside the offline child.
    server
        .reconcile_server(
            SCOPE,
            vec![local(group.clone(), 1), local(push.clone(), 1)],
            vec![healthy],
            NOW + 90,
        )
        .await
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(60)).await;
    loop {
        let beat = next(&mut recorded).await;
        assert_eq!(beat.status, Status::Down);
        if beat.monitor_id == group.id {
            break;
        }
    }
    assert_eq!(server.group_observation(SCOPE, group.id), Some(Status::Down));
    while let Ok(beat) = recorded.try_recv() {
        assert_eq!(beat.status, Status::Down);
    }
    let recovered = child(Some(NOW + 700), Some(observation(NOW + 700, Status::Up)), None);
    for at in [NOW + 700, NOW + 790] {
        server
            .reconcile_server(
                SCOPE,
                vec![local(group.clone(), 1), local(push.clone(), 1)],
                vec![recovered],
                at,
            )
            .await
            .unwrap();
        assert_eq!(server.group_observation(SCOPE, group.id), Some(Status::Down));
        tokio::task::yield_now().await;
    }
    server.stop_all().await;
    assert!(recorded.try_recv().is_err());
}

#[tokio::test]
async fn late_beats_update_only_history() {
    let history = Mutex::new(Vec::new());
    let current = Mutex::new(Some(observation(NOW, Status::Up)));
    let ingestion = Ingestion(
        |_: &AgentGrant, batch: status_page::collector_contract::ReceivedBatch| {
            let (received_at, batch) = batch.into_parts();
            for envelope in &batch.beats {
                history.lock().unwrap().push(envelope.status);
                if envelope.generation == generation(2) && envelope.is_live_at(received_at) {
                    *current.lock().unwrap() = Some(observation(envelope.observed_at, envelope.status));
                }
            }
            Ok(serde_json::from_value(fixtures::ack()).unwrap())
        },
    );
    let grant = AgentGrant::new(AgentPrincipal::private(REMOTE, SCOPE), [1; 32]);
    let mut batch = fixtures::batch();
    batch["beats"][0]["generation"] = 2.into();
    batch["beats"][0]["status"] = "down".into();
    batch["beats"][0]["diagnostic"] = "down".into();
    let now = NOW + 700;
    batch["sent_at"] = now.into();
    let batch = serde_json::from_value(batch).unwrap();
    ingestion
        .ingest(&grant, ReceiveClock(now).validate(batch, 1024).unwrap())
        .await
        .unwrap();

    let reconnected = child(Some(now), *current.lock().unwrap(), Some(NOW + 90));
    assert_eq!(*history.lock().unwrap(), [Status::Down]);
    assert!(!reconnected.freshness_at(now).current);
    assert_eq!(reconnected.freshness_at(now).observed, None);
    let (beats, mut recorded) = mpsc::unbounded_channel();
    let server = Registry::new(Recording(beats), 1, context());
    let group = monitor(2, Kind::Group);
    server
        .reconcile_server(SCOPE, vec![local(group.clone(), 1)], vec![reconnected], now)
        .await
        .unwrap();
    assert_eq!(server.group_observation(SCOPE, group.id), None);
    assert!(recorded.try_recv().is_err());
    let mut batch = fixtures::batch();
    batch["beats"][0]["generation"] = 2.into();
    batch["beats"][0]["observed_at"] = now.into();
    batch["beats"][0]["uuid"] = uuid::Uuid::new_v4().to_string().into();
    batch["sent_at"] = now.into();
    let batch = serde_json::from_value(batch).unwrap();
    ingestion
        .ingest(&grant, ReceiveClock(now).validate(batch, 1024).unwrap())
        .await
        .unwrap();
    let fresh = child(Some(now), *current.lock().unwrap(), None);
    assert!(fresh.freshness_at(now).current);
    assert_eq!(fresh.freshness_at(now).observed, Some(Status::Up));
    server
        .reconcile_server(SCOPE, vec![local(group, 1)], vec![fresh], now)
        .await
        .unwrap();
    assert_eq!(next(&mut recorded).await.status, Status::Up);
    server.stop_all().await;
    while let Ok(beat) = recorded.try_recv() {
        assert_eq!(beat.status, Status::Up);
    }
}
