use crate::error::{Context, Error, Result};
use crate::files;
use rusqlite::backup::{Backup, StepResult};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use rusqlite_migration::{Migrations, M};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, Semaphore};

pub mod collectors;
pub(crate) mod configuration;
pub(crate) mod domain;
pub(crate) mod domain_settings;
mod engine;
pub mod incidents;
#[path = "../admin/monitors/repo.rs"]
pub(crate) mod monitor_administration;
pub(crate) mod monitors;
mod outbox;
pub mod pages;
mod phase3;
pub mod public_status;
mod push;
pub(crate) mod quotas;

pub(crate) use phase3::Phase3Store;

pub use engine::{EngineSettings, ObservedCertificate, OutboxEvent, StoreSink};
pub(crate) use outbox::PendingDelivery;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrgScope {
    pub org_id: i64,
}

impl OrgScope {
    pub(crate) fn aad(&self, purpose: u8) -> [u8; 9] {
        let mut context = [purpose; 9];
        context[1..].copy_from_slice(&self.org_id.to_be_bytes());
        context
    }
}

const BOOTSTRAP: &str = include_str!("migrations/0001_init.sql");
const CERT_NOTICE: &str = include_str!("migrations/0002_cert_notice.sql");
const ADMINISTRATION: &str = include_str!("migrations/0003_administration.sql");
const MONITOR_TLS: &str = include_str!("migrations/0004_monitor_tls.sql");
const STATUS_PAGES: &str = pages::SCHEMA;
const INCIDENTS: &str = incidents::SCHEMA;
const PHASE5_REBUILD: M<'_> = M::up(include_str!("migrations/0011_phase5_monitors.sql")).foreign_key_check();
const NOTIFICATION_REBUILD: M<'_> = M::up(include_str!("migrations/0023_notification_kinds.sql")).foreign_key_check();
const MONITOR_REBUILD: M<'_> = M::up(include_str!("migrations/0024_monitor_kinds.sql")).foreign_key_check();
const COMPONENT_REBUILD: M<'_> = M::up(include_str!("migrations/0031_supplier_status.sql")).foreign_key_check();
const SUBSCRIBER_REBUILD: M<'_> = M::up(include_str!("migrations/0035_browser_notifications.sql")).foreign_key_check();
const SMS_REBUILD: M<'_> = M::up(include_str!("migrations/0036_sms.sql")).foreign_key_check();
/// Steps that drop a table others refer to. They run with foreign keys off, then checked.
const REBUILDS: &[M<'_>] = &[
    PHASE5_REBUILD,
    NOTIFICATION_REBUILD,
    MONITOR_REBUILD,
    COMPONENT_REBUILD,
    SUBSCRIBER_REBUILD,
    SMS_REBUILD,
];
const MIGRATION_STEPS: &[M<'_>] = &[
    M::up(BOOTSTRAP),
    M::up(CERT_NOTICE),
    M::up(ADMINISTRATION),
    M::up(MONITOR_TLS),
    M::up(STATUS_PAGES),
    M::up(INCIDENTS),
    M::up(include_str!("migrations/0007_collectors.sql")),
    M::up(include_str!("migrations/0008_collector_results.sql")),
    M::up(include_str!("migrations/0009_collector_administration.sql")),
    M::up(include_str!("migrations/0010_component_override_reasons.sql")),
    PHASE5_REBUILD,
    M::up(include_str!("migrations/0012_account_identity.sql")),
    M::up(include_str!("migrations/0013_platform_settings.sql")),
    M::up(include_str!("migrations/0014_monitor_created_at.sql")),
    M::up(include_str!("migrations/0015_collector_pairing.sql")),
    M::up(include_str!("migrations/0016_update_preferences.sql")),
    M::up(include_str!("migrations/0017_platform_users.sql")),
    M::up(include_str!("migrations/0018_page_branding.sql")),
    M::up(include_str!("migrations/0019_organisation_roles.sql")).foreign_key_check(),
    M::up(include_str!("migrations/0020_page_appearance.sql")),
    M::up(include_str!("migrations/0021_collector_update.sql")),
    M::up(include_str!("migrations/0022_user_groups.sql")),
    M::up(include_str!("migrations/0025_page_github_link.sql")),
    M::up(include_str!("migrations/0026_page_domains.sql")),
    // Numbered before the two above, which reached the main branch first.
    NOTIFICATION_REBUILD,
    MONITOR_REBUILD,
    M::up(include_str!("migrations/0027_incident_automation.sql")).foreign_key_check(),
    M::up(include_str!("migrations/0028_page_subscribers.sql")),
    M::up(include_str!("migrations/0029_incident_reports.sql")),
    M::up(include_str!("migrations/0030_public_response_times.sql")),
    COMPONENT_REBUILD,
    M::up(include_str!("migrations/0032_domain_expiry.sql")),
    M::up(include_str!("migrations/0033_domain_settings.sql")),
    M::up(include_str!("migrations/0034_maintenance_email.sql")),
    SUBSCRIBER_REBUILD,
    SMS_REBUILD,
    M::up(include_str!("migrations/0037_domain_refresh.sql")),
];
const READERS: usize = 4;
const DB_WAIT: Duration = Duration::from_secs(3);

