use super::*;
use crate::collector_contract::{
    eligibility, AssignmentGeneration, Capabilities, LocationKind, ProbeContextFactory, ScopedAssignment, Transport,
};
use crate::crypto::{Key, Secret};
use crate::engine;
use crate::error::Error;
use crate::monitor::wire::WireKind;
use crate::monitor::{Kind, Monitor, Timing};
use crate::probe::{ProbeCtx, ProbeResult, Verdict};
use crate::store::OrgScope;
use futures_util::future::join_all;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Semaphore;
use tokio::time::{timeout, Instant};

fn rules(checks_per_minute: u32) -> TargetRules {
    TargetRules {
        checks_per_minute,
        denied_networks: Vec::new(),
    }
}

/// Accept the loopback servers of a test, except the address that a test wants refused.
fn except_loopback_2(ip: IpAddr) -> bool {
    ip != IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))
}

fn context(targets: &Targets) -> ProbeCtx {
    ProbeCtx::new(Key::from_bytes(&[5; 32]))
        .unwrap()
        .with_targets(targets.clone())
}

fn monitor(kind: Value) -> Monitor {
    let kind: WireKind<Secret> = serde_json::from_value(kind).unwrap();
    Monitor {
        id: 1,
        org_id: 1,
        name: "Target".into(),
        description: None,
        active: true,
        location_id: 1,
        kind: Kind::from(kind),
        timing: Timing {
            timeout: 5,
            ..Timing::default()
        },
        parent: None,
        upside_down: false,
        expiry_notification: false,
        notifications: Vec::new(),
    }
}

/// Listens on one port in TCP and UDP and never answers.
struct Silent {
    tcp: TcpListener,
    udp: UdpSocket,
    port: u16,
}

impl Silent {
    async fn bind() -> Self {
        loop {
            let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let port = tcp.local_addr().unwrap().port();
            if let Ok(udp) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).await {
                return Self { tcp, udp, port };
            }
        }
    }

    async fn contacted(&self) {
        let mut packet = [0; 1];
        tokio::select! {
            accepted = self.tcp.accept() => drop(accepted.unwrap()),
            // A longer packet is an error on some systems, and a contact all the same.
            _ = self.udp.recv_from(&mut packet) => {}
        }
    }
}

/// Every type that contacts the address of its monitor.
fn contacting(port: u16) -> Vec<Value> {
    const HOST: &str = "127.0.0.1";
    let http = json!({"url": format!("http://{HOST}:{port}/")});
    let plain = json!({"mode": "plain"});
    // Most drivers refuse to send credentials without it.
    let verified = json!({"mode": "verified"});
    let database = json!({
        "host": HOST, "port": port, "database": "app", "tls": verified, "username": "user", "password": "fixture"
    });
    let mut document_database = database.clone();
    document_database["auth_database"] = json!("admin");
    let proto = "syntax = \"proto3\"; package fixture; message Request {} message Reply { string text = 1; } \
                 service Check { rpc Unary(Request) returns (Reply); }";
    vec![
        json!({"type": "http", "spec": http}),
        json!({"type": "keyword", "spec": {"http": http, "check": {"keyword": "ready"}}}),
        json!({"type": "json-query", "spec": {"http": http, "check": {"path": "$.ok", "operator": "==", "expected": true}}}),
        json!({"type": "dns", "spec": {"host": "example.com", "record_type": "A", "servers": HOST, "port": port}}),
        json!({"type": "port", "spec": {"host": HOST, "port": port}}),
        json!({"type": "snmp", "spec": {
            "host": HOST, "port": port, "version": "v2c", "oid": "1.3.6.1.2.1.1.3.0",
            "condition": {"operator": "equals", "value": 1}, "community": "fixture"
        }}),
        json!({"type": "mysql", "spec": database}),
        json!({"type": "postgres", "spec": database}),
        json!({"type": "sqlserver", "spec": database}),
        json!({"type": "mongodb", "spec": document_database}),
        json!({"type": "redis", "spec": {"host": HOST, "port": port, "tls": plain}}),
        json!({"type": "smtp", "spec": {"host": HOST, "port": port, "tls": "plain"}}),
        json!({"type": "grpc-keyword", "spec": {
            "address": {"host": HOST, "port": port}, "service": "fixture.Check", "method": "Unary", "tls": plain,
            "schema": {"format": "proto_files", "files": {"check.proto": proto}}, "keyword": "ready", "request": "{}"
        }}),
        json!({"type": "mqtt", "spec": {"host": HOST, "port": port, "tls": plain}}),
        json!({"type": "rabbitmq", "spec": {
            "host": HOST, "port": port, "virtual_host": "/", "tls": verified, "username": "user", "password": "fixture"
        }}),
        json!({"type": "radius", "spec": {
            "host": HOST, "port": port, "username": "user", "password": "fixture", "shared_secret": "fixture"
        }}),
        json!({"type": "sip-options", "spec": {
            "uri": "sip:monitor@example.com", "host": HOST, "port": port, "transport": "udp"
        }}),
        json!({"type": "websocket-upgrade", "spec": {"url": format!("ws://{HOST}:{port}/")}}),
        json!({"type": "docker", "spec": {"container": "web", "url": format!("http://{HOST}:{port}/")}}),
        json!({"type": "game-server", "spec": {"host": HOST, "port": port, "protocol": "minecraft"}}),
        json!({"type": "game-server", "spec": {"host": HOST, "port": port, "protocol": "source"}}),
    ]
}

