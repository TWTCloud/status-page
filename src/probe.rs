//! Public HTTP(S) checks and published Uptime Kuma status pages.

use crate::clock;
use crate::config::{kuma_parts, permitted_url, Config, HttpProbe, KumaProbe, Probe};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const BODY_LIMIT: u64 = 2 * 1024 * 1024;
const WORKERS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Up,
    Down,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub id: String,
    pub state: State,
    /// When the source last checked the service (Kuma heartbeat or our probe).
    pub checked_at: Option<i64>,
}

/// Observations per tenant slug, in each tenant's configured service order.
pub type Observations = BTreeMap<String, Vec<Observation>>;

/// No proxy from the environment, no redirect followed, bounded time.
pub fn agent(timeout_seconds: u64) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_seconds)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .user_agent(concat!("status-page/", env!("CARGO_PKG_VERSION")))
        .tls_config(tls)
        .build()
        .into()
}

/// A response below 400 (redirects included, never followed) means `up`.
pub fn http_check(agent: &ureq::Agent, site: &HttpProbe, now: i64) -> Observation {
    let status = if permitted_url(&site.url) {
        agent
            .get(&site.url)
            .call()
            .ok()
            .map(|response| response.status().as_u16())
    } else {
        None
    };
    let up = status.is_some_and(|code| (200..400).contains(&code));
    Observation {
        id: site.id.clone(),
        state: if up { State::Up } else { State::Down },
        checked_at: Some(now),
    }
}

fn get_json(agent: &ureq::Agent, url: &str) -> Option<Value> {
    let mut response = agent.get(url).header("Accept", "application/json").call().ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let body = response.body_mut().with_config().limit(BODY_LIMIT).read_to_vec().ok()?;
    serde_json::from_slice(&body).ok()
}

pub fn kuma_checks(agent: &ureq::Agent, kuma: &KumaProbe, now: i64, max_age: i64) -> Vec<Observation> {
    let fetched = kuma_parts(&kuma.status_url).and_then(|(origin, slug)| {
        let page = get_json(agent, &format!("{origin}/api/status-page/{slug}"))?;
        let beats = get_json(agent, &format!("{origin}/api/status-page/heartbeat/{slug}"))?;
        Some((page, beats))
    });
    match fetched {
        Some((page, beats)) => kuma_states(kuma, &page, &beats, now, max_age),
        None => unknown_all(kuma),
    }
}

fn unknown_all(kuma: &KumaProbe) -> Vec<Observation> {
    kuma.monitors
        .iter()
        .map(|m| Observation {
            id: m.id.clone(),
            state: State::Unknown,
            checked_at: None,
        })
        .collect()
}

/// Only monitors listed on the published page count; a missing, malformed
/// or too old heartbeat is `unknown`, never `up`.
pub fn kuma_states(kuma: &KumaProbe, page: &Value, beats: &Value, now: i64, max_age: i64) -> Vec<Observation> {
    if page.pointer("/config/published") != Some(&Value::Bool(true)) {
        return unknown_all(kuma);
    }
    let Some(groups) = page.get("publicGroupList").and_then(Value::as_array) else {
        return unknown_all(kuma);
    };
    let mut published = BTreeSet::new();
    for group in groups {
        for monitor in group.get("monitorList").and_then(Value::as_array).into_iter().flatten() {
            if let Some(id) = monitor.get("id").and_then(Value::as_u64) {
                published.insert(id);
            }
        }
    }
    let Some(list) = beats.get("heartbeatList").and_then(Value::as_object) else {
        return unknown_all(kuma);
    };
    kuma.monitors
        .iter()
        .map(|monitor| {
            let beat = published
                .contains(&monitor.monitor_id)
                .then(|| list.get(&monitor.monitor_id.to_string()))
                .flatten()
                .and_then(Value::as_array)
                .and_then(|history| history.last());
            let reading = beat.and_then(|beat| {
                let at = clock::parse_lenient(beat.get("time")?.as_str()?)?;
                let age = now - at;
                if !(-30..=max_age).contains(&age) {
                    return None;
                }
                let state = match beat.get("status")?.as_i64()? {
                    0 => State::Down,
                    1 => State::Up,
                    _ => State::Unknown,
                };
                Some((state, at))
            });
            match reading {
                Some((state, at)) => Observation {
                    id: monitor.id.clone(),
                    state,
                    checked_at: Some(at),
                },
                None => Observation {
                    id: monitor.id.clone(),
                    state: State::Unknown,
                    checked_at: None,
                },
            }
        })
        .collect()
}