type WriteJob = Box<dyn FnOnce(&mut Connection) + Send>;

#[derive(Clone)]
pub struct Store {
    writer: mpsc::Sender<WriteJob>,
    readers: Arc<ReadPool>,
    failed_heartbeats: Arc<Mutex<HashSet<(i64, i64)>>>,
}

struct ReadPool {
    permits: Arc<Semaphore>,
    connections: Mutex<Vec<Connection>>,
}

impl Store {
    pub const SCHEMA_VERSION: u32 = MIGRATION_STEPS.len() as u32;

    pub async fn open(data_dir: &Path) -> Result<Self> {
        Self::open_with_migrations(data_dir, MIGRATION_STEPS).await
    }

    /// Open an existing database without creating one at an unused path.
    pub async fn open_existing(data_dir: &Path) -> Result<Self> {
        let data_dir = data_dir.to_owned();
        tokio::task::spawn_blocking(move || Self::open_blocking_with_mode(&data_dir, MIGRATION_STEPS, false))
            .await
            .or_code("database startup task failed")?
    }

    /// Create a Phase 1 database fixture at the boundary before administration.
    #[doc(hidden)]
    pub async fn open_phase_one_fixture(data_dir: &Path) -> Result<Self> {
        Self::open_with_migrations(data_dir, &MIGRATION_STEPS[..2]).await
    }

    /// Create a fixture at the boundary before public status pages.
    #[doc(hidden)]
    pub async fn open_phase_two_fixture(data_dir: &Path) -> Result<Self> {
        Self::open_with_migrations(data_dir, &MIGRATION_STEPS[..4]).await
    }

    /// Create a fixture at the boundary before collectors.
    #[doc(hidden)]
    pub async fn open_phase_three_fixture(data_dir: &Path) -> Result<Self> {
        Self::open_with_migrations(data_dir, &MIGRATION_STEPS[..6]).await
    }

    /// Create a fixture at the schema shipped in 1.1.0.
    #[doc(hidden)]
    pub async fn open_phase_four_fixture(data_dir: &Path) -> Result<Self> {
        Self::open_with_migrations(data_dir, &MIGRATION_STEPS[..10]).await
    }