/// Refused whatever the address: it is not known before, is private by nature, or is one of many.
fn refused_outright() -> Vec<Value> {
    vec![
        json!({"type": "http", "spec": {
            "url": "https://example.com", "proxy": {"scheme": "http", "host": "proxy.example.com", "port": 8080}
        }}),
        json!({"type": "kafka-producer", "spec": {
            "bootstrap": [{"host": "example.com", "port": 9092}], "topic": "checks", "partition": 0,
            "tls": {"mode": "plain"}
        }}),
        json!({"type": "docker", "spec": {"container": "web"}}),
        json!({"type": "tailscale-ping", "spec": {"host": "server.example.ts.net"}}),
        json!({"type": "dns", "spec": {
            "host": "example.com", "record_type": "A", "port": 53,
            "servers": "1.1.1.1, 1.0.0.1, 8.8.8.8, 8.8.4.4, 9.9.9.9"
        }}),
    ]
}

fn compiled(kind: &Value) -> bool {
    let kind = monitor(kind.clone()).kind;
    let build = Capabilities::for_this_build();
    eligibility(&LocationKind::Local, build, kind.name(), kind.transport()).is_ok()
}

fn is_refusal(result: &ProbeResult) -> bool {
    result.verdict == Verdict::Down && result.msg == Failure::TargetNotAllowed.message()
}

#[test]
fn private_local_and_reserved_addresses_are_refused_and_their_neighbours_are_not() {
    for refused in [
        "0.0.0.0",
        "0.255.255.255",
        "10.0.0.0",
        "10.255.255.255",
        "100.64.0.0",
        "100.127.255.255",
        "127.0.0.1",
        "127.255.255.255",
        "168.63.129.16",
        "169.254.169.254",
        "172.16.0.0",
        "172.31.255.255",
        "192.0.0.8",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.0.0",
        "192.168.255.255",
        "198.18.0.0",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::a00:1",
        "64:ff9b:1::1",
        "100::1",
        "2001::1",
        "2001:db8::1",
        "2002:a00:1::1",
        "3fff::1",
        "5f00::1",
        "fc00::1",
        "fd00:ec2::254",
        "fe80::1",
        "fec0::1",
        "ff02::1",
    ] {
        assert!(!public(refused.parse().unwrap()), "{refused}");
    }
    for allowed in [
        "1.1.1.1",
        "9.255.255.255",
        "11.0.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "126.255.255.255",
        "128.0.0.0",
        "168.63.129.15",
        "168.63.129.17",
        "169.253.255.255",
        "169.255.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "192.167.255.255",
        "192.169.0.0",
        "198.17.255.255",
        "198.20.0.0",
        "223.255.255.255",
        "::ffff:1.1.1.1",
        "2001:200::1",
        "2001:4860:4860::8888",
        "2606:4700:4700::1111",
        "2a00:1450:4007::1",
    ] {
        assert!(public(allowed.parse().unwrap()), "{allowed}");
    }
}

