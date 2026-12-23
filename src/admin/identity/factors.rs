use super::{
    complete_sign_in, normalize_email, password, random_bytes, random_secret, record_failure, repository,
    same_password, secret_digest, Decision, Denied, Digest, Identity, LoginFailures, SessionGrant, MFA,
};
use crate::crypto::{open_with_aad, seal_with_aad, Key, Secret};
use crate::error::{Context, Result};
use crate::http::admin::contract::Confirmation;
use repository::{Account, AccountBy, NewChallenge};
use rusqlite::Transaction;
use totp_rs::{Builder, Secret as TotpSecret};

const ENROLMENT: &str = "enrol_totp";
const ENROLMENT_LIFETIME: i64 = 5 * 60;
const STEP: u64 = 30;
const RECOVERY_CODES: usize = 10;

pub(super) enum Factor {
    Totp(Secret),
    Recovery(Secret),
}

pub(super) enum SecurityAction {
    StartEnrolment,
    Disable,
    Reauthenticate,
    /// Proves the account's credentials before linking an identity provider, without the
    /// reauthentication that sensitive actions need: an account without a second factor may link.
    ConfirmLink,
}

pub(super) enum SecurityUpdate {
    Enrolment(Secret),
    Rotated(SessionGrant),
    Confirmed,
}

impl Identity {
    pub(super) async fn has_pending_mfa(&self, pre: Digest, now: i64) -> Result<bool> {
        self.store.read(move |db| Ok(
            repository::pre_session(db, pre, now)?.is_some()
                && repository::find_challenge(db, MFA, pre, None, now)?.is_some(),
        )).await
    }

