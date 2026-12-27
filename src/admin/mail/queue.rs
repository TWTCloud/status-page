use super::smtp::address;
use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{invalid, Context, Result};
use crate::http::admin::contract::{AccountMail, MailKind, MailQueue};
use crate::http::admin::Locale;
use crate::store::Store;
use rusqlite::{params, OptionalExtension, Transaction};
use std::fmt;
use zeroize::Zeroizing;

const MAX_CODE_BYTES: usize = 256;
const LEASE_SECONDS: i64 = 30;

#[derive(Clone)]
pub struct AccountMailQueue {
    key: Key,
}

impl AccountMailQueue {
    pub fn new(key: Key) -> Self {
        Self { key }
    }
}

impl MailQueue for AccountMailQueue {
    fn enqueue(&self, tx: &Transaction<'_>, mail: AccountMail<'_>) -> Result<i64> {
        if mail.expires_at <= mail.created_at {
            return Err(invalid("mail.expires_at"));
        }
        if address(mail.recipient).is_none() {
            return Err(invalid("mail.recipient"));
        }
        let code = mail.code.expose();
        let valid = if mail.kind == MailKind::CollectorNotice {
            mail.scope.is_none() && mail.account_id.is_some() && code.len() <= 2048
                && !code.contains(|c: char| c.is_control() && c != '\n')
        } else {
            code.len() <= MAX_CODE_BYTES && !code.contains(char::is_control)
        };
        if code.is_empty() || !valid {
            return Err(invalid("mail.code"));
        }

        let context = JobContext {
            org_id: mail.scope.map(|scope| scope.org_id),
            account_id: mail.account_id,
            kind: mail.kind,
            created_at: mail.created_at,
            expires_at: mail.expires_at,
        };
        let content = Zeroizing::new(
            serde_json::to_string(&(mail.recipient.expose(), code, mail.locale))
                .or_code("cannot encode mail payload")?,
        );
        let payload = seal_with_aad(&self.key, &content, context.aad().as_bytes())?;
        let id = tx.query_row(
            "INSERT INTO mail_job (org_id, account_id, kind, payload, created_at, expires_at, next_attempt_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5) RETURNING id",
            params![
                context.org_id,
                context.account_id,
                context.kind.as_str(),
                payload,
                context.created_at,
                context.expires_at,
            ],
            |row| row.get(0),
        )?;
        Ok(id)
    }
}

struct JobContext {
    org_id: Option<i64>,
    account_id: Option<i64>,
    kind: MailKind,
    created_at: i64,
    expires_at: i64,
}

impl JobContext {
    fn aad(&self) -> String {
        let Self {
            org_id,
            account_id,
            kind,
            created_at,
            expires_at,
        } = self;
        format!(
            "account-mail:v1:{org_id:?}:{account_id:?}:{}:{created_at}:{expires_at}",
            kind.as_str()
        )
    }
}

pub(super) struct ClaimedJob {
    id: i64,
    context: JobContext,
    pub(super) attempts: u32,
    payload: Vec<u8>,
}

impl fmt::Debug for ClaimedJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimedJob")
            .field("kind", &self.context.kind)
            .field("attempts", &self.attempts)
            .finish_non_exhaustive()
    }
}

impl ClaimedJob {
    pub(super) fn expires_at(&self) -> i64 {
        self.context.expires_at
    }

    pub(super) fn kind(&self) -> MailKind {
        self.context.kind
    }

    pub(super) fn platform_invitation(&self) -> bool {
        self.context.kind == MailKind::Invitation && self.context.org_id.is_none()
    }

    /// A verification without an account proves the address of a sign-up.
    pub(super) fn sign_up(&self) -> bool {
        self.context.kind == MailKind::VerifyEmail && self.context.account_id.is_none()
    }

    pub(super) fn open(&self, key: &Key) -> Result<(Secret, Secret, Locale)> {
        let json = open_with_aad(key, &self.payload, self.context.aad().as_bytes())?;
        serde_json::from_str(json.expose()).or_code("invalid mail payload")
    }
}

