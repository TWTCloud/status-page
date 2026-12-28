use super::{Digest, Denied};
use crate::error::Result;
use crate::http::admin::credential_digest;
use axum::http::HeaderMap;
use ipnet::IpNet;
use rusqlite::{params, Connection, Transaction};
use std::net::{IpAddr, Ipv6Addr};

const WINDOW: i64 = 15 * 60;
const HOUR: i64 = 60 * 60;
const DAY: i64 = 24 * HOUR;
const ADDRESS_ATTEMPTS: i64 = 30;
const CUSTOMER_ATTEMPTS: i64 = 4 * ADDRESS_ATTEMPTS;
/// Several customers may share a /48: one of them must not lock out the others.
const SITE_ATTEMPTS: i64 = 10 * CUSTOMER_ATTEMPTS;
/// One subscriber usually holds a whole IPv6 /64, but a provider may hand out up to a /48.
const SUBSCRIBER: u32 = 64;
const CUSTOMER: u32 = 56;
const SITE: u32 = 48;
const MAX_PROXY_HOPS: usize = 16;
const FAILURE_THRESHOLD: usize = 5;
const MAX_BACKOFF_EXPONENT: u32 = 8;

pub(super) fn address(peer: IpAddr, trusted_proxies: &[IpNet], headers: &HeaderMap) -> IpAddr {
    let peer = peer.to_canonical();
    let trusted = |ip: &IpAddr| trusted_proxies.iter().any(|net| net.contains(ip));
    if !trusted(&peer) {
        return peer;
    }
    // A configured proxy appends its peer. Stop at the first untrusted hop.
    let hops = headers.get_all("x-forwarded-for").iter().rev().flat_map(|value| {
        value.to_str().unwrap_or_default().rsplit(',')
    });
    for hop in hops.take(MAX_PROXY_HOPS) {
        let Ok(ip) = hop.trim().parse::<IpAddr>() else { return peer };
        let ip = ip.to_canonical();
        if !trusted(&ip) {
            return ip;
        }
    }
    peer
}

pub(super) fn admit_address(tx: &Transaction<'_>, ip: IpAddr, now: i64) -> Result<Option<i64>> {
    admit_network(tx, "auth", ip, now)
}

/// Round trips to an identity provider start from a link, which keeps them apart from the
/// password sign-ins of the address.
pub(super) fn admit_round_trip(tx: &Transaction<'_>, ip: IpAddr, now: i64) -> Result<Option<i64>> {
    admit_network(tx, "trip", ip, now)
}

pub(super) fn admit_pre_session(tx: &Transaction<'_>, ip: IpAddr, now: i64) -> Result<Option<i64>> {
    admit_network(tx, "pre", ip, now)
}

fn admit_network(tx: &Transaction<'_>, purpose: &str, ip: IpAddr, now: i64) -> Result<Option<i64>> {
    let limits = [
        (format!("{purpose}/{}", network(ip, SUBSCRIBER)), ADDRESS_ATTEMPTS),
        (format!("{purpose}/customer/{}", network(ip, CUSTOMER)), CUSTOMER_ATTEMPTS),
        (format!("{purpose}/site/{}", network(ip, SITE)), SITE_ATTEMPTS),
    ];
    for (subject, quota) in limits {
        if let Some(wait) = bucket(tx, "address", &subject, now, WINDOW, quota)? {
            return Ok(Some(wait));
        }
    }
    Ok(None)
}

pub(super) fn admit_mail(tx: &Transaction<'_>, purpose: &str, email: &str, now: i64) -> Result<bool> {
    Ok(bucket(tx, "account", &format!("mail/{purpose}/{email}"), now, 60, 1)?.is_none())
}

