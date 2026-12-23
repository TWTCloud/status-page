use super::{Digest, ABSOLUTE_LIFETIME, IDLE_LIFETIME};
use crate::crypto::Secret;
use crate::error::{Error, Result};
use crate::http::admin::contract::{Confirmation, SessionIdentity};
use crate::http::admin::{Locale, Zone};
use crate::store::OrgScope;
use aws_lc_rs::constant_time::verify_slices_are_equal;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

pub(super) struct Account {
    pub id: i64,
    pub email: Secret,
    pub verified: bool,
    pub password: Secret,
    pub platform_admin: bool,
    pub locale: Locale,
    pub time_zone: String,
    pub seed: Option<Vec<u8>>,
    pub last_totp_step: Option<i64>,
}

impl Account {
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            email: Secret::new(row.get::<_, String>(1)?),
            verified: row.get(2)?,
            password: Secret::new(row.get::<_, String>(3)?),
            platform_admin: row.get(4)?,
            locale: Locale::from_language_tag(&row.get::<_, String>(5)?),
            time_zone: row.get(6)?,
            seed: row.get(7)?,
            last_totp_step: row.get(8)?,
        })
    }
}

pub(super) enum AccountBy<'a> {
    Email(&'a str),
    Id(i64),
}

pub(super) fn account(db: &Connection, by: AccountBy<'_>) -> Result<Option<Account>> {
    let (email, id) = match by {
        AccountBy::Email(email) => (Some(email), None),
        AccountBy::Id(id) => (None, Some(id)),
    };
    Ok(db.query_row(
        "SELECT id, email, email_verified_at IS NOT NULL, password_hash, platform_admin,
                locale, time_zone, totp_seed, last_totp_step
         FROM account WHERE disabled_at IS NULL AND (email = ?1 OR id = ?2)",
        params![email, id],
        Account::from_row,
    ).optional()?)
}

pub(super) fn create_account(
    tx: &Transaction<'_>,
    email: &str,
    password: &Secret,
    locale: Locale,
    now: i64,
    bootstrap: bool,
) -> Result<Option<i64>> {
    let written = tx.execute(
        "INSERT INTO account (email, password_hash, created_at, email_verified_at, platform_admin, locale)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(email) DO NOTHING",
        params![email, password.expose(), now, (!bootstrap).then_some(now), bootstrap, locale.code()],
    )?;
    Ok((written == 1).then(|| tx.last_insert_rowid()))
}

pub(super) fn bootstrap_in(
    tx: &Transaction<'_>,
    email: &str,
    hash: &Secret,
    locale: Locale,
    zone: Zone,
    now: i64,
) -> Result<(i64, OrgScope)> {
    let has_accounts = tx.query_row("SELECT EXISTS (SELECT 1 FROM account)", [], |row| row.get::<_, bool>(0))?;
    if has_accounts {
        return Err(Error::Code("first administrator already exists"));
    }
    let scope = OrgScope {
        org_id: tx.query_row("SELECT id FROM organization WHERE slug = 'default'", [], |row| row.get(0))
            .optional()?.ok_or(Error::Code("default organisation is missing"))?,
    };
    let id = create_account(tx, email, hash, locale, now, true)?
        .ok_or(Error::Code("cannot create first administrator"))?;
    tx.execute("UPDATE account SET time_zone = ?2 WHERE id = ?1", params![id, zone.name()])?;
    tx.execute(
        "INSERT INTO membership (org_id, account_id, role, created_at) VALUES (?1, ?2, 'owner', ?3)",
        params![scope.org_id, id, now],
    )?;
    Ok((id, scope))
}

pub(super) struct ActiveSession {
    pub id: i64,
    digest: Digest,
    pub account: Account,
    pub authenticated_at: i64,
    pub preferred_org_id: Option<i64>,
    pub confirmation: Confirmation,
    pub reauthenticated_at: Option<i64>,
}

impl ActiveSession {
    pub fn identity(self) -> SessionIdentity {
        SessionIdentity {
            account_id: self.account.id,
            locale: self.account.locale,
            time_zone: self.account.time_zone,
            platform_admin: self.account.platform_admin,
            verified_email: self.account.verified.then_some(self.account.email),
            confirmation: self.confirmation,
            reauthenticated_at: self.reauthenticated_at,
        }
    }
}