    async fn open_with_migrations(data_dir: &Path, steps: &'static [M<'static>]) -> Result<Self> {
        let data_dir = data_dir.to_owned();
        tokio::task::spawn_blocking(move || Self::open_blocking(&data_dir, steps))
            .await
            .or_code("database startup task failed")?
    }

    fn open_blocking(data_dir: &Path, steps: &[M<'_>]) -> Result<Self> {
        Self::open_blocking_with_mode(data_dir, steps, true)
    }

    fn open_blocking_with_mode(data_dir: &Path, steps: &[M<'_>], create: bool) -> Result<Self> {
        files::private_dir(data_dir)?;
        let migration_lock = files::open_private(&data_dir.join(".migration-lock"), true)?;
        migration_lock.lock().or_code("cannot lock database for migration")?;

        let path = data_dir.join("status-page.sqlite3");
        files::open_private(&path, create)?;
        let mut writer = if create {
            Connection::open(&path)?
        } else {
            Connection::open_with_flags(&path, OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE)?
        };
        writer.busy_timeout(DB_WAIT)?;
        writer.pragma_update(None, "journal_mode", "WAL")?;
        writer.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut writer, data_dir, steps)?;

        let mut connections = Vec::with_capacity(READERS);
        for _ in 0..READERS {
            let reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            reader.busy_timeout(DB_WAIT)?;
            reader.pragma_update(None, "foreign_keys", true)?;
            connections.push(reader);
        }
        let (sender, mut receiver) = mpsc::channel::<WriteJob>(64);
        std::thread::Builder::new()
            .name("sqlite-writer".into())
            .spawn(move || {
                while let Some(job) = receiver.blocking_recv() {
                    job(&mut writer);
                }
            })
            .or_code("cannot start database writer")?;
        Ok(Self {
            writer: sender,
            failed_heartbeats: Arc::default(),
            readers: Arc::new(ReadPool {
                permits: Arc::new(Semaphore::new(READERS)),
                connections: Mutex::new(connections),
            }),
        })
    }

    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write_with(f).await
    }

    /// Like `write`, with a caller's error type so rejected commands roll back too.
    pub(crate) async fn write_with<T, E>(
        &self,
        f: impl FnOnce(&mut Transaction<'_>) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        self.writer
            .send(Box::new(move |conn| {
                let result: std::result::Result<T, E> = (|| {
                    let mut tx = conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)
                        .map_err(Error::from)?;
                    let value = f(&mut tx)?;
                    tx.commit().map_err(Error::from)?;
                    Ok(value)
                })();
                let _ = send.send(result);
            }))
            .await
            .or_code("database writer stopped")?;
        receive.await.or_code("database writer stopped")?
    }

    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        // Reserve a reader before taking a blocking worker, so queued requests
        // do not occupy blocking threads. The worker holds it even if the caller cancels.
        let pool = self.readers.clone();
        let permit = pool
            .permits
            .clone()
            .acquire_owned()
            .await
            .or_code("database reader stopped")?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let conn = pool
                .connections
                .lock()
                .or_code("database reader stopped")?
                .pop()
                .ok_or(Error::Code("database reader unavailable"))?;
            let result = f(&conn);
            pool.connections.lock().or_code("database reader stopped")?.push(conn);
            result
        })
        .await
        .or_code("database read task failed")?
    }

    pub async fn check(&self) -> Result<()> {
        self.read(|conn| {
            conn.query_row("SELECT EXISTS(SELECT 1 FROM setting)", [], |_| Ok(()))?;
            Ok(())
        })
        .await?;
        if self
            .failed_heartbeats
            .lock()
            .or_code("heartbeat health unavailable")?
            .is_empty()
        {
            Ok(())
        } else {
            Err(Error::Code("heartbeat write failed"))
        }
    }

    pub async fn organization(&self, slug: &str) -> Result<OrgScope> {
        let slug = slug.to_owned();
        self.read(move |conn| {
            conn.query_row("SELECT id FROM organization WHERE slug = ?1", [slug], |row| {
                Ok(OrgScope { org_id: row.get(0)? })
            })
            .optional()?
            .ok_or(Error::NotFound)
        })
        .await
    }

    pub async fn backup(&self, path: &Path) -> Result<()> {
        let path = path.to_owned();
        self.read(move |conn| backup_to(conn, &path, false)).await
    }
}

