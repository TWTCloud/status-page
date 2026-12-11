//! PostgreSQL storage: outage transitions, daily summaries, published events.

use crate::clock;
use crate::config::{Config, Tenant};
use crate::error::{fail, Context, Error, Result};
use crate::files;
use crate::spool::Entry;
use crate::state::Op;
use crate::tls;
use postgres::{Client, Transaction};
use serde::Serialize;
use std::path::Path;
use std::time::Duration;

pub const MARKER: &str = "status-delivery-v2";
pub const HISTORY_DAYS: i64 = 90;
const MAX_EVENTS: i64 = 100;
const MAX_UPDATES_PER_EVENT: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct DailyRow {
    pub service: String,
    pub day: String,
    pub checks: i32,
    pub up_checks: i32,
    pub unknown_checks: i32,
    pub down_seconds: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EventUpdate {
    pub state: String,
    pub message: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub state: String,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub updates: Vec<EventUpdate>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    pub daily: Vec<DailyRow>,
    pub events: Vec<Event>,
}

/// Database side of a collection pass; a fake implements it in tests.
pub trait Store {
    fn sync_catalog(&mut self, config: &Config) -> Result<()>;
    fn apply(&mut self, entry: &Entry) -> Result<()>;
    /// Deletes old daily rows and old closed outages; never events.
    fn purge(&mut self, tenants: &[String], retention_days: i32, batch: i64) -> Result<(u64, u64)>;
    fn history(&mut self, tenant: &Tenant) -> Result<History>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `postgres[ql]://user:password@host[:port]/database[?ignored]`
pub fn parse_uri(value: &str) -> Result<Target> {
    let invalid = || Error::new("invalid database URI");
    if value.len() > 8192 || value.chars().any(char::is_control) || value.contains('#') {
        return Err(invalid());
    }
    let rest = value
        .strip_prefix("postgresql://")
        .or_else(|| value.strip_prefix("postgres://"))
        .ok_or_else(invalid)?;
    let rest = rest.split_once('?').map_or(rest, |(before, _)| before);
    let (authority, database) = rest.split_once('/').ok_or_else(invalid)?;
    let (userinfo, hostport) = authority.rsplit_once('@').ok_or_else(invalid)?;
    let (user, password) = userinfo.split_once(':').ok_or_else(invalid)?;
    let (host, port) = match hostport.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(invalid)?),
        None => (hostport, 5432),
    };
    let database = percent_decode(database).ok_or_else(invalid)?;
    let user = percent_decode(user).ok_or_else(invalid)?;
    let password = percent_decode(password).ok_or_else(invalid)?;
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && !host.contains("..")
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-');
    let database_ok = (1..=128).contains(&database.len())
        && database
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
    if !host_ok
        || !database_ok
        || user.is_empty()
        || password.is_empty()
        || (user.clone() + &password).chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(Target {
        host: host.to_owned(),
        port,
        database,
        user,
        password,
    })
}

/// TLS is mandatory and the server certificate must match the approved
/// SHA-256 digest; host name and chain are deliberately not used.
pub fn connect_client(config: &Config, credential_file: &Path) -> Result<Client> {
    let raw = files::read_credential(credential_file)?;
    let target = parse_uri(std::str::from_utf8(&raw).or_code("invalid database URI")?.trim())?;
    let pin = tls::parse_fingerprint(&config.database_cert_sha256).or_code("approved TLS fingerprint required")?;
    let connector =
        tokio_postgres_rustls::MakeRustlsConnect::new(tls::client_config(pin).or_code("TLS configuration")?);
    let mut pg = postgres::Config::new();
    pg.host(&target.host)
        .port(target.port)
        .dbname(&target.database)
        .user(&target.user)
        .password(&target.password)
        .ssl_mode(postgres::config::SslMode::Require)
        .connect_timeout(Duration::from_secs(10))
        .keepalives_idle(Duration::from_secs(30))
        .application_name("status-page");
    pg.connect(connector).map_err(|e| Error::database(&e))
}

pub struct Pg {
    client: Client,
    schema: String,
}

impl Pg {
    pub fn connect(config: &Config, credential_file: &Path) -> Result<Pg> {
        Ok(Pg {
            client: connect_client(config, credential_file)?,
            schema: config.schema.clone(),
        })
    }
}

fn db(error: postgres::Error) -> Error {
    Error::database(&error)
}

/// Bounded transaction on the marked schema, in UTC.
fn begin<'a>(client: &'a mut Client, schema: &str, read_only: bool) -> Result<Transaction<'a>> {
    if !crate::config::valid_schema(schema) {
        return fail("invalid schema");
    }
    let mut tx = client.transaction().map_err(db)?;
    if read_only {
        tx.batch_execute("SET TRANSACTION READ ONLY").map_err(db)?;
    }
    tx.batch_execute(&format!(
        "SET LOCAL statement_timeout = '3s'; SET LOCAL lock_timeout = '1s'; \
         SET LOCAL TimeZone = 'UTC'; SET LOCAL search_path TO \"{schema}\", pg_catalog"
    ))
    .map_err(db)?;
    let row = tx
        .query_opt(
            "SELECT pg_catalog.obj_description(oid, 'pg_namespace') FROM pg_catalog.pg_namespace WHERE nspname = $1",
            &[&schema],
        )
        .map_err(db)?;
    if row.and_then(|r| r.get::<_, Option<String>>(0)).as_deref() != Some(MARKER) {
        return fail("schema marker mismatch");
    }
    Ok(tx)
}

