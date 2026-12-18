use super::{
    complete_primary, local_allowed, normalize_email, password, random_secret, rate, repository, secret_digest, valid_email,
    Decision, Denied, Digest, Identity, InvitationClaim, LoginFailures, PreAuthentication, SessionGrant, SignIn,
    CODE_LIFETIME,
};
use crate::crypto::Secret;
use crate::error::{invalid, Error, Result};
use crate::http::admin::contract::{AccountMail, MailKind, MailQueue};
use crate::http::admin::Locale;
use repository::{Account, AccountBy, NewChallenge};
use rusqlite::Transaction;
use std::sync::Arc;

pub(super) enum EmailSubject {
    Browser { pre: Digest, email: String },
    Session(Digest),
}

impl Identity {
    pub(super) async fn request_code(
        &self,
        queue: Arc<dyn MailQueue>,
        subject: EmailSubject,
        kind: MailKind,
        now: i64,
    ) -> Result<()> {
        let local = self.providers.local_enabled();
        let result = self.store.write(move |tx| {
            let account = match subject {
                EmailSubject::Browser { pre, email } => {
                    let email = normalize_email(&email);
                    if repository::pre_session(tx, pre, now)?.is_none()
                        || !rate::admit_mail(tx, kind.as_str(), &email, now)?
                    {
                        return Ok(());
                    }
                    repository::account(tx, AccountBy::Email(&email))?.filter(|account| local_allowed(local, account))
                }
                EmailSubject::Session(session) => repository::active_session(tx, session, now)?
                    .map(|session| session.account)
                    .filter(|account| !account.verified),
            };
            if let Some(account) = account.filter(|a| kind != MailKind::EmailSignIn || a.verified) {
                if kind != MailKind::VerifyEmail || rate::admit_mail(tx, kind.as_str(), account.email.expose(), now)? {
                    queue_code(tx, queue.as_ref(), account, kind, now)?;
                }
            }
            Ok(())
        }).await;
        // An unavailable mailer must not reveal that the address belongs to an account.
        if result.is_err() {
            tracing::warn!(event = "account_mail", outcome = "enqueue_failed");
        }
        Ok(())
    }