fn migrate(conn: &mut Connection, data_dir: &Path, steps: &[M<'_>]) -> Result<()> {
    let migrations = Migrations::from_slice(steps);
    let current = migrations.current_version(conn).or_code("cannot read schema version")?;
    let current = usize::from(current);
    if current > steps.len() {
        return Err(Error::Code("database schema is newer than this binary"));
    }
    for next in current + 1..=steps.len() {
        let snapshot = data_dir.join(format!("before-{next:04}.sqlite3"));
        backup_to(conn, &snapshot, true)?;
        let rebuild = REBUILDS.contains(&steps[next - 1]);
        if rebuild {
            conn.pragma_update(None, "foreign_keys", false)?;
        }
        let result = migrations.to_version(conn, next).or_code("database migration failed");
        if rebuild {
            conn.pragma_update(None, "legacy_alter_table", false)?;
            conn.pragma_update(None, "foreign_keys", true)?;
        }
        result?;
    }
    Ok(())
}

pub(crate) fn backup_to(source: &Connection, path: &Path, replace: bool) -> Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = tempfile::NamedTempFile::new_in(parent).or_code("cannot create backup file")?;
    let mut target = Connection::open(temporary.path())?;
    {
        let snapshot = source.unchecked_transaction()?;
        snapshot.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
        let backup = Backup::new(&snapshot, &mut target)?;
        let mut last_attempt = Instant::now() + DB_WAIT;
        loop {
            match backup.step(256)? {
                StepResult::Done => break,
                StepResult::More => {
                    last_attempt = Instant::now() + DB_WAIT;
                }
                StepResult::Busy | StepResult::Locked if Instant::now() < last_attempt => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return Err(Error::Code("database backup did not finish")),
            }
        }
    }
    // A standalone copy should never depend on sidecar files.
    target.pragma_update(None, "journal_mode", "DELETE")?;
    target.close().map_err(|(_, error)| error)?;
    temporary.as_file().sync_all().or_code("cannot sync backup")?;
    if replace {
        temporary.persist(path).or_code("cannot save migration snapshot")?;
    } else {
        temporary
            .persist_noclobber(path)
            .or_code("cannot save backup to a new file")?;
    }
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .or_code("cannot sync backup directory")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_published_before_the_subscriptions_are_never_announced() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..27])
            .await
            .unwrap();
        let publish = |tx: &rusqlite::Transaction<'_>, id: i64| -> Result<()> {
            tx.execute(
                "INSERT INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at,
                                       published_at)
                 VALUES (?1, 1, 7, 'Outage', 'major', 'investigating', 0, 100, 100, 100)",
                [id],
            )?;
            tx.execute(
                "INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, ?1, 'investigating', 'Outage', 'Outage', 100)",
                [id],
            )?;
            Ok(())
        };
        previous
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (7, 1, 'example', 'published', 'public', 'Example', '', 'en', '[]')",
                    [],
                )?;
                publish(tx, 8)
            })
            .await
            .unwrap();
        drop(previous);

        let upgraded = Store::open(&data).await.unwrap();
        upgraded.write(move |tx| publish(tx, 9)).await.unwrap();
        let waiting: Vec<i64> = upgraded
            .read(|conn| {
                let mut query = conn.prepare("SELECT incident_id FROM incident_update WHERE announced = 0")?;
                let rows = query.query_map([], |row| row.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap();
        assert_eq!(waiting, [9]);
    }

    #[tokio::test]
    async fn supplier_migration_preserves_publication_and_component_references() {
        fn publication(conn: &Connection) -> Result<String> {
            Ok(conn.query_row(
                "SELECT json_array(p.revision, p.updated_at, p.lifecycle, c.public_id, c.name, c.published,
                                   c.group_id, c.monitor_id, c.latency_threshold_ms, c.public_response_times,
                                   c.operator_override, c.updated_at, r.reason, i.override_state)
                 FROM status_page p JOIN page_component c ON (c.org_id, c.page_id) = (p.org_id, p.id)
                 JOIN page_component_override_reason r ON (r.org_id, r.page_id, r.component_id) = (c.org_id, c.page_id, c.id)
                 JOIN incident_component i ON (i.org_id, i.page_id, i.component_id) = (c.org_id, c.page_id, c.id)",
                [],
                |row| row.get(0),
            )?)
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..30])
            .await
            .unwrap();
        previous
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                                          max_retries, timeout, resend_interval, upside_down, expiry_notification)
                     VALUES (1, 1, 'Example monitor', 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0);
                     INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'example', 'published', 'public', 'Example', '', 'en', '[]');
                     INSERT INTO page_group (id, org_id, page_id, name, description, position)
                     VALUES (1, 1, 1, 'Example group', '', 0);
                     INSERT INTO page_component (id, org_id, page_id, group_id, monitor_id, name, published,
                                                 operator_override, latency_threshold_ms, public_response_times)
                     VALUES (1, 1, 1, 1, 1, 'Example service', 1, 'major_outage', 100, 1),
                            (8, 1, 1, NULL, 1, 'Removed service', 0, NULL, NULL, 0);
                     DELETE FROM page_component WHERE id = 8;
                     INSERT INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
                     VALUES (1, 1, 1, 'Example incident', 'major', 'investigating', 0, 1, 1, 1);
                     INSERT INTO incident_component VALUES (1, 1, 1, 1, 'partial_outage');
                     INSERT INTO page_component_override_reason VALUES (1, 1, 1, 'Example reason');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let before = previous.read(publication).await.unwrap();
        drop(previous);

        let current = Store::open(&data).await.unwrap();
        assert_eq!(current.read(publication).await.unwrap(), before);
        current
            .write(|tx| {
                assert!(tx.query_row(
                    "SELECT supplier_url IS NULL AND supplier_component_id IS NULL FROM page_component WHERE id = 1",
                    [],
                    |row| row.get::<_, bool>(0),
                )?);
                let id = tx.query_row(
                    "INSERT INTO page_component (org_id, page_id, group_id, supplier_url, supplier_component_id)
                     VALUES (1, 1, 1, 'https://status.example.test/api/v2/summary.json', 'example') RETURNING id",
                    [],
                    |row| row.get::<_, i64>(0),
                )?;
                assert_eq!(id, 9);
                tx.execute("DELETE FROM page_group WHERE id = 1", [])?;
                tx.execute("DELETE FROM monitor WHERE id = 1", [])?;
                assert_eq!(
                    tx.query_row("SELECT id, group_id FROM page_component", [], |row| Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?
                    )),)?,
                    (id, None)
                );
                for table in ["incident_component", "page_component_override_reason"] {
                    let count =
                        tx.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get::<_, i64>(0))?;
                    assert_eq!(count, 0);
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn response_times_migration_preserves_existing_publication_and_measurements() {
        fn publication(conn: &Connection) -> Result<String> {
            Ok(conn.query_row(
                "SELECT json_array(p.public_id, p.revision, p.lifecycle, c.public_id, c.name, c.published,
                                   c.operator_override, h.ping_avg, d.ping_avg)
                 FROM status_page p JOIN page_component c ON c.org_id = p.org_id AND c.page_id = p.id
                 JOIN stat_hourly h ON h.org_id = c.org_id AND h.monitor_id = c.monitor_id
                 JOIN stat_daily d ON d.org_id = c.org_id AND d.monitor_id = c.monitor_id",
                [],
                |row| row.get(0),
            )?)
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..29])
            .await
            .unwrap();
        previous
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO monitor (id, org_id, name, active, location_id, kind, spec, interval, retry_interval,
                                          max_retries, timeout, resend_interval, upside_down, expiry_notification)
                     VALUES (1, 1, 'Example monitor', 1, 1, 'push', X'00', 60, 60, 0, 10, 0, 0, 0);
                     INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'example', 'published', 'public', 'Example', '', 'en', '[]');
                     INSERT INTO page_component (id, org_id, page_id, monitor_id, name, published, operator_override)
                     VALUES (1, 1, 1, 1, 'Example service', 1, 'major_outage');
                     INSERT INTO stat_hourly (org_id, monitor_id, timestamp, up, ping_avg) VALUES (1, 1, 0, 2, 20.5);
                     INSERT INTO stat_daily (org_id, monitor_id, timestamp, up, ping_avg) VALUES (1, 1, 0, 4, 25.);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let before = previous.read(publication).await.unwrap();
        drop(previous);

        let current = Store::open(&data).await.unwrap();
        assert_eq!(current.read(publication).await.unwrap(), before);
        current
            .write(|tx| {
                let enabled: bool = tx.query_row(
                    "SELECT public_response_times FROM page_component WHERE id = 1",
                    [],
                    |row| row.get(0),
                )?;
                assert!(!enabled);
                tx.execute("UPDATE page_component SET public_response_times = 1 WHERE id = 1", [])?;
                let revision: i64 =
                    tx.query_row("SELECT revision FROM status_page WHERE id = 1", [], |row| row.get(0))?;
                tx.execute("UPDATE monitor SET kind = 'group' WHERE id = 1", [])?;
                let revoked: (bool, i64) = tx.query_row(
                    "SELECT c.public_response_times, p.revision FROM status_page p
                     JOIN page_component c ON c.org_id = p.org_id AND c.page_id = p.id WHERE c.id = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(revoked, (false, revision + 1));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn incident_report_migration_preserves_published_incidents() {
        fn published_rows(conn: &Connection) -> Result<(String, String, String)> {
            Ok(conn.query_row(
                "SELECT json_array(p.public_id, p.slug, p.lifecycle, p.revision, p.updated_at),
                        json_array(i.public_id, i.name, i.impact, i.status, i.created_at, i.updated_at,
                                   i.published_at, i.resolved_at),
                        json_array(u.public_id, u.status, u.body_text, u.display_at)
                 FROM status_page p JOIN incident i ON (i.org_id, i.page_id) = (p.org_id, p.id)
                 JOIN incident_update u ON (u.org_id, u.incident_id) = (i.org_id, i.id)
                 WHERE p.id = 7",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..28])
            .await
            .unwrap();
        previous.write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (7, 1, 'example', 'published', 'public', 'Example', '', 'en', '[]');
                 INSERT INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at,
                                       published_at, resolved_at)
                 VALUES (8, 1, 7, 'Service interruption', 'major', 'resolved', 0, 100, 110, 100, 110);
                 INSERT INTO incident_update (org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, 8, 'resolved', 'Service restored', 'Service restored', 110);",
            )?;
            Ok(())
        }).await.unwrap();
        let before = previous.read(published_rows).await.unwrap();
        drop(previous);

        let upgraded = Store::open(&data).await.unwrap();
        let after = upgraded
            .read(|conn| {
                let reports: i64 = conn.query_row("SELECT count(*) FROM incident_report", [], |row| row.get(0))?;
                assert_eq!(reports, 0);
                published_rows(conn)
            })
            .await
            .unwrap();
        assert_eq!(after, before);
    }

    #[tokio::test]
    async fn maintenance_email_migration_preserves_existing_delivery_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..33])
            .await
            .unwrap();
        previous.write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (7, 1, 'example', 'published', 'public', 'Example', '', 'en', '[]');
                 INSERT INTO maintenance_announcement
                     (org_id, page_id, maintenance_id, occurrence, name, body_markdown, body_text, created_at, updated_at)
                 VALUES (1, 7, 1, '1000', 'Maintenance', 'Update', 'Update', 1, 1);
                 INSERT INTO page_delivery (id, org_id, page_id, request, expires_at, next_attempt_at, attempts)
                 VALUES (31, 1, 7, X'01', 100, 61, 1), (32, 1, 7, X'02', 100, 61, 0);
                 DELETE FROM page_delivery WHERE id = 32;",
            )?;
            Ok(())
        }).await.unwrap();
        drop(previous);

        Store::open(&data)
            .await
            .unwrap()
            .write(|tx| {
                assert!(tx.prepare("PRAGMA foreign_key_check")?.query([])?.next()?.is_none());
                assert!(tx
                    .prepare(
                        "SELECT 1 FROM page_delivery WHERE id = 31 AND request = X'01' AND expires_at = 100
                    AND next_attempt_at = 61 AND attempts = 1 AND announcement_id IS NULL",
                    )?
                    .exists([])?);
                assert!(tx.prepare(
                "SELECT 1 FROM maintenance_announcement WHERE email_started_at IS NULL AND email_due_at IS NULL",
            )?.exists([])?);
                tx.execute(
                    "INSERT INTO page_delivery (org_id, page_id, request, expires_at, next_attempt_at)
                 VALUES (1, 7, X'03', 100, 61)",
                    [],
                )?;
                assert_eq!(tx.last_insert_rowid(), 33);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn organisation_roles_migration_preserves_members_invites_and_tokens() {
        fn snapshot(conn: &Connection) -> Result<Vec<Vec<String>>> {
            [
                "SELECT json_array(org_id, account_id, role, created_at)
                 FROM membership ORDER BY org_id, account_id",
                "SELECT json_array(id, org_id, email, role, hex(code_hash), created_at, expires_at, accepted_at, revoked_at)
                 FROM invitation ORDER BY id",
                "SELECT json_array(id, org_id, hex(hash), name, scope, monitor_id, last_used_at, expires_at,
                                    issued_by, created_at, revoked_at)
                 FROM api_token ORDER BY id",
            ]
            .into_iter()
            .map(|sql| {
                let mut query = conn.prepare(sql)?;
                let rows = query.query_map([], |row| row.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .collect()
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..18])
            .await
            .unwrap();
        previous.write(|tx| {
            tx.execute_batch(
                "INSERT INTO account (id, email, password_hash, created_at)
                 VALUES (1, 'fixture-owner@example.test', 'fixture', 100),
                        (2, 'fixture-admin@example.test', 'fixture', 100),
                        (3, 'fixture-editor@example.test', 'fixture', 100),
                        (4, 'fixture-viewer@example.test', 'fixture', 100);
                 INSERT INTO membership VALUES
                     (1, 1, 'owner', 100), (1, 2, 'admin', 102), (1, 3, 'editor', 104), (1, 4, 'viewer', 106);
                 INSERT INTO invitation (id, org_id, email, role, code_hash, created_at, expires_at, accepted_at, revoked_at)
                 VALUES (1, 1, 'invited-owner@example.test', 'owner', CAST(printf('%032d', 1) AS BLOB), 100, 800, NULL, NULL),
                        (2, 1, 'invited-admin@example.test', 'admin', CAST(printf('%032d', 2) AS BLOB), 100, 800, 200, NULL),
                        (3, 1, 'invited-editor@example.test', 'editor', CAST(printf('%032d', 3) AS BLOB), 100, 800, NULL, 200),
                        (4, 1, 'invited-viewer@example.test', 'viewer', CAST(printf('%032d', 4) AS BLOB), 100, 800, NULL, NULL),
                        (8, 1, 'deleted-invite@example.test', 'viewer', CAST(printf('%032d', 8) AS BLOB), 100, 800, NULL, NULL);
                 DELETE FROM invitation WHERE id = 8;
                 INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at, last_used_at, expires_at)
                 VALUES (1, CAST(printf('%032d', 1) AS BLOB), 'Example owner token', 'admin', 1, 109, 112, 800),
                        (1, CAST(printf('%032d', 2) AS BLOB), 'Example admin token', 'admin', 2, 109, NULL, 800),
                        (1, CAST(printf('%032d', 3) AS BLOB), 'Example editor token', 'write', 3, 109, 114, NULL),
                        (1, CAST(printf('%032d', 4) AS BLOB), 'Example viewer token', 'read', 4, 109, NULL, NULL);",
            )?;
            Ok(())
        }).await.unwrap();
        let before = previous.read(snapshot).await.unwrap();
        drop(previous);

        let current = Store::open(&data).await.unwrap();
        assert_eq!(current.read(snapshot).await.unwrap(), before);
        current
            .write(|tx| {
                let id: i64 = tx.query_row(
                    "INSERT INTO invitation (org_id, email, role, code_hash, created_at, expires_at)
                 VALUES (1, 'next-invite@example.test', 'viewer', zeroblob(32), 110, 800) RETURNING id",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(id, 9);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn platform_users_migration_preserves_existing_accounts_memberships_and_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..16])
            .await
            .unwrap();
        previous
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO account (id, email, password_hash, platform_admin, created_at, disabled_at)
                 VALUES (1, 'admin@example.test', 'fixture', 1, 100, NULL),
                        (2, 'viewer@example.test', 'fixture', 0, 100, NULL),
                        (3, 'disabled@example.test', 'fixture', 1, 100, 200);
                 INSERT INTO membership VALUES (1, 1, 'owner', 100), (1, 2, 'viewer', 100);
                 INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
                 VALUES (2, zeroblob(32), 100, 100, 100);
                 INSERT INTO api_token (org_id, hash, name, scope, issued_by, created_at)
                 VALUES (1, zeroblob(32), 'Example read token', 'read', 2, 100);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(previous);

        let current = Store::open(&data).await.unwrap();
        current.read(|conn| {
            let mut query = conn.prepare(
                "SELECT a.platform_admin, a.can_create_organisations, a.disabled_at, m.role
                 FROM account a LEFT JOIN membership m ON m.account_id = a.id ORDER BY a.id",
            )?;
            let users = query.query_map([], |row| {
                Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?, row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<String>>(3)?))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(users, [
                (true, false, None, Some("owner".into())),
                (false, false, None, Some("viewer".into())),
                (true, false, Some(200), None),
            ]);
            for sql in [
                "SELECT count(*) FROM account_session WHERE account_id = 2 AND token_hash = zeroblob(32) AND revoked_at IS NULL",
                "SELECT count(*) FROM api_token WHERE issued_by = 2 AND hash = zeroblob(32) AND revoked_at IS NULL",
            ] {
                let active: i64 = conn.query_row(sql, [], |row| row.get(0))?;
                assert_eq!(active, 1);
            }
            Ok(())
        }).await.unwrap();
    }

    /// `0022_user_groups.sql` and `0025_page_github_link.sql` reached `main` first: databases already
    /// at version 23 hold both, and must still receive the domains.
    #[tokio::test]
    async fn a_database_with_user_groups_receives_page_domains() {
        fn groups(conn: &Connection) -> Result<Vec<String>> {
            let mut query = conn.prepare(
                "SELECT json_array(g.name, x.org_id, x.account_id, x.role)
                 FROM account_access x JOIN user_group g ON g.id = x.group_id ORDER BY g.id, x.account_id",
            )?;
            let rows = query.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..23])
            .await
            .unwrap();
        previous
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO account (id, email, password_hash, created_at)
                     VALUES (1, 'owner@example.test', 'fixture', 100), (2, 'support@example.test', 'fixture', 100);
                     INSERT INTO membership VALUES (1, 1, 'owner', 100);
                     INSERT INTO user_group VALUES (1, 'Support', 'support', 100);
                     INSERT INTO user_group_member VALUES (1, 2, 100);
                     INSERT INTO user_group_role VALUES (1, 1, 'editor', 100);
                     INSERT INTO status_page (id, org_id, slug, visibility, title, description, locale, footer_links, github_link)
                     VALUES (7, 1, 'example', 'public', 'Example', '', 'en', '[]', 0);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let before = previous.read(groups).await.unwrap();
        assert_eq!(before, [r#"["Support",1,2,"editor"]"#]);
        drop(previous);

        let current = Store::open(&data).await.unwrap();
        assert_eq!(current.read(groups).await.unwrap(), before);
        current
            .write(|tx| {
                tx.execute(
                    "INSERT INTO page_domain (org_id, page_id, hostname, token, created_at)
                     VALUES (1, 7, 'status.example.test', 'fixture', 110)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn domain_migrations_preserve_published_status_and_existing_data() {
        use crate::crypto::Key;
        use crate::phase3::Phase3;
        use crate::public_json::PublicProjection;

        async fn summary(store: &Store) -> Vec<u8> {
            let now = 1_800_000_000;
            let app = Phase3::new(
                store.clone(),
                &Key::from_bytes(&[7; 32]),
                "https://status.example.test/".parse().unwrap(),
                Vec::new(),
                None,
                Arc::new(move || now),
            )
            .unwrap();
            let page = app
                .public
                .resolve_page("status.example.test", Some("example"))
                .await
                .unwrap();
            serde_json::to_vec(&app.public.summary(&page, now).await.unwrap()).unwrap()
        }

        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let previous = Store::open_with_migrations(&data, &MIGRATION_STEPS[..31])
            .await
            .unwrap();
        previous
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'example', 'published', 'public', 'Service status', '', 'en', '[]');
                     INSERT INTO monitor (
                         id, org_id, name, active, location_id, kind, spec, interval, retry_interval, max_retries,
                         timeout, resend_interval, upside_down, expiry_notification
                     ) VALUES (1, 1, 'Service monitor', 1, 1, 'push', x'00', 60, 60, 0, 30, 0, 0, 0);
                     INSERT INTO page_component (id, org_id, page_id, monitor_id, name, published)
                     VALUES (1, 1, 1, 1, 'Example service', 1);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let before = summary(&previous).await;
        drop(previous);

        let expiry = Store::open_with_migrations(&data, &MIGRATION_STEPS[..32])
            .await
            .unwrap();
        assert_eq!(summary(&expiry).await, before);
        expiry
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO monitor (
                         id, org_id, name, active, location_id, kind, spec, interval, retry_interval, max_retries,
                         timeout, resend_interval, upside_down, expiry_notification
                     ) VALUES (2, 1, 'Domain monitor', 1, 1, 'domain', x'00', 86400, 86400, 0, 30, 0, 0, 0);
                     INSERT INTO monitor_domain_check (org_id, monitor_id, attempted_at, rdap_expires_on)
                     VALUES (1, 2, 5, '2030-01-01');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        drop(expiry);
        let current = Store::open(&data).await.unwrap();
        assert_eq!(summary(&current).await, before);
        current
            .read(|conn| {
                let stored: Vec<u8> = conn.query_row("SELECT spec FROM monitor WHERE id = 1", [], |row| row.get(0))?;
                assert_eq!(stored, [0]);
                let expiry: String = conn.query_row(
                    "SELECT rdap_expires_on FROM monitor_domain_check WHERE org_id = 1 AND monitor_id = 2",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(expiry, "2030-01-01");
                for sql in [
                    "SELECT count(*) FROM monitor_domain_notice",
                    "SELECT count(*) FROM monitor_domain_settings",
                ] {
                    let count: i64 = conn.query_row(sql, [], |row| row.get(0))?;
                    assert_eq!(count, 0);
                }
                Ok(())
            })
            .await
            .unwrap();
    }
    #[tokio::test]
    async fn browser_migration_preserves_email_and_retires_subscriptions_on_address_change() {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let before = Store::open_with_migrations(&data, &MIGRATION_STEPS[..34])
            .await
            .unwrap();
        before.write(|tx| {
            tx.execute_batch(
                "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                 VALUES (1, 1, 'example', 'published', 'public', 'Status', '', 'en', '[]');
                 INSERT INTO page_subscription VALUES (1, 1, 'email');
                 INSERT INTO page_subscriber VALUES (1, 1, 1, 'email', X'01', zeroblob(32), 1, 0, 0),
                                                    (50, 1, 1, 'email', X'01', randomblob(32), 1, 0, 0);
                 DELETE FROM page_subscriber WHERE id = 50;
                 INSERT INTO incident (id, org_id, page_id, name, impact, status, automatic, created_at, updated_at, published_at)
                 VALUES (1, 1, 1, 'Test', 'minor', 'investigating', 0, 1, 1, 1);
                 INSERT INTO incident_update (id, org_id, incident_id, status, body_markdown, body_text, display_at)
                 VALUES (1, 1, 1, 'investigating', 'Started', 'Started', 1);
                 INSERT INTO page_delivery (org_id, page_id, subscriber_id, incident_id, update_id, expires_at, next_attempt_at)
                 VALUES (1, 1, 1, 1, 1, 10, 1);",
            )?;
            Ok(())
        }).await.unwrap();
        drop(before);
        let current = Store::open(&data).await.unwrap();
        current.write(|tx| {
            assert_eq!(tx.query_row("SELECT kind FROM page_subscription", [], |row| row.get::<_, String>(0))?, "email");
            assert_eq!(tx.query_row("SELECT subscriber_id FROM page_delivery", [], |row| row.get::<_, i64>(0))?, 1);
            let add = "INSERT INTO page_subscriber (org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
                       VALUES (1, 1, 'browser', X'02', zeroblob(32), 1, 0, 2)";
            tx.execute(add, [])?;
            assert_eq!(tx.last_insert_rowid(), 51);
            tx.execute(
                "INSERT INTO page_delivery (org_id, page_id, subscriber_id, incident_id, update_id, expires_at, next_attempt_at)
                 VALUES (1, 1, 51, 1, 1, 10, 1)",
                [],
            )?;
            tx.execute("UPDATE status_page SET slug = 'new' WHERE id = 1", [])?;
            assert_eq!(tx.query_row("SELECT subscriber_id FROM page_delivery", [], |row| row.get::<_, i64>(0))?, 1);
            tx.execute(add, [])?;
            tx.execute_batch(
                "INSERT INTO page_domain (org_id, page_id, hostname, token, created_at)
                 VALUES (1, 1, 'status.example.org', 'fixture', 0);
                 UPDATE page_domain SET active = 1;"
            )?;
            assert_eq!(tx.query_row("SELECT kind FROM page_subscriber", [], |row| row.get::<_, String>(0))?, "email");
            tx.execute(add, [])?;
            tx.execute("DELETE FROM status_page WHERE id = 1", [])?;
            assert_eq!(tx.query_row("SELECT count(*) FROM page_subscriber", [], |row| row.get::<_, i64>(0))?, 0);
            Ok(())
        }).await.unwrap();
    }
}