    pub(super) async fn second_factor(&self, pre: Digest, factor: Factor, now: i64) -> Result<Decision<SessionGrant>> {
        let key = self.key.clone();
        self.store.write(move |tx| {
            let Some(pre_id) = repository::pre_session(tx, pre, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(challenge) = repository::find_challenge(tx, MFA, pre, None, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(account) = repository::account(tx, AccountBy::Id(challenge.account_id))? else {
                return Ok(Err(Denied::Invalid));
            };
            let failures = failures(&account);
            if let Some(denied) = failures.blocked(tx, now)? {
                return Ok(Err(denied));
            }
            if !accept_factor(tx, &key, &account, factor, now)? {
                return record_failure(tx, &failures, now);
            }
            complete_sign_in(tx, pre_id, &account, now).map(Ok)
        }).await
    }

    pub(super) async fn manage_security(
        &self,
        digest: Digest,
        password: Secret,
        factor: Option<Factor>,
        action: SecurityAction,
        now: i64,
    ) -> Result<Decision<SecurityUpdate>> {
        let stored = self.account(digest, now).await?;
        let Some(stored) = stored else {
            return Ok(Err(Denied::Invalid));
        };
        let failures = failures(&stored);
        if let Some(denied) = self.store.read(move |db| failures.blocked(db, now)).await? {
            return Ok(Err(denied));
        }
        let accepted = password::verify(password, Some(stored.password.clone())).await?;
        let key = self.key.clone();
        self.store.write(move |tx| {
            let Some(current) = repository::active_session(tx, digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            if let Some(denied) = failures.blocked(tx, now)? {
                return Ok(Err(denied));
            }
            let account = &current.account;
            // Only a plain confirmation follows the platform's rule: changing the factors of the
            // account, or its ways to sign in, always takes every factor it has.
            let rule = matches!(action, SecurityAction::Reauthenticate).then_some(current.confirmation);
            if rule.is_none_or(Confirmation::asks_password) && (!accepted || !same_password(account, &stored)) {
                return record_failure(tx, &failures, now);
            }
            let factor_ok = match factor {
                // A code the rule does not ask for is left unused.
                _ if rule.is_some_and(|rule| !rule.asks_code()) => true,
                Some(factor) => accept_factor(tx, &key, account, factor, now)?,
                None => {
                    account.seed.is_none() && matches!(action, SecurityAction::StartEnrolment | SecurityAction::ConfirmLink)
                }
            };
            if !factor_ok {
                return record_failure(tx, &failures, now);
            }
            match action {
                SecurityAction::StartEnrolment => {
                    let seed = TotpSecret::new_stack(*random_bytes::<20>()?);
                    let setup = Secret::new(seed.to_base32());
                    let sealed = seal_with_aad(&key, setup.expose(), &enrolment_context(account.id, digest))?;
                    repository::revoke_pending_enrolment(tx, digest)?;
                    repository::insert_challenge(tx, NewChallenge {
                        account_id: account.id, pre_session_id: None, kind: ENROLMENT, digest,
                        sealed: Some(sealed), now, expires: now + ENROLMENT_LIFETIME,
                    })?;
                    Ok(Ok(SecurityUpdate::Enrolment(setup)))
                }
                SecurityAction::ConfirmLink => {
                    failures.clear(tx)?;
                    Ok(Ok(SecurityUpdate::Confirmed))
                }
                SecurityAction::Disable | SecurityAction::Reauthenticate => {
                    let reauthenticated_at = if matches!(action, SecurityAction::Disable) {
                        repository::replace_totp(tx, account.id, None, None, &[])?;
                        repository::revoke_other_sessions(tx, account.id, Some(current.id), now)?;
                        None
                    } else {
                        Some(now)
                    };
                    failures.clear(tx)?;
                    let grant = SessionGrant::new(current.authenticated_at, now)?;
                    repository::rotate(tx, &current, secret_digest(&grant.token), now, reauthenticated_at)?;
                    Ok(Ok(SecurityUpdate::Rotated(grant)))
                }
            }
        }).await
    }

    pub(super) async fn confirm_totp(
        &self,
        digest: Digest,
        code: Secret,
        now: i64,
    ) -> Result<Decision<(SessionGrant, Vec<Secret>)>> {
        let key = self.key.clone();
        self.store.write(move |tx| {
            let Some(current) = repository::active_session(tx, digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let account_id = current.account.id;
            let failures = failures(&current.account);
            if let Some(denied) = failures.blocked(tx, now)? {
                return Ok(Err(denied));
            }
            let Some(sealed) = repository::find_challenge(tx, ENROLMENT, digest, Some(account_id), now)?
                .and_then(|challenge| challenge.sealed) else {
                return Ok(Err(Denied::Invalid));
            };
            let setup = open_with_aad(&key, &sealed, &enrolment_context(account_id, digest))?;
            let Some(step) = totp_step(&setup, &code, now)? else {
                return record_failure(tx, &failures, now);
            };
            let codes = (0..RECOVERY_CODES).map(|_| random_secret::<16>()).collect::<Result<Vec<_>>>()?;
            let hashes = codes.iter().map(secret_digest).collect::<Vec<_>>();
            let sealed = seal_with_aad(&key, setup.expose(), &factor_context(account_id))?;
            repository::replace_totp(tx, account_id, Some(sealed), Some(step), &hashes)?;
            repository::revoke_other_sessions(tx, account_id, Some(current.id), now)?;
            failures.clear(tx)?;
            let grant = SessionGrant::new(current.authenticated_at, now)?;
            repository::rotate(tx, &current, secret_digest(&grant.token), now, None)?;
            Ok(Ok((grant, codes)))
        }).await
    }
}

fn accept_factor(tx: &Transaction<'_>, key: &Key, account: &Account, factor: Factor, now: i64) -> Result<bool> {
    let Some(seed) = &account.seed else { return Ok(false) };
    match factor {
        Factor::Totp(code) => {
            let secret = open_with_aad(key, seed, &factor_context(account.id))?;
            let step = totp_step(&secret, &code, now)?;
            match step.filter(|step| account.last_totp_step.is_none_or(|last| *step > last)) {
                Some(step) => repository::accept_totp_step(tx, account.id, step),
                None => Ok(false),
            }
        }
        Factor::Recovery(code) => repository::accept_recovery_code(tx, account.id, secret_digest(&code), now),
    }
}

fn totp_step(secret: &Secret, code: &Secret, now: i64) -> Result<Option<i64>> {
    let Ok(now) = u64::try_from(now) else { return Ok(None) };
    let secret = TotpSecret::try_from_base32(secret.expose()).or_code("invalid TOTP key")?;
    let totp = Builder::new().with_secret(secret).with_step_duration(STEP).with_skew(0)
        .build().or_code("invalid TOTP configuration")?;
    let current = now / STEP;
    let mut matched = None;
    // Compute every candidate, and use the newest match so older steps remain
    // unusable even when two codes in the acceptance window happen to collide.
    for step in current.saturating_sub(1)..=current + 1 {
        if totp.check(code.expose(), step * STEP).is_some() {
            matched = i64::try_from(step).ok();
        }
    }
    Ok(matched)
}

fn failures(account: &Account) -> LoginFailures {
    LoginFailures::for_email(&normalize_email(account.email.expose()))
}

fn factor_context(account_id: i64) -> [u8; 12] {
    let mut aad = [0; 12];
    aad[..4].copy_from_slice(b"totp");
    aad[4..].copy_from_slice(&account_id.to_be_bytes());
    aad
}

fn enrolment_context(account_id: i64, digest: Digest) -> [u8; 44] {
    let mut aad = [0; 44];
    aad[..12].copy_from_slice(&factor_context(account_id));
    aad[12..].copy_from_slice(&digest);
    aad
}