    pub(super) async fn verify_email(&self, digest: Digest, code: Secret, now: i64) -> Result<Decision<SessionGrant>> {
        self.store.write(move |tx| {
            let Some(session) = repository::active_session(tx, digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            if session.account.verified
                || repository::find_challenge(
                    tx, MailKind::VerifyEmail.as_str(), secret_digest(&code), Some(session.account.id), now,
                )?.is_none()
            {
                return Ok(Err(Denied::Invalid));
            }
            repository::mark_verified(tx, session.account.id, now)?;
            let grant = SessionGrant::new(session.authenticated_at, now)?;
            repository::revoke_other_sessions(tx, session.account.id, Some(session.id), now)?;
            repository::rotate(tx, &session, secret_digest(&grant.token), now, None)?;
            Ok(Ok(grant))
        }).await
    }

    pub(super) async fn reset_password(
        &self,
        pre: Digest,
        code: Secret,
        password: Secret,
        now: i64,
    ) -> Result<Decision<()>> {
        let kind = MailKind::ResetPassword.as_str();
        let digest = secret_digest(&code);
        let exists = self.store.read(move |db| Ok(repository::find_challenge(db, kind, digest, None, now)?.is_some())).await?;
        if !exists {
            return Ok(Err(Denied::Invalid));
        }
        let hash = password::hash(password).await?;
        let local = self.providers.local_enabled();
        self.store.write(move |tx| {
            let Some(pre_id) = repository::pre_session(tx, pre, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(challenge) = repository::find_challenge(tx, kind, digest, None, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(account) = repository::account(tx, AccountBy::Id(challenge.account_id))?
                .filter(|account| local_allowed(local, account))
            else {
                return Ok(Err(Denied::Invalid));
            };
            repository::update_password(tx, account.id, &hash, now)?;
            repository::delete_pre_session(tx, pre_id)?;
            LoginFailures::for_email(&normalize_email(account.email.expose())).clear(tx)?;
            Ok(Ok(()))
        }).await
    }

    pub(super) async fn email_sign_in(
        &self, browser: PreAuthentication, code: Secret, now: i64,
    ) -> Result<Decision<SignIn>> {
        let local = self.providers.local_enabled();
        self.store.write(move |tx| {
            let Some(pre_id) = repository::pre_session(tx, browser.digest, now)? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(challenge) = repository::find_challenge(
                tx, MailKind::EmailSignIn.as_str(), secret_digest(&code), None, now,
            )? else {
                return Ok(Err(Denied::Invalid));
            };
            let Some(account) = repository::account(tx, AccountBy::Id(challenge.account_id))?
                .filter(|a| a.verified && local_allowed(local, a))
            else {
                return Ok(Err(Denied::Invalid));
            };
            let failures = LoginFailures::for_email(&normalize_email(account.email.expose()));
            if let Some(denied) = failures.blocked(tx, now)? {
                return Ok(Err(denied));
            }
            repository::consume_challenge(tx, challenge.id, now)?;
            complete_primary(tx, browser, pre_id, account, now).map(Ok)
        }).await
    }

    pub(super) async fn accept_invitation(
        &self,
        input: InvitationInput,
        now: i64,
    ) -> Result<Decision<Option<SessionGrant>>> {
        let adapter = self.invitations.clone().ok_or(Error::Code("invitation adapter unavailable"))?;
        let email = Secret::new(valid_email(&input.email).ok_or_else(|| invalid("email"))?);
        let code_digest = secret_digest(&input.code);
        let target = match input.account {
            // A new account with a password could not sign in: it must use a provider.
            InvitationAccount::New { .. } if !self.providers.local_enabled() => return Ok(Err(Denied::Invalid)),
            InvitationAccount::New { password, pre, locale } => {
                let hash = password::hash(password).await?;
                InvitationTarget::New { hash, pre, locale }
            }
            InvitationAccount::Existing(session) => InvitationTarget::Existing(session),
        };
        match self.store.write(move |tx| {
            let (id, pre_id, current) = match target {
                InvitationTarget::New { hash, pre, locale } => {
                    let pre_id = repository::pre_session(tx, pre, now)?.ok_or(Error::NotFound)?;
                    let account_id = repository::create_account(tx, email.expose(), &hash, locale, now, false)?
                        .ok_or(Error::NotFound)?;
                    (account_id, Some(pre_id), None)
                }
                InvitationTarget::Existing(digest) => {
                    let current = repository::active_session(tx, digest, now)?
                        .filter(|s| s.account.verified && normalize_email(s.account.email.expose()) == email.expose())
                        .ok_or(Error::NotFound)?;
                    (current.account.id, None, Some(current))
                }
            };
            if !adapter.accept(tx, InvitationClaim { account_id: id, verified_email: &email, code_digest, now })? {
                return Err(Error::NotFound);
            }
            if let Some(id) = pre_id {
                repository::delete_pre_session(tx, id)?;
            }
            let grant = if let Some(current) = current {
                let grant = SessionGrant::new(current.authenticated_at, now)?;
                repository::revoke_other_sessions(tx, id, Some(current.id), now)?;
                repository::rotate(tx, &current, secret_digest(&grant.token), now, None)?;
                Some(grant)
            } else {
                None
            };
            Ok(grant)
        }).await {
            Err(Error::NotFound) => Ok(Err(Denied::Invalid)),
            other => other.map(Ok),
        }
    }
}

pub(super) struct InvitationInput {
    pub email: String,
    pub code: Secret,
    pub account: InvitationAccount,
}

pub(super) enum InvitationAccount {
    New { password: Secret, pre: Digest, locale: Locale },
    Existing(Digest),
}

enum InvitationTarget {
    New { hash: Secret, pre: Digest, locale: Locale },
    Existing(Digest),
}

fn queue_code(tx: &Transaction<'_>, queue: &dyn MailQueue, account: Account, kind: MailKind, now: i64) -> Result<()> {
    let expires = now + CODE_LIFETIME;
    let code = random_secret::<16>()?;
    repository::insert_challenge(tx, NewChallenge {
        account_id: account.id,
        pre_session_id: None,
        kind: kind.as_str(),
        digest: secret_digest(&code),
        sealed: None,
        now,
        expires,
    })?;
    queue.enqueue(tx, AccountMail {
        scope: None,
        account_id: Some(account.id),
        kind,
        recipient: &account.email,
        code: &code,
        locale: account.locale,
        created_at: now,
        expires_at: expires,
    })?;
    Ok(())
}