const STAMP: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS"Z"'"#;

fn int(value: u32) -> Result<i32> {
    i32::try_from(value).or_code("counter out of range")
}

impl Store for Pg {
    fn sync_catalog(&mut self, config: &Config) -> Result<()> {
        let mut tx = begin(&mut self.client, &self.schema, false)?;
        for tenant in &config.tenants {
            tx.execute(
                "INSERT INTO status_tenants(slug, name) VALUES ($1, $2) ON CONFLICT (slug) DO UPDATE \
                 SET name = excluded.name WHERE status_tenants.name IS DISTINCT FROM excluded.name",
                &[&tenant.slug, &tenant.name],
            )
            .map_err(db)?;
            for (order, service) in tenant.services().into_iter().enumerate() {
                tx.execute(
                    "INSERT INTO status_services(tenant_slug, service_id, name, display_order) VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (tenant_slug, service_id) DO UPDATE SET name = excluded.name, display_order = excluded.display_order \
                     WHERE (status_services.name, status_services.display_order) IS DISTINCT FROM (excluded.name, excluded.display_order)",
                    &[&tenant.slug, &service.id, &service.name, &(order as i32)],
                )
                .map_err(db)?;
            }
        }
        tx.commit().map_err(db)
    }

    fn apply(&mut self, entry: &Entry) -> Result<()> {
        let mut tx = begin(&mut self.client, &self.schema, false)?;
        let tenant = &entry.tenant;
        let (mut services, mut days, mut checks, mut ups, mut unknowns, mut downs) =
            (vec![], vec![], vec![], vec![], vec![], vec![]);
        for op in &entry.ops {
            match op {
                Op::OutageOpen { service, started_at } => {
                    // One open outage per service, even if a pass is replayed.
                    tx.execute(
                        "INSERT INTO status_outages(tenant_slug, service_id, started_at) \
                         SELECT $1, $2, to_timestamp($3::float8) WHERE NOT EXISTS (SELECT 1 FROM status_outages \
                         WHERE tenant_slug = $1 AND service_id = $2 AND ended_at IS NULL) ON CONFLICT DO NOTHING",
                        &[tenant, service, &(*started_at as f64)],
                    )
                    .map_err(db)?;
                }
                Op::OutageClose {
                    service,
                    started_at,
                    ended_at,
                } => {
                    let closed = tx
                        .execute(
                            "UPDATE status_outages SET ended_at = to_timestamp($3::float8) WHERE tenant_slug = $1 \
                             AND service_id = $2 AND ended_at IS NULL AND started_at <= to_timestamp($3::float8)",
                            &[tenant, service, &(*ended_at as f64)],
                        )
                        .map_err(db)?;
                    if closed == 0 {
                        // The opening was lost (spool retention): record the whole outage.
                        tx.execute(
                            "INSERT INTO status_outages(tenant_slug, service_id, started_at, ended_at) \
                             VALUES ($1, $2, to_timestamp($3::float8), to_timestamp($4::float8)) ON CONFLICT DO NOTHING",
                            &[tenant, service, &(*started_at as f64), &(*ended_at as f64)],
                        )
                        .map_err(db)?;
                    }
                }
                Op::Daily {
                    service,
                    day,
                    checks: c,
                    up_checks,
                    unknown_checks,
                    down_seconds,
                } => {
                    services.push(service.clone());
                    days.push(clock::date(*day));
                    checks.push(int(*c)?);
                    ups.push(int(*up_checks)?);
                    unknowns.push(int(*unknown_checks)?);
                    downs.push(int(*down_seconds)?);
                }
            }
        }
        if !services.is_empty() {
            // Counters only grow during a day: the row with more checks is
            // the more complete one, whatever order passes are replayed in.
            tx.execute(
                "INSERT INTO status_daily(tenant_slug, service_id, day, checks, up_checks, unknown_checks, down_seconds) \
                 SELECT $1, s, d::date, c, u, k, ds FROM unnest($2::text[], $3::text[], $4::int4[], $5::int4[], $6::int4[], $7::int4[]) \
                 AS t(s, d, c, u, k, ds) ON CONFLICT (tenant_slug, service_id, day) DO UPDATE SET checks = excluded.checks, \
                 up_checks = excluded.up_checks, unknown_checks = excluded.unknown_checks, down_seconds = excluded.down_seconds \
                 WHERE excluded.checks >= status_daily.checks",
                &[tenant, &services, &days, &checks, &ups, &unknowns, &downs],
            )
            .map_err(db)?;
        }
        tx.commit().map_err(db)
    }