#[test]
fn the_addresses_of_this_machine_are_not_outside() {
    assert!(held_here(Ipv4Addr::LOCALHOST.into()));
    assert!(!held_here(Ipv4Addr::new(1, 1, 1, 1).into()));
    // The address this machine would use to go out, when it has a network.
    let own = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        socket.connect((Ipv4Addr::new(1, 1, 1, 1), 9))?;
        socket.local_addr()
    });
    if let Ok(own) = own {
        assert!(held_here(own.ip()), "{}", own.ip());
    }
}

#[test]
fn the_operator_can_refuse_other_networks() {
    let policy = TargetPolicy::parse(true, ["8.8.8.8", "2606:4700::1/32", "8.8.8.8/32"].into_iter()).unwrap();
    let networks: Vec<_> = policy.denied_networks.iter().map(ToString::to_string).collect();
    assert_eq!(networks, ["8.8.8.8/32", "2606:4700::/32"]);
    let targets = Targets::default();
    targets
        .restrict(Some(TargetRules {
            checks_per_minute: 12,
            denied_networks: policy.denied_networks,
        }))
        .unwrap();
    let guard = targets.guard().unwrap();
    for (ip, allowed) in [
        ("8.8.8.8", false),
        ("::ffff:8.8.8.8", false),
        ("8.8.4.4", true),
        ("2606:4700:4700::1111", false),
        ("10.0.0.1", false),
    ] {
        assert_eq!(guard.allows(ip.parse().unwrap()), allowed, "{ip}");
    }

    let networks: Vec<_> = (0..=MAX_DENIED_NETWORKS).map(|i| format!("8.0.0.{i}")).collect();
    for refused in [
        vec!["example.com"],
        vec!["::ffff:8.8.8.8"],
        networks.iter().map(String::as_str).collect(),
    ] {
        assert_eq!(
            TargetPolicy::parse(true, refused.into_iter()),
            Err(invalid("denied_networks"))
        );
    }
}

#[test]
fn an_answer_that_mixes_addresses_keeps_only_the_public_ones() {
    let targets = Targets::default();
    targets.restrict(Some(rules(12))).unwrap();
    let guard = targets.guard().unwrap();
    let address = |ip: &str| SocketAddr::new(ip.parse().unwrap(), 443);
    let mixed = vec![address("10.0.0.1"), address("1.1.1.1"), address("::1")];
    assert_eq!(guard.keep(mixed), Ok(vec![address("1.1.1.1")]));
    assert_eq!(guard.keep(vec![address("::1")]), Err(Failure::TargetNotAllowed));
}

#[test]
fn the_rules_keep_their_meaning_in_a_header() {
    let sent = TargetRules {
        checks_per_minute: 4,
        denied_networks: vec!["8.8.8.0/24".parse().unwrap(), "2606:4700::/32".parse().unwrap()],
    };
    assert_eq!(TargetRules::parse(&sent.header()), Some(sent));
    assert_eq!(TargetRules::parse("12"), None);
}