pub(super) fn active_session(db: &Connection, digest: Digest, now: i64) -> Result<Option<ActiveSession>> {
    let found = db.query_row(
        "SELECT id, account_id, authenticated_at, preferred_org_id, reauthenticated_at, token_hash
         FROM account_session
         WHERE token_hash = ?1 AND revoked_at IS NULL AND authenticated_at > ?2 AND last_seen_at > ?3",
        params![digest, now.saturating_sub(ABSOLUTE_LIFETIME), now.saturating_sub(IDLE_LIFETIME)],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Vec<u8>>(5)?,
            ))
        },
    ).optional()?;
    let Some((id, account_id, authenticated_at, preferred_org_id, reauthenticated_at, _)) = found
        .filter(|row| verify_slices_are_equal(&row.5, &digest).is_ok())
    else { return Ok(None) };
    let confirmation = Confirmation::load(db)?;
    Ok(account(db, AccountBy::Id(account_id))?.map(|account| ActiveSession {
        id,
        digest,
        account,
        authenticated_at,
        preferred_org_id,
        confirmation,
        reauthenticated_at,
    }))
}

pub(super) fn new_session(tx: &Transaction<'_>, account_id: i64, digest: Digest, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO account_session (account_id, token_hash, authenticated_at, created_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?3, ?3)",
        params![account_id, digest, now],
    )?;
    Ok(())
}

pub(super) fn rotate(
    tx: &Transaction<'_>,
    current: &ActiveSession,
    new: Digest,
    now: i64,
    reauthenticated_at: Option<i64>,
) -> Result<()> {
    revoke_session(tx, current.digest, now)?;
    tx.execute(
        "INSERT INTO account_session (
            account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at, preferred_org_id
         ) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)",
        params![current.account.id, new, current.authenticated_at, now, reauthenticated_at, current.preferred_org_id],
    )?;
    Ok(())
}

pub(super) fn touch(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE account_session SET last_seen_at = ?2 WHERE id = ?1 AND last_seen_at < ?2",
        params![id, now],
    )?;
    Ok(())
}

pub(super) fn revoke_session(tx: &Transaction<'_>, digest: Digest, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE account_session SET revoked_at = ?2 WHERE token_hash = ?1 AND revoked_at IS NULL",
        params![digest, now],
    )?;
    revoke_pending_enrolment(tx, digest)
}

pub(super) fn revoke_pending_enrolment(tx: &Transaction<'_>, digest: Digest) -> Result<()> {
    tx.execute(
        "DELETE FROM account_challenge WHERE kind = 'enrol_totp' AND token_hash = ?1",
        [digest],
    )?;
    Ok(())
}

pub(super) fn revoke_other_sessions(
    tx: &Transaction<'_>,
    account_id: i64,
    except: Option<i64>,
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE account_session SET revoked_at = ?3
         WHERE account_id = ?1 AND (?2 IS NULL OR id <> ?2) AND revoked_at IS NULL",
        params![account_id, except, now],
    )?;
    Ok(())
}

pub(super) fn pre_session(db: &Connection, digest: Digest, now: i64) -> Result<Option<i64>> {
    let found = db.query_row(
        "SELECT id, token_hash FROM pre_session WHERE token_hash = ?1 AND expires_at > ?2",
        params![digest, now],
        |row| Ok((row.get(0)?, row.get::<_, Vec<u8>>(1)?)),
    ).optional()?;
    Ok(found
        .filter(|(_, stored)| verify_slices_are_equal(stored, &digest).is_ok())
        .map(|(id, _)| id))
}