/// One code by email for a sign-up. The narrowest limits come first, so that one network cannot use
/// up what the whole instance may send.
pub(super) fn admit_sign_up_code(tx: &Transaction<'_>, ip: IpAddr, email: &str, now: i64) -> Result<bool> {
    let limits = [
        ("address", format!("sign-up/code/{}", network(ip, SUBSCRIBER)), HOUR, 5),
        ("address", format!("sign-up/code/site/{}", network(ip, SITE)), HOUR, 20),
        ("account", format!("sign-up/minute/{email}"), 60, 1),
        ("account", format!("sign-up/day/{email}"), DAY, 5),
        ("address", "sign-up/instance".to_owned(), HOUR, 100),
    ];
    for (subject_type, subject, window, quota) in limits {
        if bucket(tx, subject_type, &subject, now, window, quota)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn admit_sign_up(tx: &Transaction<'_>, ip: IpAddr, now: i64) -> Result<Option<i64>> {
    let limits = [
        (format!("sign-up/account/{}", network(ip, SUBSCRIBER)), 3),
        (format!("sign-up/account/site/{}", network(ip, SITE)), 12),
    ];
    for (subject, quota) in limits {
        if let Some(wait) = bucket(tx, "address", &subject, now, DAY, quota)? {
            return Ok(Some(wait));
        }
    }
    Ok(None)
}

pub(crate) enum Admission {
    Granted,
    /// Too many requests, whatever the address typed.
    Busy,
    /// This address has had its share. Saying so would tell that somebody asked for it.
    Silent,
}

/// One confirmation by email for the subscription to a page. An address is protected across every
/// page: a stranger may have typed it. `email` is a keyed digest, and so is not the address.
pub(crate) fn admit_subscription(
    tx: &Transaction<'_>,
    ip: IpAddr,
    page: &str,
    email: &str,
    now: i64,
) -> Result<Admission> {
    let sources = [
        (format!("subscription/{}", network(ip, SUBSCRIBER)), 10),
        (format!("subscription/site/{}", network(ip, SITE)), 40),
        (format!("subscription/page/{page}"), 200),
        ("subscription/instance".to_owned(), 1000),
    ];
    for (subject, quota) in sources {
        if bucket(tx, "address", &subject, now, HOUR, quota)?.is_some() {
            return Ok(Admission::Busy);
        }
    }
    let addresses = [
        (format!("subscription/minute/{page}/{email}"), 60, 1),
        (format!("subscription/day/{email}"), DAY, 10),
    ];
    for (subject, window, quota) in addresses {
        if bucket(tx, "account", &subject, now, window, quota)?.is_some() {
            return Ok(Admission::Silent);
        }
    }
    Ok(Admission::Granted)
}

pub(crate) fn admit_sms_code(tx: &Transaction<'_>, id: i64, now: i64) -> Result<bool> {
    Ok(bucket(tx, "account", &format!("sms/code/{id}"), now, DAY, 5)?.is_none())
}

pub(crate) fn admit_sms_request(tx: &Transaction<'_>, address_digest: &str, now: i64) -> Result<bool> {
    let subject = format!("sms/invite/{address_digest}");
    Ok(bucket(tx, "account", &subject, now, HOUR, 3)?.is_none())
}

/// The part of the daily confirmations of an organisation that one network may ask for: a single
/// visitor must not leave none to the others.
pub(crate) fn admit_subscription_share(
    tx: &Transaction<'_>,
    ip: IpAddr,
    org_id: i64,
    share: u32,
    now: i64,
) -> Result<bool> {
    let subject = format!("subscription/organisation/{org_id}/{}", network(ip, SITE));
    Ok(bucket(tx, "address", &subject, now, DAY, share.into())?.is_none())
}

/// The network of an IPv6 address. An IPv4 address stands for itself.
fn network(ip: IpAddr, prefix: u32) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & (u128::MAX << (128 - prefix)))),
    }
}

fn bucket(
    tx: &Transaction<'_>,
    subject_type: &'static str,
    subject: &str,
    now: i64,
    window: i64,
    quota: i64,
) -> Result<Option<i64>> {
    let hash = credential_digest(subject);
    let allowed = tx.execute(
        "INSERT INTO login_throttle (subject_type, subject_hash, window_start, failures, next_attempt_at)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT (subject_type, subject_hash) DO UPDATE SET
          window_start = CASE WHEN next_attempt_at <= ?3 THEN ?3 ELSE window_start END,
          failures = CASE WHEN next_attempt_at <= ?3 THEN 1 ELSE failures + 1 END,
          next_attempt_at = CASE WHEN next_attempt_at <= ?3 THEN ?4 ELSE next_attempt_at END
         WHERE next_attempt_at <= ?3 OR failures < ?5",
        params![subject_type, hash, now, now + window, quota],
    )?;
    if allowed == 1 {
        Ok(None)
    } else {
        Ok(Some(tx.query_row(
            "SELECT next_attempt_at - ?3 FROM login_throttle WHERE subject_type = ?1 AND subject_hash = ?2",
            params![subject_type, hash, now],
            |row| row.get(0),
        )?))
    }
}