    fn purge(&mut self, tenants: &[String], retention_days: i32, batch: i64) -> Result<(u64, u64)> {
        let tenants = tenants.to_vec();
        let mut tx = begin(&mut self.client, &self.schema, false)?;
        let daily = tx
            .execute(
                "DELETE FROM status_daily WHERE (tenant_slug, service_id, day) IN (SELECT tenant_slug, service_id, day \
                 FROM status_daily WHERE tenant_slug = ANY($1) AND day < current_date - $2::int ORDER BY day LIMIT $3)",
                &[&tenants, &retention_days, &batch],
            )
            .map_err(db)?;
        let outages = tx
            .execute(
                "DELETE FROM status_outages WHERE (tenant_slug, service_id, started_at) IN (SELECT tenant_slug, service_id, \
                 started_at FROM status_outages WHERE tenant_slug = ANY($1) AND ended_at IS NOT NULL \
                 AND ended_at < now() - make_interval(days => $2::int) ORDER BY ended_at LIMIT $3)",
                &[&tenants, &retention_days, &batch],
            )
            .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok((daily, outages))
    }

    fn history(&mut self, tenant: &Tenant) -> Result<History> {
        let mut tx = begin(&mut self.client, &self.schema, true)?;
        let daily = tx
            .query(
                "SELECT service_id, to_char(day, 'YYYY-MM-DD'), checks, up_checks, unknown_checks, down_seconds \
                 FROM status_daily WHERE tenant_slug = $1 AND day > current_date - $2::int",
                &[&tenant.slug, &(HISTORY_DAYS as i32)],
            )
            .map_err(db)?
            .into_iter()
            .map(|r| DailyRow {
                service: r.get(0),
                day: r.get(1),
                checks: r.get(2),
                up_checks: r.get(3),
                unknown_checks: r.get(4),
                down_seconds: r.get(5),
            })
            .collect();
        let mut events: Vec<Event> = tx
            .query(
                &format!(
                    "SELECT event_id::text, kind, title, state, to_char(starts_at, {STAMP}), to_char(ends_at, {STAMP}), \
                     to_char(created_at, {STAMP}), to_char(updated_at, {STAMP}) FROM status_events \
                     WHERE tenant_slug = $1 AND published AND (state NOT IN ('resolved', 'completed') \
                     OR updated_at >= now() - make_interval(days => $2::int)) \
                     ORDER BY coalesce(starts_at, created_at) DESC, event_id LIMIT $3"
                ),
                &[&tenant.slug, &(HISTORY_DAYS as i32), &MAX_EVENTS],
            )
            .map_err(db)?
            .into_iter()
            .map(|r| Event {
                id: r.get(0),
                kind: r.get(1),
                title: r.get(2),
                state: r.get(3),
                starts_at: r.get(4),
                ends_at: r.get(5),
                created_at: r.get(6),
                updated_at: r.get(7),
                updates: Vec::new(),
            })
            .collect();
        let ids: Vec<String> = events.iter().map(|e| e.id.clone()).collect();
        if !ids.is_empty() {
            let rows = tx
                .query(
                    &format!(
                        "SELECT event_id::text, state, message, to_char(created_at, {STAMP}) FROM status_event_updates \
                         WHERE event_id::text = ANY($1) ORDER BY created_at DESC, update_id"
                    ),
                    &[&ids],
                )
                .map_err(db)?;
            for row in rows {
                let id: String = row.get(0);
                if let Some(event) = events.iter_mut().find(|e| e.id == id) {
                    if event.updates.len() < MAX_UPDATES_PER_EVENT {
                        event.updates.push(EventUpdate {
                            state: row.get(1),
                            message: row.get(2),
                            created_at: row.get(3),
                        });
                    }
                }
            }
        }
        tx.commit().map_err(db)?;
        Ok(History { daily, events })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_parsing() {
        let target = parse_uri("postgresql://us%40er:p%2Fw@db.example.com:6543/app_db?sslmode=require").unwrap();
        assert_eq!(
            target,
            Target {
                host: "db.example.com".into(),
                port: 6543,
                database: "app_db".into(),
                user: "us@er".into(),
                password: "p/w".into()
            }
        );
        assert_eq!(parse_uri("postgres://u:p@db.example.com/d").unwrap().port, 5432);
        for bad in [
            "mysql://u:p@h/d",
            "postgresql://u@h/d",
            "postgresql://u:p@h:0/d",
            "postgresql://u:p@h/",
            "postgresql://u:p@h/d#x",
            "postgresql://u:p@ba..d/d",
            "postgresql://u:p@h/d\n",
        ] {
            assert!(parse_uri(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn uri_errors_never_echo_the_value() {
        let error = parse_uri("postgresql://user:secret-password@h").unwrap_err();
        assert!(!format!("{error} {error:?}").contains("secret"));
    }
}