#[tokio::test]
async fn no_type_of_monitor_contacts_a_private_address_while_the_policy_is_on() {
    let targets = Targets::default();
    targets.restrict(Some(rules(12))).unwrap();
    let ctx = context(&targets);
    let silent = Silent::bind().await;
    for kind in contacting(silent.port)
        .into_iter()
        .chain(refused_outright())
        .filter(compiled)
    {
        let result = engine::check(&monitor(kind.clone()), &ctx).await.unwrap();
        assert!(is_refusal(&result), "{kind}: {}", result.msg);
    }
    let ping = json!({"type": "ping", "spec": {"host": "127.0.0.1"}});
    assert!(is_refusal(&engine::check(&monitor(ping), &ctx).await.unwrap()));
    assert!(timeout(Duration::from_millis(100), silent.contacted()).await.is_err());
}

#[tokio::test]
async fn every_type_of_monitor_contacts_a_private_address_without_the_policy() {
    let targets = Targets::default();
    let ctx = context(&targets);
    for index in 0..contacting(0).len() {
        let silent = Silent::bind().await;
        let kind = contacting(silent.port).swap_remove(index);
        if !compiled(&kind) {
            continue;
        }
        let monitor = monitor(kind.clone());
        let checking = async {
            let _ = engine::check(&monitor, &ctx).await;
            std::future::pending::<()>().await;
        };
        tokio::select! {
            contacted = timeout(Duration::from_secs(10), silent.contacted()) => assert!(contacted.is_ok(), "{kind}"),
            () = checking => unreachable!("never ends"),
        }
    }
}

#[tokio::test]
async fn a_private_collector_keeps_reaching_its_network() {
    let targets = Targets::default();
    targets.restrict(Some(rules(12))).unwrap();
    let ctx = context(&targets);
    let silent = Silent::bind().await;
    let port = monitor(json!({"type": "port", "spec": {"host": "127.0.0.1", "port": silent.port}}));
    let scope = OrgScope { org_id: 1 };
    let assignment = ScopedAssignment {
        scope,
        monitor_id: port.id,
        location_id: 2,
        generation: AssignmentGeneration::INITIAL,
    };
    for (location, reached) in [
        (LocationKind::Private { owner: scope }, true),
        (LocationKind::Shared { region: "Test".into() }, false),
        (LocationKind::Local, false),
    ] {
        let ctx = ctx.for_assignment(assignment, &location, Transport::Direct).unwrap();
        let result = engine::check(&port, &ctx).await.unwrap();
        assert_eq!(result.verdict == Verdict::Up, reached, "{location:?}");
        assert_eq!(is_refusal(&result), !reached, "{location:?}");
    }
}

#[tokio::test]
async fn a_name_is_checked_after_its_resolution() {
    let targets = Targets::default();
    targets.restrict(Some(rules(12))).unwrap();
    let ctx = context(&targets);
    let silent = Silent::bind().await;
    for kind in [
        json!({"type": "http", "spec": {"url": format!("http://localhost:{}/", silent.port)}}),
        json!({"type": "http", "spec": {"url": format!("https://localhost:{}/", silent.port), "ignore_tls": true}}),
        json!({"type": "port", "spec": {"host": "localhost", "port": silent.port}}),
        json!({"type": "ping", "spec": {"host": "localhost"}}),
    ] {
        let result = engine::check(&monitor(kind.clone()), &ctx).await.unwrap();
        assert!(is_refusal(&result), "{kind}: {}", result.msg);
    }
    assert!(timeout(Duration::from_millis(100), silent.contacted()).await.is_err());
}

/// Answers every request with a redirect to `location`, or with a success on `/end`.
async fn redirecting(location: impl Fn(u16) -> String) -> (u16, Arc<AtomicU32>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let location = location(port);
    let received = Arc::new(AtomicU32::new(0));
    let count = received.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::Relaxed);
            let mut request = vec![0; 4096];
            let read = stream.read(&mut request).await.unwrap_or_default();
            let status = if request[..read].starts_with(b"GET /end ") {
                "200 OK".to_owned()
            } else {
                format!("302 Found\r\nlocation: {location}")
            };
            let reply = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    (port, received)
}

