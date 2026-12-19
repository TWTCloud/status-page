use crate::crypto::Secret;
use crate::error::{Error, Result};
use crate::http::admin::credential_digest;
use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac, rand};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zeroize::Zeroizing;

const CODE_FILE: &str = "setup.code";
const LOCK_FILE: &str = ".setup-lock";
const CODE_LIFETIME: i64 = 30 * 60;
const SESSION_LIFETIME: i64 = 60 * 60;
const MAX_ATTEMPTS: u8 = 5;
const ATTEMPT_WINDOW: i64 = 60;
const COOKIE_NAME: &str = "__Host-sp_setup";

/// Insert this only on requests received on the local TLS listener.
#[derive(Clone, Copy)]
pub struct SetupTls;

pub fn setup_origin(headers: &HeaderMap) -> std::result::Result<String, SessionError> {
    let authority = single_header(headers, header::HOST).ok_or(SessionError::Forbidden)?;
    if authority == "127.0.0.1" {
        return Ok("https://127.0.0.1".into());
    }
    let port = authority
        .strip_prefix("127.0.0.1:")
        .and_then(|value| value.parse::<u16>().ok());
    let port = port
        .filter(|port| !matches!(port, 0 | 443))
        .ok_or(SessionError::Forbidden)?;
    if authority != format!("127.0.0.1:{port}") {
        return Err(SessionError::Forbidden);
    }
    Ok(format!("https://{authority}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    Forbidden,
    InvalidCode,
    RateLimited(u64),
    Expired,
    Unavailable,
}

type SessionResult<T> = std::result::Result<T, SessionError>;

#[derive(Clone)]
pub struct SetupSession(Arc<Inner>);

struct Inner {
    _lock: File,
    code_path: PathBuf,
    signing: hmac::Key,
    phase: Mutex<Phase>,
}

enum Phase {
    Code {
        digest: [u8; 32],
        deadline: i64,
        window_end: i64,
        attempts: u8,
    },
    Browser {
        nonce: [u8; 32],
        origin: String,
        deadline: i64,
    },
    Closed,
}

pub struct Browser {
    pub csrf: Secret,
    pub cookie: Option<HeaderValue>,
    pub authorized: bool,
    pub expires_at: i64,
    nonce: [u8; 32],
    origin: String,
}

impl SetupSession {
    pub fn start(data_dir: &Path, now: i64) -> Result<Self> {
        let lock = setup_lock(data_dir)?;
        let code = Zeroizing::new(random::<24>().map_err(|_| Error::Code("cannot generate setup code"))?);
        let code = Secret::new(URL_SAFE_NO_PAD.encode(code.as_slice()));
        let signing_key = Zeroizing::new(random::<32>().map_err(|_| Error::Code("cannot generate setup session key"))?);
        let code_path = data_dir.join(CODE_FILE);
        let mut file =
            tempfile::NamedTempFile::new_in(data_dir).map_err(|_| Error::Code("cannot create setup code"))?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .and_then(|()| writeln!(file, "{}", code.expose()))
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| Error::Code("cannot write setup code"))?;
        file.persist(&code_path)
            .map_err(|_| Error::Code("cannot publish setup code"))?;
        let deadline = now.saturating_add(CODE_LIFETIME);
        let session = Self(Arc::new(Inner {
            _lock: lock,
            code_path,
            signing: hmac::Key::new(hmac::HMAC_SHA256, &*signing_key),
            phase: Mutex::new(Phase::Code {
                digest: credential_digest(code.expose()),
                deadline,
                window_end: now.saturating_add(ATTEMPT_WINDOW),
                attempts: 0,
            }),
        }));
        session.expire_after(CODE_LIFETIME, deadline);
        tracing::info!(
            event = "setup_code",
            code = code.expose(),
            expires_in_seconds = CODE_LIFETIME,
            "First setup code"
        );
        Ok(session)
    }

    /// Fetch or create a pre-setup browser cookie when rendering the first screen.
    pub fn visit(&self, headers: &HeaderMap, origin: &str, now: i64) -> SessionResult<Browser> {
        let candidate = self.read_cookie(headers, origin)?;
        let (nonce, cookie) = if let Some(nonce) = candidate {
            (nonce, None)
        } else {
            let nonce = random::<32>()?;
            (nonce, Some(self.set_cookie(origin, &nonce)))
        };
        self.browser(nonce, origin, now, cookie)
    }

    /// Accept only a same-origin form with the CSRF token for its existing cookie.
    pub fn check_form(&self, headers: &HeaderMap, origin: &str, csrf: &str, now: i64) -> SessionResult<Browser> {
        if single_header(headers, header::ORIGIN) != Some(origin) {
            return Err(SessionError::Forbidden);
        }
        let nonce = self.read_cookie(headers, origin)?.ok_or(SessionError::Forbidden)?;
        let browser = self.browser(nonce, origin, now, None)?;
        if verify_slices_are_equal(browser.csrf.expose().as_bytes(), csrf.as_bytes()).is_err() {
            return Err(SessionError::Forbidden);
        }
        Ok(browser)
    }

    pub fn redeem(&self, browser: &Browser, code: &str, now: i64) -> SessionResult<()> {
        let mut phase = self.phase(now)?;
        let Phase::Code {
            digest,
            window_end,
            attempts,
            ..
        } = &mut *phase
        else {
            return Err(match *phase {
                Phase::Closed => SessionError::Expired,
                _ => SessionError::InvalidCode,
            });
        };
        if *window_end <= now {
            *window_end = now.saturating_add(ATTEMPT_WINDOW);
            *attempts = 0;
        }
        if *attempts >= MAX_ATTEMPTS {
            return Err(SessionError::RateLimited(window_end.saturating_sub(now).unsigned_abs()));
        }
        *attempts += 1;
        if verify_slices_are_equal(digest, &credential_digest(code.trim())).is_err() {
            return Err(SessionError::InvalidCode);
        }
        let deadline = now.saturating_add(SESSION_LIFETIME);
        *phase = Phase::Browser {
            nonce: browser.nonce,
            origin: browser.origin.clone(),
            deadline,
        };
        remove_code(&self.0.code_path);
        self.expire_after(SESSION_LIFETIME, deadline);
        Ok(())
    }

    /// Close the browser grant after the first administrator transaction commits.
    pub fn complete(&self, browser: &Browser, now: i64) -> SessionResult<()> {
        let mut phase = self.phase(now)?;
        match &*phase {
            Phase::Browser { nonce, origin, .. } if nonce == &browser.nonce && origin == &browser.origin => {
                *phase = Phase::Closed;
                remove_code(&self.0.code_path);
                Ok(())
            }
            Phase::Closed => Err(SessionError::Expired),
            _ => Err(SessionError::Forbidden),
        }
    }

    pub fn clear_code(data_dir: &Path) {
        let path = data_dir.join(CODE_FILE);
        if fs::symlink_metadata(&path).is_ok() {
            if let Ok(_lock) = setup_lock(data_dir) {
                remove_code(&path);
            }
        }
    }

    pub fn disable(&self) {
        if let Ok(mut phase) = self.0.phase.lock() {
            *phase = Phase::Closed;
        }
        remove_code(&self.0.code_path);
    }

    pub fn clear_cookie() -> HeaderValue {
        HeaderValue::from_static("__Host-sp_setup=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict")
    }

    fn browser(&self, nonce: [u8; 32], origin: &str, now: i64, cookie: Option<HeaderValue>) -> SessionResult<Browser> {
        let phase = self.phase(now)?;
        let (authorized, expires_at) = match &*phase {
            Phase::Code { deadline, .. } => (false, *deadline),
            Phase::Browser {
                nonce: owner,
                origin: owner_origin,
                deadline,
            } => {
                if owner != &nonce || owner_origin != origin {
                    return Err(SessionError::Forbidden);
                }
                (true, *deadline)
            }
            Phase::Closed => return Err(SessionError::Expired),
        };
        let csrf = Secret::new(URL_SAFE_NO_PAD.encode(self.tag(b"csrf", origin, &nonce).as_ref()));
        Ok(Browser {
            csrf,
            cookie,
            authorized,
            expires_at,
            nonce,
            origin: origin.into(),
        })
    }

    fn tag(&self, purpose: &[u8], origin: &str, nonce: &[u8; 32]) -> hmac::Tag {
        let mut context = hmac::Context::with_key(&self.0.signing);
        context.update(purpose);
        context.update(&[0]);
        context.update(origin.as_bytes());
        context.update(&[0]);
        context.update(nonce);
        context.sign()
    }

    fn set_cookie(&self, origin: &str, nonce: &[u8; 32]) -> HeaderValue {
        let token = URL_SAFE_NO_PAD.encode(nonce);
        let tag = URL_SAFE_NO_PAD.encode(self.tag(b"cookie", origin, nonce).as_ref());
        let age = CODE_LIFETIME + SESSION_LIFETIME;
        let mut header = HeaderValue::from_str(&format!(
            "{COOKIE_NAME}={token}.{tag}; Path=/; Max-Age={age}; Secure; HttpOnly; SameSite=Strict"
        ))
        .expect("fixed cookie parameters and base64url values");
        header.set_sensitive(true);
        header
    }

    fn read_cookie(&self, headers: &HeaderMap, origin: &str) -> SessionResult<Option<[u8; 32]>> {
        let mut token = None;
        for value in headers.get_all(header::COOKIE) {
            let value = value.to_str().map_err(|_| SessionError::Forbidden)?;
            for (name, value) in value.split(';').filter_map(|pair| pair.trim().split_once('=')) {
                if name == COOKIE_NAME && token.replace(value).is_some() {
                    return Err(SessionError::Forbidden);
                }
            }
        }
        Ok(token.and_then(|token| {
            let (nonce, tag) = token.split_once('.')?;
            if nonce.len() != 43 || tag.len() != 43 {
                return None;
            }
            let nonce: [u8; 32] = URL_SAFE_NO_PAD.decode(nonce).ok()?.try_into().ok()?;
            let signature = URL_SAFE_NO_PAD.decode(tag).ok()?;
            verify_slices_are_equal(&signature, self.tag(b"cookie", origin, &nonce).as_ref()).ok()?;
            Some(nonce)
        }))
    }

    fn phase(&self, now: i64) -> SessionResult<std::sync::MutexGuard<'_, Phase>> {
        let mut phase = self.0.phase.lock().map_err(|_| SessionError::Unavailable)?;
        self.0.expire(&mut phase, now);
        Ok(phase)
    }

    fn expire_after(&self, lifetime: i64, deadline: i64) {
        let weak = Arc::downgrade(&self.0);
        let expiry = tokio::time::Instant::now() + Duration::from_secs(lifetime.unsigned_abs());
        tokio::spawn(async move {
            tokio::time::sleep_until(expiry).await;
            if let Some(inner) = weak.upgrade() {
                if let Ok(mut phase) = inner.phase.lock() {
                    inner.expire(&mut phase, deadline);
                }
            }
        });
    }
}