/// Five digest-keyed slots retain exact failure times in the existing throttle
/// table. Age each failure independently, including across old window boundaries.
#[derive(Clone, Copy)]
pub(super) struct LoginFailures([Digest; FAILURE_THRESHOLD]);

impl LoginFailures {
    pub fn for_email(email: &str) -> Self {
        Self(std::array::from_fn(|slot| {
            credential_digest(&format!("login/{slot}/{email}"))
        }))
    }

    pub fn blocked(&self, db: &Connection, now: i64) -> Result<Option<Denied>> {
        let next: Option<i64> = db.query_row(
            "SELECT MAX(next_attempt_at) FROM login_throttle
             WHERE subject_type = 'account' AND subject_hash IN (?1, ?2, ?3, ?4, ?5) AND next_attempt_at > ?6",
            self.params(now),
            |row| row.get(0),
        )?;
        Ok(next.map(|at| Denied::Delayed(at - now)))
    }

    pub fn record(&self, tx: &Transaction<'_>, now: i64) -> Result<()> {
        let mut query = tx.prepare(
            "SELECT subject_hash, failures FROM login_throttle
             WHERE subject_type = 'account' AND subject_hash IN (?1, ?2, ?3, ?4, ?5) AND window_start > ?6
             ORDER BY window_start, failures"
        )?;
        let recent = query.query_map(self.params(now.saturating_sub(WINDOW)), |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, u32>(1)?))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        let slot = self.0.iter().find(|hash| !recent.iter().any(|(used, _)| used.as_slice() == **hash))
            .map_or_else(|| recent[0].0.as_slice(), |hash| hash.as_slice());
        let reached = recent.len() >= FAILURE_THRESHOLD - 1;
        let exponent = recent.last().map_or(0, |row| row.1).saturating_sub(FAILURE_THRESHOLD as u32 - 1);
        let exponent = exponent.min(MAX_BACKOFF_EXPONENT);
        let failures = if reached { FAILURE_THRESHOLD as u32 + exponent } else { recent.len() as u32 + 1 };
        let delay = if reached { 1 << exponent } else { 0 };
        tx.execute(
            "INSERT INTO login_throttle (subject_type, subject_hash, window_start, failures, next_attempt_at)
             VALUES ('account', ?1, ?2, ?3, ?4)
             ON CONFLICT (subject_type, subject_hash) DO UPDATE SET
                window_start = excluded.window_start, failures = excluded.failures, next_attempt_at = excluded.next_attempt_at",
            params![slot, now, failures, now + delay],
        )?;
        Ok(())
    }

    pub fn clear(&self, tx: &Transaction<'_>) -> Result<()> {
        tx.execute(
            "DELETE FROM login_throttle WHERE subject_type = 'account' AND subject_hash IN (?1, ?2, ?3, ?4, ?5)",
            params![self.0[0], self.0[1], self.0[2], self.0[3], self.0[4]],
        )?;
        Ok(())
    }

    fn params(&self, time: i64) -> impl rusqlite::Params {
        (self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], time)
    }
}