fn http(port: u16) -> Monitor {
    monitor(json!({"type": "http", "spec": {"url": format!("http://127.0.0.1:{port}/start")}}))
}

#[tokio::test]
async fn every_redirect_is_checked() {
    let targets = Targets::default();
    targets.restrict_outside(Some(rules(12)), except_loopback_2).unwrap();
    let (refused, _) = redirecting(|port| format!("http://127.0.0.2:{port}/end")).await;
    let result = engine::check(&http(refused), &context(&targets)).await.unwrap();
    assert!(is_refusal(&result), "{}", result.msg);

    let (allowed, _) = redirecting(|_| "/end".into()).await;
    let result = engine::check(&http(allowed), &context(&targets)).await.unwrap();
    assert_eq!(result.verdict, Verdict::Up, "{}", result.msg);
}

#[tokio::test]
async fn a_site_that_redirects_to_itself_receives_few_requests() {
    let targets = Targets::default();
    targets.restrict_outside(Some(rules(12)), except_loopback_2).unwrap();
    let (port, received) = redirecting(|_| "/again".into()).await;
    let mut looping = http(port);
    let Kind::Http(spec) = &mut looping.kind else {
        unreachable!()
    };
    spec.max_redirects = u8::MAX;
    let result = engine::check(&looping, &context(&targets)).await.unwrap();
    assert_eq!(result.verdict, Verdict::Down);
    assert_eq!(received.load(Ordering::Relaxed), 11);
}

#[tokio::test]
async fn a_redirect_counts_for_the_host_it_leads_to() {
    let targets = Targets::default();
    targets.restrict_outside(Some(rules(1)), except_loopback_2).unwrap();
    let (port, _) = redirecting(|port| format!("http://localhost:{port}/end")).await;
    let monitor = http(port);
    let ctx = context(&targets);
    let up = engine::check(&monitor, &ctx).await.unwrap();
    assert_eq!(up.verdict, Verdict::Up, "{}", up.msg);
    assert!(!targets.try_start("localhost"));

    // Another monitor finds the host full. It is no failure of the target.
    let other = context(&targets);
    assert_eq!(
        engine::check(&monitor, &other).await,
        Err(Error::Code(HOST_BUSY)),
        "no room left"
    );
    // The scheduler now waits for room on both hosts first, so the next check goes through.
    let up = engine::check(&monitor, &other).await.unwrap();
    assert_eq!(up.verdict, Verdict::Up, "{}", up.msg);
}

#[tokio::test(start_paused = true)]
async fn one_host_receives_no_more_checks_than_its_share() {
    let targets = Targets::default();
    targets.restrict(Some(rules(12))).unwrap();
    let start = Instant::now();
    for _ in 0..12 {
        targets.wait("example.com", 1).await;
    }
    assert_eq!(start.elapsed().as_secs(), 0);
    assert!(!targets.try_start("example.com"));
    assert!(targets.try_start("example.org"));
    targets.wait("example.com", 1).await;
    assert_eq!(start.elapsed().as_secs(), 60);

    // The checks already made count against a lower limit.
    assert!(targets.try_start("example.com"));
    targets.restrict(Some(rules(1))).unwrap();
    assert!(!targets.try_start("example.com"));
    targets.wait("example.com", 1).await;
    assert_eq!(start.elapsed().as_secs(), 120);

    targets.restrict(None).unwrap();
    for _ in 0..50 {
        targets.wait("example.com", 1).await;
        assert!(targets.try_start("example.com"));
    }
    assert_eq!(start.elapsed().as_secs(), 120);
}