pub(super) fn create_pre_session(tx: &Transaction<'_>, digest: Digest, now: i64, expires: i64) -> Result<i64> {
    tx.execute("DELETE FROM pre_session WHERE expires_at <= ?1", [now])?;
    tx.execute("DELETE FROM account_session WHERE last_seen_at <= ?1", [now.saturating_sub(IDLE_LIFETIME)])?;
    tx.execute("DELETE FROM account_challenge WHERE expires_at <= ?1", [now])?;
    tx.execute(
        "INSERT INTO pre_session (token_hash, created_at, expires_at) VALUES (?1, ?2, ?3)",
        params![digest, now, expires],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(super) fn delete_pre_session(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute("DELETE FROM pre_session WHERE id = ?1", [id])?;
    Ok(())
}

pub(super) struct Challenge {
    pub id: i64,
    pub account_id: i64,
    pub sealed: Option<Vec<u8>>,
}

pub(super) fn find_challenge(
    db: &Connection,
    kind: &'static str,
    digest: Digest,
    account_id: Option<i64>,
    now: i64,
) -> Result<Option<Challenge>> {
    let found = db.query_row(
        "SELECT id, account_id, sealed_payload, token_hash FROM account_challenge
         WHERE kind = ?1 AND token_hash = ?2 AND consumed_at IS NULL AND expires_at > ?3
           AND (?4 IS NULL OR account_id = ?4)",
        params![kind, digest, now, account_id],
        |row| {
            Ok((
                Challenge { id: row.get(0)?, account_id: row.get(1)?, sealed: row.get(2)? },
                row.get::<_, Vec<u8>>(3)?,
            ))
        },
    ).optional()?;
    Ok(found
        .filter(|(_, stored)| verify_slices_are_equal(stored, &digest).is_ok())
        .map(|(challenge, _)| challenge))
}

pub(super) struct NewChallenge {
    pub account_id: i64,
    pub pre_session_id: Option<i64>,
    pub kind: &'static str,
    pub digest: Digest,
    pub sealed: Option<Vec<u8>>,
    pub now: i64,
    pub expires: i64,
}

pub(super) fn insert_challenge(tx: &Transaction<'_>, challenge: NewChallenge) -> Result<()> {
    tx.execute(
        "INSERT INTO account_challenge (account_id, pre_session_id, kind, token_hash, sealed_payload, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            challenge.account_id, challenge.pre_session_id, challenge.kind, challenge.digest,
            challenge.sealed, challenge.now, challenge.expires
        ],
    )?;
    Ok(())
}

pub(super) fn consume_challenge(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE account_challenge SET consumed_at = ?2, sealed_payload = NULL WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

pub(super) fn clear_challenges(tx: &Transaction<'_>, account_id: i64, kinds: &[&str]) -> Result<()> {
    let mut delete = tx.prepare("DELETE FROM account_challenge WHERE account_id = ?1 AND kind = ?2")?;
    for kind in kinds {
        delete.execute(params![account_id, kind])?;
    }
    Ok(())
}

pub(super) fn update_password(tx: &Transaction<'_>, account_id: i64, hash: &Secret, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE account SET password_hash = ?2 WHERE id = ?1",
        params![account_id, hash.expose()],
    )?;
    clear_challenges(tx, account_id, &["reset_password", "email_sign_in", "mfa", "enrol_totp"])?;
    revoke_other_sessions(tx, account_id, None, now)
}

pub(super) fn mark_verified(tx: &Transaction<'_>, account_id: i64, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE account SET email_verified_at = ?2 WHERE id = ?1 AND email_verified_at IS NULL",
        params![account_id, now],
    )?;
    clear_challenges(tx, account_id, &["verify_email"])
}

pub(super) fn set_preferences(
    tx: &Transaction<'_>,
    account_id: i64,
    locale: Locale,
    time_zone: &str,
) -> Result<()> {
    tx.execute(
        "UPDATE account SET locale = ?2, time_zone = ?3 WHERE id = ?1",
        params![account_id, locale.code(), time_zone],
    )?;
    Ok(())
}

pub(super) fn replace_totp(
    tx: &Transaction<'_>,
    account_id: i64,
    sealed: Option<Vec<u8>>,
    accepted_step: Option<i64>,
    recovery: &[Digest],
) -> Result<()> {
    tx.execute(
        "UPDATE account SET totp_seed = ?2, last_totp_step = ?3 WHERE id = ?1",
        params![account_id, sealed, accepted_step],
    )?;
    clear_challenges(tx, account_id, &["mfa", "enrol_totp"])?;
    tx.execute("DELETE FROM recovery_code WHERE account_id = ?1", [account_id])?;
    let mut insert = tx.prepare("INSERT INTO recovery_code (account_id, hash) VALUES (?1, ?2)")?;
    for hash in recovery {
        insert.execute(params![account_id, hash])?;
    }
    Ok(())
}

