//! One collection pass (`collect-once`) and the private health file.
//!
//! Order matters: observe, update the local state, spool the database
//! writes, publish the current JSON, and only then talk to the database.
//! An unavailable database never prevents the current JSON.

use crate::clock;
use crate::config::{Config, Tenant};
use crate::db::Store;
use crate::error::{fail, Context, Error, Result};
use crate::files;
use crate::probe::{Observation, Observations, State};
use crate::publish;
use crate::spool::{self, Entry};
use crate::state::{self, LocalState};
use aws_lc_rs::digest;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const HISTORY_INTERVAL: i64 = 300;
const STATE_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    pub version: u32,
    pub last_attempt_at: String,
    pub last_success_at: Option<String>,
    pub published_at: Option<String>,
    pub stale_after_seconds: i64,
    pub attempt_succeeded: bool,
    pub database_ok: bool,
    pub error: Option<String>,
    pub spool_files: Option<usize>,
    pub spool_bytes: Option<u64>,
    pub dropped_expired: usize,
    pub flushed: usize,
    pub purged_daily: u64,
    pub purged_outages: u64,
    pub history_at: Option<String>,
}

pub struct Deps<'a> {
    pub probe: &'a dyn Fn(&Config, i64) -> Observations,
    pub connect: &'a dyn Fn(&Config) -> Result<Box<dyn Store>>,
}

pub fn load_state(path: &Path) -> Result<LocalState> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(LocalState::default());
    }
    let state: LocalState =
        serde_json::from_slice(&files::read_private(path, STATE_LIMIT)?).or_code("corrupt local state")?;
    if state.version != state::STATE_VERSION {
        return fail("corrupt local state");
    }
    Ok(state)
}

fn save_state(dir: &Path, state: &LocalState) -> Result<()> {
    let data = serde_json::to_vec(state).or_code("encode local state")?;
    files::atomic_write(dir, "state.json", &data, 0o600, ".state-").map(|_| ())
}

fn save_health(dir: &Path, health: &Health) -> Result<()> {
    let data = serde_json::to_vec(health).or_code("encode health")?;
    files::atomic_write(dir, "health.json", &data, 0o600, ".health-").map(|_| ())
}