#[tokio::test(start_paused = true)]
async fn checks_of_every_monitor_on_a_host_share_its_limit() {
    let targets = Targets::default();
    targets.restrict(Some(rules(2))).unwrap();
    let start = Instant::now();
    let web = monitor(json!({"type": "http", "spec": {"url": "https://Example.com/a"}}));
    let port = monitor(json!({"type": "port", "spec": {"host": "example.com.", "port": 443}}));
    let ctx = context(&targets);
    ctx.wait_for_hosts(&web).await;
    assert!(ctx.claim_hosts(&port.kind));
    assert!(!ctx.claim_hosts(&web.kind));
    ctx.wait_for_hosts(&port).await;
    assert_eq!(start.elapsed().as_secs(), 60);
}

#[tokio::test(start_paused = true)]
async fn organisations_take_turns_on_a_busy_host() {
    let targets = Targets::default();
    targets.restrict(Some(rules(1))).unwrap();
    let ctx = context(&targets);
    let permits = Semaphore::new(64);
    let start = Instant::now();
    let check = async |org_id: i64| {
        let mut monitor = monitor(json!({"type": "port", "spec": {"host": "127.0.0.1", "port": 443}}));
        monitor.org_id = org_id;
        let result = engine::scheduled_check(&monitor, &ctx, &permits, &[], None, None)
            .await
            .unwrap();
        assert!(is_refusal(&result.unwrap()));
        start.elapsed().as_secs()
    };
    // The first one asks for five checks before the other asks for one.
    let (first, other) = tokio::join!(join_all((0..5).map(|_| check(1))), check(2));
    assert_eq!(first, [0, 60, 180, 240, 300]);
    assert_eq!(other, 120);
}

/// They answer far more than an instance asks, and most DNS monitors use the same ones.
#[test]
fn public_resolvers_have_no_limit() {
    let hosts = |servers: &str| {
        let dns = json!({"type": "dns", "spec": {
            "host": "example.com", "record_type": "A", "port": 53, "servers": servers
        }});
        target_hosts(&monitor(dns).kind)
    };
    assert_eq!(hosts("1.1.1.1, 8.8.8.8, 2606:4700:4700::1111"), Some(Vec::new()));
    assert_eq!(hosts("1.1.1.1, 192.0.2.53"), Some(vec!["192.0.2.53".into()]));
}

#[test]
fn a_host_has_one_spelling() {
    for (typed, key) in [
        ("Example.COM.", "example.com"),
        ("[2606:4700::1]", "2606:4700::1"),
        ("::ffff:1.1.1.1", "1.1.1.1"),
        ("bücher.example", "xn--bcher-kva.example"),
        ("_service.example.com", "_service.example.com"),
    ] {
        assert_eq!(host_key(typed), key, "{typed}");
    }
}

#[tokio::test]
async fn the_limit_is_shared_between_the_server_and_the_active_shared_collectors() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(&directory.path().join("data")).await.unwrap();
    let share = async || {
        let rules = store.read(TargetRules::load).await.unwrap();
        rules.map(|rules| rules.checks_per_minute)
    };
    assert_eq!(share().await, None);
    let policy = TargetPolicy::parse(true, std::iter::empty()).unwrap();
    store.write(move |tx| policy.save(tx)).await.unwrap();
    assert_eq!(share().await, Some(12));
    for (sql, expected) in [
        (
            "INSERT INTO location (org_id, name, kind) VALUES (1, 'Private', 'agent')",
            12,
        ),
        (
            "INSERT INTO location (id, name, kind, region) VALUES (50, 'One', 'agent', 'test')",
            6,
        ),
        (
            "INSERT INTO location (name, kind, region) VALUES ('Two', 'agent', 'test')",
            4,
        ),
        ("UPDATE location SET suspended_at = 1 WHERE id = 50", 6),
        (
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20)
             INSERT INTO location (name, kind, region) SELECT 'Shared ' || i, 'agent', 'test' FROM n",
            1,
        ),
    ] {
        store
            .write(move |tx| {
                tx.execute(sql, [])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(share().await, Some(expected), "{sql}");
    }
}