enum Job<'a> {
    Http(usize, &'a HttpProbe),
    Kuma(usize, &'a KumaProbe),
}

/// Runs every check on a fixed pool of worker threads.
pub fn collect(config: &Config, now: i64) -> Observations {
    let agent = agent(config.timeout_seconds);
    let mut jobs = Vec::new();
    for (index, tenant) in config.tenants.iter().enumerate() {
        jobs.extend(tenant.probes.iter().map(|probe| match probe {
            Probe::Http(p) => Job::Http(index, p),
            Probe::Kuma(p) => Job::Kuma(index, p),
        }));
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Vec<Observation>)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(jobs.len()) {
            scope.spawn(|| {
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let output = match job {
                        Job::Http(tenant, site) => (*tenant, vec![http_check(&agent, site, now)]),
                        Job::Kuma(tenant, kuma) => {
                            (*tenant, kuma_checks(&agent, kuma, now, config.kuma_max_age_seconds))
                        }
                    };
                    results.lock().unwrap_or_else(|e| e.into_inner()).push(output);
                }
            });
        }
    });
    let mut by_id: Vec<BTreeMap<String, Observation>> = vec![BTreeMap::new(); config.tenants.len()];
    for (tenant, observations) in results.into_inner().unwrap_or_else(|e| e.into_inner()) {
        by_id[tenant].extend(observations.into_iter().map(|o| (o.id.clone(), o)));
    }
    config
        .tenants
        .iter()
        .zip(by_id)
        .map(|(tenant, mut found)| {
            let ordered = tenant
                .services()
                .into_iter()
                .map(|service| {
                    found.remove(service.id).unwrap_or(Observation {
                        id: service.id.to_owned(),
                        state: State::Unknown,
                        checked_at: None,
                    })
                })
                .collect();
            (tenant.slug.clone(), ordered)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Monitor;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn kuma() -> KumaProbe {
        KumaProbe {
            status_url: "https://kuma.example.org/status/demo".into(),
            monitors: vec![
                Monitor {
                    id: "web".into(),
                    name: "Web".into(),
                    monitor_id: 1,
                },
                Monitor {
                    id: "dns".into(),
                    name: "DNS".into(),
                    monitor_id: 2,
                },
                Monitor {
                    id: "hidden".into(),
                    name: "Hidden".into(),
                    monitor_id: 3,
                },
            ],
        }
    }

    #[test]
    fn kuma_reading_rules() {
        let now = clock::parse_stamp("2026-12-11T10:00:00Z").unwrap();
        let page = json!({"config": {"published": true}, "publicGroupList": [{"monitorList": [{"id": 1}, {"id": 2}]}]});
        let beats = json!({"heartbeatList": {
            "1": [{"status": 0, "time": "2026-12-11 09:58:00"}, {"status": 1, "time": "2026-12-11 09:59:00.5"}],
            "2": [{"status": 0, "time": "2026-12-11 09:00:00"}],
            "3": [{"status": 1, "time": "2026-12-11 09:59:00"}]
        }});
        let states: Vec<_> = kuma_states(&kuma(), &page, &beats, now, 300)
            .into_iter()
            .map(|o| o.state)
            .collect();
        assert_eq!(states, [State::Up, State::Unknown, State::Unknown]);
        let unpublished = json!({"config": {"published": false}, "publicGroupList": []});
        assert!(kuma_states(&kuma(), &unpublished, &beats, now, 300)
            .iter()
            .all(|o| o.state == State::Unknown));
    }

    fn serve_once(response: &'static str) -> (String, std::thread::JoinHandle<usize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}/", listener.local_addr().unwrap().port());
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(false).unwrap();
            let mut served = 0;
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                stream.write_all(response.as_bytes()).unwrap();
                served += 1;
            }
            served
        });
        (url, handle)
    }

    #[test]
    fn redirects_are_not_followed_and_errors_are_down() {
        let (url, handle) = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let site = HttpProbe {
            id: "web".into(),
            name: "Web".into(),
            url,
        };
        assert_eq!(http_check(&agent(2), &site, 0).state, State::Up);
        assert_eq!(handle.join().unwrap(), 1);
        let (url, handle) = serve_once("HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let site = HttpProbe {
            id: "web".into(),
            name: "Web".into(),
            url,
        };
        assert_eq!(http_check(&agent(2), &site, 0).state, State::Down);
        handle.join().unwrap();
        let refused = HttpProbe {
            id: "web".into(),
            name: "Web".into(),
            url: "http://127.0.0.1:1/".into(),
        };
        assert_eq!(http_check(&agent(2), &refused, 0).state, State::Down);
    }
}