pub(super) fn accept_totp_step(tx: &Transaction<'_>, account_id: i64, step: i64) -> Result<bool> {
    Ok(tx.execute(
        "UPDATE account SET last_totp_step = ?2 WHERE id = ?1 AND (last_totp_step IS NULL OR last_totp_step < ?2)",
        params![account_id, step],
    )? == 1)
}

pub(super) fn accept_recovery_code(tx: &Transaction<'_>, account_id: i64, digest: Digest, now: i64) -> Result<bool> {
    let mut select = tx.prepare("SELECT hash FROM recovery_code WHERE account_id = ?1 AND used_at IS NULL")?;
    let hashes = select.query_map([account_id], |row| row.get::<_, Vec<u8>>(0))?;
    let mut found = false;
    for hash in hashes {
        found |= verify_slices_are_equal(&hash?, &digest).is_ok();
    }
    Ok(found && tx.execute(
        "UPDATE recovery_code SET used_at = ?3 WHERE account_id = ?1 AND hash = ?2 AND used_at IS NULL",
        params![account_id, digest, now],
    )? == 1)
}

/// A link to an active account.
pub(super) struct LinkedAccount {
    pub id: i64,
    pub account_id: i64,
}

/// The active account linked to (`issuer`, `subject`).
pub(super) fn identity_account(db: &Connection, issuer: &str, subject: &str) -> Result<Option<LinkedAccount>> {
    Ok(db.query_row(
        "SELECT i.id, i.account_id FROM account_identity i JOIN account a ON a.id = i.account_id
         WHERE i.issuer = ?1 AND i.subject = ?2 AND a.disabled_at IS NULL",
        params![issuer, subject],
        |row| Ok(LinkedAccount { id: row.get(0)?, account_id: row.get(1)? }),
    ).optional()?)
}

pub(super) struct LinkedIdentity {
    pub id: i64,
    pub provider: String,
}

pub(super) fn identities(db: &Connection, account_id: i64) -> Result<Vec<LinkedIdentity>> {
    let mut query = db.prepare(
        "SELECT id, provider FROM account_identity WHERE account_id = ?1 ORDER BY provider, id",
    )?;
    let rows = query.query_map([account_id], |row| Ok(LinkedIdentity { id: row.get(0)?, provider: row.get(1)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The subject the account is known by at `provider`.
pub(super) fn identity_subject(db: &Connection, account_id: i64, provider: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT subject FROM account_identity WHERE account_id = ?1 AND provider = ?2 ORDER BY id LIMIT 1",
        params![account_id, provider],
        |row| row.get(0),
    ).optional()?)
}

pub(super) enum Linking {
    Linked(i64),
    Already,
    /// The identity belongs to another account, or this account has one at the same issuer.
    Taken,
}

pub(super) fn link_identity(
    tx: &Transaction<'_>,
    account_id: i64,
    provider: &str,
    identity: &one_auth::Identity,
    now: i64,
) -> Result<Linking> {
    let written = tx.execute(
        "INSERT INTO account_identity (account_id, provider, issuer, subject, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
        params![account_id, provider, identity.issuer, identity.subject, now],
    )?;
    if written == 1 {
        return Ok(Linking::Linked(tx.last_insert_rowid()));
    }
    let owner = tx.query_row(
        "SELECT account_id FROM account_identity WHERE issuer = ?1 AND subject = ?2",
        params![identity.issuer, identity.subject],
        |row| row.get::<_, i64>(0),
    ).optional()?;
    Ok(if owner == Some(account_id) { Linking::Already } else { Linking::Taken })
}

/// Removes a link of the account, and gives the provider it was linked through.
pub(super) fn unlink_identity(tx: &Transaction<'_>, account_id: i64, identity_id: i64) -> Result<Option<String>> {
    Ok(tx.query_row(
        "DELETE FROM account_identity WHERE id = ?1 AND account_id = ?2 RETURNING provider",
        params![identity_id, account_id],
        |row| row.get(0),
    ).optional()?)
}