pub(super) async fn claim(store: &Store, now: i64, delivery_enabled: bool) -> Result<Option<ClaimedJob>> {
    store
        .write(move |tx| {
            tx.execute(
                "UPDATE mail_job SET status = 'expired', payload = NULL, lease_until = NULL, completed_at = ?1
                 WHERE status IN ('queued', 'sending') AND expires_at <= ?1",
                [now],
            )?;
            if !delivery_enabled {
                return Ok(None);
            }
            tx.execute(
                "UPDATE mail_job SET status = 'failed', payload = NULL, lease_until = NULL, completed_at = ?1
                 WHERE kind = 'collector_notice' AND status IN ('queued', 'sending') AND NOT EXISTS (
                     SELECT 1 FROM account a WHERE a.id = mail_job.account_id AND a.disabled_at IS NULL
                       AND a.platform_admin = 1 AND a.email_verified_at IS NOT NULL
                 )",
                [now],
            )?;
            let job = tx
                .query_row(
                    "UPDATE mail_job SET status = 'sending', lease_until = ?2, attempts = attempts + 1
                     WHERE id = (
                         SELECT id FROM mail_job WHERE next_attempt_at <= ?1 AND expires_at > ?1
                         AND (status = 'queued' OR (status = 'sending' AND coalesce(lease_until, next_attempt_at) <= ?1))
                         AND NOT EXISTS (
                             SELECT 1 FROM organization o WHERE o.id = mail_job.org_id AND o.suspended_at IS NOT NULL
                         )
                         ORDER BY next_attempt_at, id LIMIT 1
                     ) RETURNING id, org_id, account_id, kind, created_at, expires_at, attempts, payload",
                    params![now, now.saturating_add(LEASE_SECONDS)],
                    |row| {
                        let kind = match row.get::<_, String>(3)?.as_str() {
                            "verify_email" => MailKind::VerifyEmail,
                            "reset_password" => MailKind::ResetPassword,
                            "email_sign_in" => MailKind::EmailSignIn,
                            "invitation" => MailKind::Invitation,
                            "collector_notice" => MailKind::CollectorNotice,
                            _ => return Err(rusqlite::Error::InvalidQuery),
                        };
                        Ok(ClaimedJob {
                            id: row.get(0)?,
                            context: JobContext {
                                org_id: row.get(1)?,
                                account_id: row.get(2)?,
                                kind,
                                created_at: row.get(4)?,
                                expires_at: row.get(5)?,
                            },
                            attempts: row.get(6)?,
                            payload: row.get(7)?,
                        })
                    },
                )
                .optional()?;
            Ok(job)
        })
        .await
}

pub(super) enum Completion {
    Sent,
    Failed,
    Expired,
    RetryAt(i64),
}

impl Completion {
    pub(super) const fn status(&self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::RetryAt(_) => "queued",
        }
    }
}

pub(super) async fn finish(store: &Store, job: ClaimedJob, now: i64, completion: &Completion) -> Result<bool> {
    let status = completion.status();
    let next = match completion {
        Completion::RetryAt(at) => Some(*at),
        _ => None,
    };
    let id = job.id;
    let attempt = job.attempts;
    store
        .write(move |tx| {
            // A worker whose lease was replaced must leave the new attempt intact.
            let changed = tx.execute(
                "UPDATE mail_job SET status = ?3, lease_until = NULL,
                    payload = CASE WHEN ?4 IS NULL THEN NULL ELSE payload END,
                    next_attempt_at = coalesce(?4, next_attempt_at),
                    completed_at = CASE WHEN ?4 IS NULL THEN ?5 ELSE NULL END
                 WHERE id = ?1 AND attempts = ?2 AND status = 'sending'",
                params![id, attempt, status, next, now],
            )?;
            Ok(changed != 0)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claimed_job_debug_omits_contents() {
        let marker = "fixture-recipient@example.com";
        let job = ClaimedJob {
            id: 1,
            context: JobContext {
                org_id: Some(1),
                account_id: None,
                kind: MailKind::Invitation,
                created_at: 1,
                expires_at: 2,
            },
            attempts: 1,
            payload: marker.as_bytes().to_vec(),
        };
        let printed = format!("{job:?}");
        assert!(printed.contains("Invitation"));
        assert!(!printed.contains(marker) && !printed.contains("payload"));
    }
}