pub(crate) fn purge(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM login_throttle WHERE window_start <= ?1 AND next_attempt_at <= ?2",
        params![now.saturating_sub(WINDOW), now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    const NOW: i64 = 1_800_000_000;

    async fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).await.unwrap();
        (dir, store)
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn person(index: usize) -> String {
        format!("person{index}@example.test")
    }

    #[tokio::test]
    async fn an_ipv6_allocation_cannot_use_up_the_sign_ups_of_the_instance() {
        let (_dir, store) = store().await;
        let (codes, accounts, neighbour) = store.write(|tx| {
            let (mut codes, mut accounts) = (0, 0);
            for subnet in 0..30 {
                let client = ip(&format!("2001:db8:1:{subnet:x}::1"));
                codes += usize::from(admit_sign_up_code(tx, client, &person(subnet), NOW)?);
                accounts += usize::from(admit_sign_up(tx, client, NOW)?.is_none());
            }
            let neighbour = admit_sign_up_code(tx, ip("2001:db8:2::1"), "neighbour@example.test", NOW)?;
            Ok((codes, accounts, neighbour))
        }).await.unwrap();
        assert_eq!((codes, accounts), (20, 12));
        assert!(neighbour);
    }

    #[tokio::test]
    async fn one_subscriber_is_an_ipv4_address_or_an_ipv6_64() {
        let (_dir, store) = store().await;
        store.write(|tx| {
            for (network, subscriber) in [("2001:db8:1:1::", "2001:db8:1:1:ffff::"), ("203.0.113.8", "203.0.113.8")] {
                for index in 0..5 {
                    assert!(admit_sign_up_code(tx, ip(network), &format!("{network}-{index}@example.test"), NOW)?);
                }
                assert!(!admit_sign_up_code(tx, ip(subscriber), &format!("{network}-last@example.test"), NOW)?);
                for _ in 0..3 {
                    assert_eq!(admit_sign_up(tx, ip(network), NOW)?, None);
                }
                assert_eq!(admit_sign_up(tx, ip(subscriber), NOW)?, Some(DAY));
            }
            assert_eq!(admit_sign_up(tx, ip("203.0.113.9"), NOW)?, None);
            Ok(())
        }).await.unwrap();
    }

    #[tokio::test]
    async fn sign_in_attempts_are_counted_by_network() {
        let (_dir, store) = store().await;
        store.write(|tx| {
            for admit in [admit_address, admit_round_trip, admit_pre_session] {
                for host in 0..30 {
                    assert_eq!(admit(tx, ip(&format!("2001:db8:1:1::{host:x}")), NOW)?, None);
                }
                assert_eq!(admit(tx, ip("2001:db8:1:1:ffff::1"), NOW)?, Some(WINDOW));
                // A provider hands out a /64, a /56 or a /48: none of them can use up the next one.
                let admitted = |customer: u16| {
                    let attempts = (2..200).map(|subnet| {
                        admit(tx, ip(&format!("2001:db8:1:{:x}::1", (customer << 8) | subnet)), NOW)
                    });
                    Ok::<_, crate::error::Error>(attempts.collect::<Result<Vec<_>>>()?.iter().filter(|wait| wait.is_none()).count())
                };
                assert_eq!(admitted(0)?, 90, "a /56 has four times the attempts of a /64");
                for customer in 1..10 {
                    assert_eq!(admitted(customer)?, 120);
                }
                assert_eq!(admitted(10)?, 0, "a /48 has ten times the attempts of a /56");
                assert_eq!(admit(tx, ip("2001:db8:2::1"), NOW)?, None);
                for _ in 0..30 {
                    assert_eq!(admit(tx, ip("203.0.113.8"), NOW)?, None);
                }
                assert_eq!(admit(tx, ip("203.0.113.8"), NOW)?, Some(WINDOW));
                assert_eq!(admit(tx, ip("203.0.113.9"), NOW)?, None);
            }
            Ok(())
        }).await.unwrap();
    }

    #[tokio::test]
    async fn an_address_and_the_instance_have_their_own_limits() {
        let (_dir, store) = store().await;
        let client = |index: usize| ip(&format!("198.51.100.{index}"));
        store.write(move |tx| {
            for minute in 0..5 {
                assert!(admit_sign_up_code(tx, client(minute), "one@example.test", NOW + 60 * minute as i64)?);
            }
            assert!(!admit_sign_up_code(tx, client(5), "one@example.test", NOW + 300)?, "five codes a day");
            for index in 0..95 {
                assert!(admit_sign_up_code(tx, client(100 + index), &person(index), NOW + 300)?);
            }
            assert!(!admit_sign_up_code(tx, client(200), "late@example.test", NOW + 300)?, "a hundred codes an hour");
            Ok(())
        }).await.unwrap();
    }
}