fn catalog_digest(config: &Config) -> String {
    let catalog: Vec<_> = config
        .tenants
        .iter()
        .map(|t| (&t.slug, &t.name, t.services()))
        .collect();
    let encoded = serde_json::to_vec(&catalog).unwrap_or_default();
    digest::digest(&digest::SHA256, &encoded)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn database_step(
    config: &Config,
    store: &mut dyn Store,
    state: &mut LocalState,
    health: &mut Health,
    now: i64,
) -> Result<()> {
    let digest = catalog_digest(config);
    if state.catalog_digest.as_deref() != Some(digest.as_str()) {
        store.sync_catalog(config)?;
        state.catalog_digest = Some(digest);
    }
    let spool_dir = config.spool_dir();
    for path in spool::inventory(&spool_dir, config, now)?
        .0
        .into_iter()
        .take(config.flush_per_run)
    {
        let entry = spool::read(&path)?;
        if config.tenant(&entry.tenant).is_none() {
            return fail("spool entry for an unconfigured tenant");
        }
        store.apply(&entry)?;
        fs::remove_file(&path).or_code("cannot remove flushed entry")?;
        health.flushed += 1;
    }
    let due = state.history_at.is_none_or(|t| now - t >= HISTORY_INTERVAL || now < t);
    if due {
        for tenant in &config.tenants {
            let data = store.history(tenant)?;
            publish::write(
                &config.public_dir,
                &publish::history_name(&tenant.slug),
                &publish::history(tenant, &data, now),
            )?;
        }
        let slugs: Vec<String> = config.tenants.iter().map(|t| t.slug.clone()).collect();
        (health.purged_daily, health.purged_outages) =
            store.purge(&slugs, config.retention_days, config.purge_batch)?;
        state.history_at = Some(now);
        health.history_at = Some(clock::stamp(now));
    }
    Ok(())
}

/// One observation per configured service, `unknown` when the probe
/// returned none: the local state is never emptied by a missing result.
fn configured_observations(tenant: &Tenant, observations: &Observations) -> Vec<Observation> {
    let found = observations.get(&tenant.slug).map(Vec::as_slice).unwrap_or_default();
    tenant
        .services()
        .iter()
        .map(|service| {
            found
                .iter()
                .find(|o| o.id == service.id)
                .cloned()
                .unwrap_or(Observation {
                    id: service.id.to_owned(),
                    state: State::Unknown,
                    checked_at: None,
                })
        })
        .collect()
}

pub fn collect_once(config: &Config, now: i64, deps: Deps) -> Result<Health> {
    if !config.enabled {
        return fail("collection disabled");
    }
    let spool_dir = config.spool_dir();
    files::private_dir(&config.state_dir)?;
    files::private_dir(&spool_dir)?;
    files::public_dir(&config.public_dir, true)?;
    let _lock = files::Lock::acquire(&config.state_dir.join(".collector.lock"))?;
    let previous: Health = files::read_private(&config.state_dir.join("health.json"), 65_536)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default();
    let mut health = Health {
        version: 1,
        last_attempt_at: clock::stamp(now),
        last_success_at: previous.last_success_at,
        published_at: previous.published_at,
        stale_after_seconds: config.stale_after_seconds,
        history_at: previous.history_at,
        ..Health::default()
    };
    save_health(&config.state_dir, &health)?;
    let mut errors: Vec<Error> = Vec::new();

    match spool::trim(&spool_dir, config, now) {
        Ok(dropped) => health.dropped_expired = dropped,
        Err(e) => errors.push(e),
    }
    let state_path = config.state_dir.join("state.json");
    let outcome = (|| -> Result<()> {
        let mut state = load_state(&state_path)?;
        state.tenants.retain(|slug, _| config.tenant(slug).is_some());
        let observations = (deps.probe)(config, now);
        let mut published = true;
        for tenant in &config.tenants {
            let before = state.tenants.get(&tenant.slug).cloned();
            let found = configured_observations(tenant, &observations);
            let ops = state::advance(&mut state, &tenant.slug, &found, now, config.stale_after_seconds);
            let services = state.tenants[&tenant.slug].clone();
            let document = publish::current(tenant, &services, now, config.stale_after_seconds);
            if let Err(e) =
                Entry::new(&tenant.slug, now, ops).and_then(|entry| spool::enqueue(&spool_dir, config, now, &entry))
            {
                // Not spooled: keep the previous state so the same transitions
                // are computed again on the next pass.
                match before {
                    Some(previous) => state.tenants.insert(tenant.slug.clone(), previous),
                    None => state.tenants.remove(&tenant.slug),
                };
                errors.push(e);
            }
            if let Err(e) = publish::write(&config.public_dir, &publish::current_name(&tenant.slug), &document) {
                published = false;
                errors.push(e);
            }
        }
        save_state(&config.state_dir, &state)?;
        if published {
            health.published_at = Some(clock::stamp(now));
        }
        let database = (deps.connect)(config)
            .and_then(|mut store| database_step(config, store.as_mut(), &mut state, &mut health, now));
        health.database_ok = database.is_ok();
        if let Err(e) = database {
            errors.push(e);
        }
        save_state(&config.state_dir, &state)
    })();
    if let Err(e) = outcome {
        errors.push(e);
    }
    match spool::inventory(&spool_dir, config, now) {
        Ok((files, bytes)) => (health.spool_files, health.spool_bytes) = (Some(files.len()), Some(bytes)),
        Err(_) => (health.spool_files, health.spool_bytes) = (None, None),
    }
    health.attempt_succeeded = errors.is_empty();
    health.error = errors.first().map(ToString::to_string);
    if health.attempt_succeeded {
        health.last_success_at = Some(clock::stamp(now));
    }
    save_health(&config.state_dir, &health)?;
    match errors.into_iter().next() {
        Some(error) => Err(error),
        None => Ok(health),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Readiness {
    pub live: bool,
    pub ready: bool,
    pub database_ok: bool,
    pub last_attempt_at: Option<String>,
    pub published_at: Option<String>,
    pub spool_files: Option<usize>,
}

/// Live: a pass started in the last two minutes. Ready: live, and the
/// current JSON was published within the freshness limit.
pub fn readiness(path: &Path, now: i64) -> Readiness {
    let health: Option<Health> = files::read_private(path, 65_536)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    let Some(health) = health else {
        return Readiness {
            live: false,
            ready: false,
            database_ok: false,
            last_attempt_at: None,
            published_at: None,
            spool_files: None,
        };
    };
    let age = |value: &Option<String>| value.as_deref().and_then(clock::parse_stamp).map(|t| now - t);
    let live = age(&Some(health.last_attempt_at.clone())).is_some_and(|a| (-30..=120).contains(&a));
    let ready =
        live && age(&health.published_at).is_some_and(|a| (-30..=health.stale_after_seconds.max(60)).contains(&a));
    Readiness {
        live,
        ready,
        database_ok: health.database_ok,
        last_attempt_at: Some(health.last_attempt_at),
        published_at: health.published_at,
        spool_files: health.spool_files,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DailyRow, History};
    use crate::state::Op;
    use crate::testutil;
    use std::sync::{Arc, Mutex};

    const NOW: i64 = 1_796_990_400;

    #[derive(Default)]
    struct Log {
        applied: Vec<Entry>,
        catalog_syncs: usize,
        purged_for: Vec<Vec<String>>,
        history_calls: usize,
    }

    struct Fake(Arc<Mutex<Log>>);

    impl Store for Fake {
        fn sync_catalog(&mut self, _: &Config) -> Result<()> {
            self.0.lock().unwrap().catalog_syncs += 1;
            Ok(())
        }
        fn apply(&mut self, entry: &Entry) -> Result<()> {
            self.0.lock().unwrap().applied.push(entry.clone());
            Ok(())
        }
        fn purge(&mut self, tenants: &[String], _: i32, _: i64) -> Result<(u64, u64)> {
            self.0.lock().unwrap().purged_for.push(tenants.to_vec());
            Ok((0, 0))
        }
        fn history(&mut self, tenant: &crate::config::Tenant) -> Result<History> {
            self.0.lock().unwrap().history_calls += 1;
            let first = tenant.services()[0].id.to_owned();
            Ok(History {
                daily: vec![DailyRow {
                    service: first,
                    day: clock::date(NOW),
                    checks: 4,
                    up_checks: 4,
                    unknown_checks: 0,
                    down_seconds: 0,
                }],
                events: vec![],
            })
        }
    }

    fn observe(acme_website: State) -> impl Fn(&Config, i64) -> Observations {
        move |config: &Config, now: i64| {
            config
                .tenants
                .iter()
                .map(|t| {
                    let list = t
                        .services()
                        .iter()
                        .map(|s| Observation {
                            id: s.id.to_owned(),
                            state: if t.slug == "acme" && s.id == "website" {
                                acme_website
                            } else {
                                State::Up
                            },
                            checked_at: Some(now),
                        })
                        .collect();
                    (t.slug.clone(), list)
                })
                .collect()
        }
    }

    fn unavailable(_: &Config) -> Result<Box<dyn Store>> {
        fail("database")
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn database_down_then_replay_keeps_current_json_and_history() {
        let root = testutil::temp_dir();
        let config = testutil::config(&root);
        let log = Arc::new(Mutex::new(Log::default()));
        let shared = Arc::clone(&log);
        let available = move |_: &Config| Ok(Box::new(Fake(Arc::clone(&shared))) as Box<dyn Store>);

        // First pass with the database available: history files appear.
        collect_once(
            &config,
            NOW,
            Deps {
                probe: &observe(State::Up),
                connect: &available,
            },
        )
        .unwrap();
        let history_path = config.public_dir.join("acme-history.json");
        let history_before = fs::read(&history_path).unwrap();

        // Database down: the outage opens locally, the current JSON is
        // published, the writes wait in the spool, history stays in place.
        let error = collect_once(
            &config,
            NOW + 60,
            Deps {
                probe: &observe(State::Down),
                connect: &unavailable,
            },
        );
        assert_eq!(error.unwrap_err().code, "database");
        let current = read_json(&config.public_dir.join("acme.json"));
        assert_eq!(current["services"][0]["state"], "down");
        assert_eq!(current["collectedAt"], clock::stamp(NOW + 60));
        assert_eq!(fs::read(&history_path).unwrap(), history_before);
        let pending = spool::inventory(&config.spool_dir(), &config, NOW + 60).unwrap().0;
        assert_eq!(pending.len(), 2);
        let health: Health = serde_json::from_slice(&fs::read(config.state_dir.join("health.json")).unwrap()).unwrap();
        assert!(!health.database_ok && !health.attempt_succeeded);
        assert_eq!(health.published_at, Some(clock::stamp(NOW + 60)));
        assert!(readiness(&config.state_dir.join("health.json"), NOW + 61).ready);

        // Still down a minute later: the outage stays open, no new opening.
        collect_once(
            &config,
            NOW + 120,
            Deps {
                probe: &observe(State::Down),
                connect: &unavailable,
            },
        )
        .unwrap_err();

        // Database back: the spool is replayed oldest first and emptied.
        log.lock().unwrap().applied.clear();
        collect_once(
            &config,
            NOW + 300,
            Deps {
                probe: &observe(State::Up),
                connect: &available,
            },
        )
        .unwrap();
        assert!(spool::inventory(&config.spool_dir(), &config, NOW + 300)
            .unwrap()
            .0
            .is_empty());
        let log = log.lock().unwrap();
        let transitions: Vec<&Op> = log
            .applied
            .iter()
            .flat_map(|e| &e.ops)
            .filter(|op| op.is_transition())
            .collect();
        assert_eq!(
            transitions,
            [
                &Op::OutageOpen {
                    service: "website".into(),
                    started_at: NOW + 60
                },
                &Op::OutageClose {
                    service: "website".into(),
                    started_at: NOW + 60,
                    ended_at: NOW + 300
                },
            ]
        );
        assert!(log
            .applied
            .iter()
            .all(|e| e.tenant == "acme" || !e.ops.iter().any(Op::is_transition)));
        assert_eq!(log.catalog_syncs, 1, "catalog written once while unchanged");
        assert_eq!(log.purged_for[0], ["acme", "demo"]);
        let history = read_json(&history_path);
        assert_eq!(history["generatedAt"], clock::stamp(NOW + 300));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_is_rebuilt_at_most_every_five_minutes() {
        let root = testutil::temp_dir();
        let config = testutil::config(&root);
        let log = Arc::new(Mutex::new(Log::default()));
        let shared = Arc::clone(&log);
        let available = move |_: &Config| Ok(Box::new(Fake(Arc::clone(&shared))) as Box<dyn Store>);
        for offset in [0, 60, 120, 299, 300] {
            collect_once(
                &config,
                NOW + offset,
                Deps {
                    probe: &observe(State::Up),
                    connect: &available,
                },
            )
            .unwrap();
        }
        assert_eq!(log.lock().unwrap().history_calls, 2 * config.tenants.len());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn each_public_file_holds_only_its_tenant() {
        let root = testutil::temp_dir();
        let config = testutil::config(&root);
        collect_once(
            &config,
            NOW,
            Deps {
                probe: &observe(State::Down),
                connect: &unavailable,
            },
        )
        .unwrap_err();
        for tenant in &config.tenants {
            let document = read_json(&config.public_dir.join(publish::current_name(&tenant.slug)));
            assert_eq!(document["tenant"], tenant.slug.as_str());
            let ids: Vec<&str> = document["services"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["id"].as_str().unwrap())
                .collect();
            let expected: Vec<&str> = tenant.services().iter().map(|s| s.id).collect();
            assert_eq!(ids, expected);
        }
        let demo = read_json(&config.public_dir.join("demo.json"));
        assert_eq!(demo["services"][0]["state"], "up");
        let names: Vec<_> = fs::read_dir(&config.public_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "no temporary or private file in the public directory");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_probe_result_is_unknown_and_keeps_the_outage() {
        let root = testutil::temp_dir();
        let config = testutil::config(&root);
        collect_once(
            &config,
            NOW,
            Deps {
                probe: &observe(State::Down),
                connect: &unavailable,
            },
        )
        .unwrap_err();
        let nothing = |_: &Config, _: i64| Observations::new();
        collect_once(
            &config,
            NOW + 60,
            Deps {
                probe: &nothing,
                connect: &unavailable,
            },
        )
        .unwrap_err();
        let state = load_state(&config.state_dir.join("state.json")).unwrap();
        assert_eq!(state.tenants["acme"]["website"].outage_started_at, Some(NOW));
        assert_eq!(state.tenants["acme"]["website"].state, State::Unknown);
        let current = read_json(&config.public_dir.join("acme.json"));
        assert_eq!(current["services"][0]["state"], "unknown");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabled_or_concurrent_runs_do_nothing() {
        let root = testutil::temp_dir();
        let mut config = testutil::config(&root);
        files::private_dir(&config.state_dir).unwrap();
        let lock = files::Lock::acquire(&config.state_dir.join(".collector.lock")).unwrap();
        let probe = observe(State::Up);
        let deps = || Deps {
            probe: &probe,
            connect: &unavailable,
        };
        assert_eq!(
            collect_once(&config, NOW, deps()).unwrap_err().code,
            "collector already running"
        );
        drop(lock);
        config.enabled = false;
        assert_eq!(
            collect_once(&config, NOW, deps()).unwrap_err().code,
            "collection disabled"
        );
        assert_eq!(fs::read_dir(&config.public_dir).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }
}