impl Inner {
    fn expire(&self, phase: &mut Phase, now: i64) {
        match phase {
            Phase::Code { deadline, .. } | Phase::Browser { deadline, .. } if *deadline <= now => {
                *phase = Phase::Closed;
                remove_code(&self.code_path);
            }
            _ => {}
        }
    }
}

fn remove_code(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != io::ErrorKind::NotFound {
            tracing::warn!("cannot remove setup code");
        }
    }
}

fn setup_lock(data_dir: &Path) -> Result<File> {
    let file = crate::files::open_private(&data_dir.join(LOCK_FILE), true)?;
    file.try_lock()
        .map_err(|_| Error::Code("another server owns the setup session"))?;
    Ok(file)
}

fn random<const N: usize>() -> SessionResult<[u8; N]> {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).map_err(|_| SessionError::Unavailable)?;
    Ok(bytes)
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://127.0.0.1:8787";
    const NOW: i64 = 10_000;

    fn visit(session: &SetupSession, now: i64) -> (Browser, HeaderMap) {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "127.0.0.1:8787".parse().unwrap());
        headers.insert(header::ORIGIN, ORIGIN.parse().unwrap());
        let browser = session.visit(&headers, ORIGIN, now).unwrap();
        let cookie = browser.cookie.as_ref().unwrap().to_str().unwrap();
        assert!(cookie.contains("Path=/;"));
        assert!(cookie.ends_with("Secure; HttpOnly; SameSite=Strict"));
        headers.insert(header::COOKIE, cookie.split_once(';').unwrap().0.parse().unwrap());
        (browser, headers)
    }

    #[tokio::test]
    async fn binds_one_browser_after_a_valid_code_and_invalidates_on_completion() {
        let directory = tempfile::tempdir().unwrap();
        let session = SetupSession::start(directory.path(), NOW).unwrap();
        let path = directory.path().join(CODE_FILE);
        let code = fs::read_to_string(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let (first, headers) = visit(&session, NOW);
        let (second, other) = visit(&session, NOW);
        let submitted = session.check_form(&headers, ORIGIN, first.csrf.expose(), NOW).unwrap();
        assert!(!submitted.authorized);
        assert_eq!(submitted.expires_at, NOW + CODE_LIFETIME);
        assert_eq!(session.redeem(&submitted, "bad", NOW), Err(SessionError::InvalidCode));
        session.redeem(&submitted, &code, NOW).unwrap();
        assert!(!path.exists());
        assert_eq!(session.redeem(&submitted, &code, NOW), Err(SessionError::InvalidCode));
        assert_eq!(session.redeem(&second, &code, NOW), Err(SessionError::InvalidCode));
        assert_eq!(
            session.check_form(&other, ORIGIN, second.csrf.expose(), NOW).err(),
            Some(SessionError::Forbidden)
        );
        let authorized = session.check_form(&headers, ORIGIN, first.csrf.expose(), NOW).unwrap();
        assert!(authorized.authorized);
        assert_eq!(authorized.expires_at, NOW + SESSION_LIFETIME);
        assert!(session.visit(&headers, ORIGIN, NOW).unwrap().authorized);
        assert_eq!(session.complete(&second, NOW), Err(SessionError::Forbidden));
        session.complete(&authorized, NOW).unwrap();
        assert_eq!(session.visit(&headers, ORIGIN, NOW).err(), Some(SessionError::Expired));
        assert!(SetupSession::clear_cookie().to_str().unwrap().contains("Max-Age=0"));
        SetupSession::clear_code(directory.path());
    }

    #[tokio::test]
    async fn limits_attempts_across_browsers_and_expires_the_code() {
        let directory = tempfile::tempdir().unwrap();
        let session = SetupSession::start(directory.path(), NOW).unwrap();
        let (first, _) = visit(&session, NOW);
        let (second, _) = visit(&session, NOW);
        let path = directory.path().join(CODE_FILE);
        let code = fs::read_to_string(&path).unwrap();
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(session.redeem(&first, "bad", NOW), Err(SessionError::InvalidCode));
        }
        assert_eq!(session.redeem(&second, &code, NOW), Err(SessionError::RateLimited(60)));
        assert_eq!(
            session.redeem(&second, "bad", NOW + ATTEMPT_WINDOW),
            Err(SessionError::InvalidCode)
        );
        assert_eq!(
            session.redeem(&second, &code, NOW + CODE_LIFETIME),
            Err(SessionError::Expired)
        );
        assert!(!path.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn removes_expired_code_without_another_request() {
        let directory = tempfile::tempdir().unwrap();
        let _session = SetupSession::start(directory.path(), NOW).unwrap();
        let path = directory.path().join(CODE_FILE);
        assert!(path.exists());
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(CODE_LIFETIME.unsigned_abs())).await;
        tokio::task::yield_now().await;
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn only_one_server_may_own_the_setup_code() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(CODE_FILE);
        let first = SetupSession::start(directory.path(), NOW).unwrap();
        let code = fs::read_to_string(&path).unwrap();
        assert!(SetupSession::start(directory.path(), NOW).is_err());
        SetupSession::clear_code(directory.path());
        assert_eq!(fs::read_to_string(&path).unwrap(), code);
        drop(first);
        let _next = SetupSession::start(directory.path(), NOW).unwrap();
        assert_ne!(fs::read_to_string(&path).unwrap(), code);
    }

    #[tokio::test]
    async fn requires_one_origin_header_and_the_cookie_bound_csrf_token() {
        let directory = tempfile::tempdir().unwrap();
        let session = SetupSession::start(directory.path(), NOW).unwrap();
        let (browser, mut headers) = visit(&session, NOW);
        assert_eq!(setup_origin(&headers).unwrap(), ORIGIN);
        assert_eq!(
            session.check_form(&headers, ORIGIN, "wrong", NOW).err(),
            Some(SessionError::Forbidden)
        );
        headers.insert(header::ORIGIN, "https://example.com".parse().unwrap());
        assert_eq!(
            session.check_form(&headers, ORIGIN, browser.csrf.expose(), NOW).err(),
            Some(SessionError::Forbidden)
        );
        headers.append(header::ORIGIN, ORIGIN.parse().unwrap());
        assert_eq!(
            session.check_form(&headers, ORIGIN, browser.csrf.expose(), NOW).err(),
            Some(SessionError::Forbidden)
        );
        headers.insert(header::HOST, "example.com".parse().unwrap());
        assert_eq!(setup_origin(&headers), Err(SessionError::Forbidden));
    }
}
