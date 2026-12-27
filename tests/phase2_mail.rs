use axum::body::{to_bytes, Body};
use axum::extract::ConnectInfo;
use axum::http::{header, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Transaction};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Notify};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use twt_status::crypto::{Key, Secret};
use twt_status::error::{Error, Result};
use twt_status::http::admin::contract::{AccountMail, MailKind, MailQueue};
use twt_status::http::admin::mail::{AccountMailQueue, MailWorker, SmtpError, SmtpSettings, SmtpTls, SmtpTransport};
use twt_status::http::admin::runtime::Runtime;
use twt_status::http::admin::{credential_digest, csrf_token, Locale, PRE_SESSION_COOKIE, SESSION_COOKIE};
use twt_status::settings::Settings;
use twt_status::store::{OrgScope, Store};
use url::Url;

const NOW: i64 = 1_800_000_000;
const EXPIRY: i64 = NOW + 900;
const RECIPIENT: &str = "fixture-recipient@example.test";
const SENDER: &str = "fixture-sender@example.com";
const USERNAME: &str = "fixture-smtp-user";
const PASSWORD: &str = "fixture-smtp-password";
const CODE: &str = "fixture-one-time-code";
const INVITATION_LINK: &str = "https://example.org/app/invitations/accept";

#[tokio::test]
async fn mail_queue_is_atomic_with_challenge() {
    let fixture = Fixture::open().await;
    let queue = fixture.queue.clone();
    let account = fixture.account;
    let error = fixture
        .store
        .write(move |tx| {
            insert_challenge(tx, account, MailKind::ResetPassword)?;
            enqueue(&queue, tx, account, MailKind::ResetPassword, Locale::En)?;
            Err::<(), _>(Error::Code("fixture rollback"))
        })
        .await
        .unwrap_err();
    assert_eq!(error, Error::Code("fixture rollback"));
    assert_eq!(counts(&fixture.store).await, (0, 0));

    let id = fixture.enqueue(MailKind::ResetPassword, Locale::En).await;
    assert_eq!(counts(&fixture.store).await, (1, 1));
    let row = job(&fixture.store, id).await;
    assert_eq!(row.status, "queued");
    assert_eq!(row.next_attempt_at, NOW);
    assert_eq!(row.attempts, 0);
    let payload = row.payload.unwrap();
    for private in [RECIPIENT, CODE] {
        assert!(!payload.windows(private.len()).any(|bytes| bytes == private.as_bytes()));
    }
}

#[tokio::test]
async fn smtp_worker_resumes_after_restart() {
    let fixture = Fixture::open().await;
    let id = fixture.enqueue(MailKind::EmailSignIn, Locale::En).await;
    let relay = Relay::start(Mode::StartTls, ["", "250 accepted"]).await;
    let smtp = relay.settings().validate().unwrap();
    let (stop, requested) = watch::channel(false);
    let task = tokio::spawn(fixture.worker(smtp.clone()).run(requested));
    tokio::time::timeout(Duration::from_secs(3), relay.capture.received.notified())
        .await
        .unwrap();
    let claimed = job(&fixture.store, id).await;
    assert_eq!(claimed.status, "sending");
    assert_eq!(claimed.attempts, 1);
    assert!(claimed.payload.is_some());
    let lease = claimed.lease_until.unwrap();
    // The relay received the first copy, but its final reply never reached the worker.
    stop.send_replace(true);
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();

    let restarted = Store::open(&fixture.data.path().join("db")).await.unwrap();
    let second = fixture.worker_for(restarted, smtp);
    fixture.set_time(lease - 1);
    assert!(!second.run_once().await.unwrap());
    assert_eq!(relay.attempts(), 1);

    fixture.set_time(lease);
    let (a, b) = tokio::join!(second.run_once(), second.run_once());
    assert_ne!(a.unwrap(), b.unwrap());
    assert_eq!(relay.attempts(), 2);
    let row = job(&fixture.store, id).await;
    assert_eq!(row.status, "sent");
    assert_eq!(row.attempts, 2);
    assert_eq!(row.completed_at, Some(lease));
    assert!(row.payload.is_none() && row.lease_until.is_none());
}

#[tokio::test]
async fn expired_codes_are_not_sent() {
    let fixture = Fixture::open().await;
    let queued = fixture.enqueue(MailKind::ResetPassword, Locale::En).await;
    let claimed = fixture.enqueue(MailKind::EmailSignIn, Locale::En).await;
    fixture
        .store
        .write(move |tx| {
            tx.execute(
                "UPDATE mail_job SET status = 'sending', attempts = 1, lease_until = ?2 WHERE id = ?1",
                params![claimed, EXPIRY + 10],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let relay = Relay::start(Mode::StartTls, []).await;
    fixture.set_time(EXPIRY);
    let worker = fixture.worker(relay.settings().validate().unwrap());
    assert!(!worker.run_once().await.unwrap());
    assert_eq!(relay.capture.connections.load(Ordering::SeqCst), 0);
    for id in [queued, claimed] {
        let row = job(&fixture.store, id).await;
        assert_eq!(row.status, "expired");
        assert_eq!(row.completed_at, Some(EXPIRY));
        assert!(row.payload.is_none() && row.lease_until.is_none());
    }
}

#[tokio::test]
async fn invitations_of_a_suspended_organisation_wait_until_it_is_resumed() {
    async fn suspend(store: &Store, at: Option<i64>) {
        store
            .write(move |tx| {
                tx.execute("UPDATE organization SET suspended_at = ?1 WHERE id = 1", [at])?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let fixture = Fixture::open().await;
    let id = fixture.enqueue(MailKind::Invitation, Locale::En).await;
    let relay = Relay::start(Mode::StartTls, ["250 accepted"]).await;
    let worker = fixture.worker(relay.settings().validate().unwrap());
    suspend(&fixture.store, Some(NOW)).await;
    assert!(!worker.run_once().await.unwrap());
    assert_eq!(job(&fixture.store, id).await.status, "queued");
    suspend(&fixture.store, None).await;
    assert!(worker.run_once().await.unwrap());
    assert_eq!(job(&fixture.store, id).await.status, "sent");
}

#[tokio::test]
async fn smtp_transient_retries_permanent_drops() {
    let fixture = Fixture::open().await;
    let retry = fixture.enqueue(MailKind::VerifyEmail, Locale::En).await;
    let rejected = fixture.enqueue(MailKind::EmailSignIn, Locale::En).await;
    let relay = Relay::start(
        Mode::Implicit,
        [
            "451 local error",
            "550 mailbox unavailable",
            "421 try again",
            "250 accepted",
        ],
    )
    .await;
    let worker = fixture.worker(relay.settings().validate().unwrap());
    assert!(worker.run_once().await.unwrap());
    let first = job(&fixture.store, retry).await;
    assert_eq!(first.status, "queued");
    assert_eq!(first.attempts, 1);
    assert!(first.next_attempt_at > NOW && first.next_attempt_at < EXPIRY);
    assert!(first.payload.is_some() && first.lease_until.is_none());

    assert!(worker.run_once().await.unwrap());
    let failed = job(&fixture.store, rejected).await;
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.attempts, 1);
    assert!(failed.payload.is_none() && failed.lease_until.is_none());
    fixture.set_time(first.next_attempt_at - 1);
    assert!(!worker.run_once().await.unwrap());
    assert_eq!(relay.attempts(), 2);

    fixture.set_time(first.next_attempt_at);
    assert!(worker.run_once().await.unwrap());
    let second = job(&fixture.store, retry).await;
    assert_eq!(second.status, "queued");
    assert_eq!(second.attempts, 2);
    assert!(second.next_attempt_at - first.next_attempt_at > first.next_attempt_at - NOW);
    fixture.set_time(second.next_attempt_at);
    assert!(worker.run_once().await.unwrap());
    let sent = job(&fixture.store, retry).await;
    assert_eq!(sent.status, "sent");
    assert_eq!(sent.attempts, 3);
    assert!(sent.payload.is_none());
    assert!(!worker.run_once().await.unwrap());
    assert_eq!(relay.attempts(), 4);
}

#[tokio::test]
async fn smtp_errors_and_job_debug_omit_recipients_and_secrets() {
    let log = Log::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer({
            let log = log.clone();
            move || log.clone()
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let fixture = Fixture::open().await;
    let reply: &'static str = concat!(
        "550 refused fixture-recipient@example.test fixture-sender@example.com ",
        "fixture-smtp-user fixture-smtp-password fixture-one-time-code https://example.org/app/invitations/accept"
    );
    let relay = Relay::start(Mode::StartTls, [reply, reply, "250 accepted"]).await;
    let mut settings = relay.settings();
    settings.username = Some(Secret::new(USERNAME));
    let password_file = fixture.data.path().join("smtp-password");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&password_file)
        .unwrap();
    writeln!(file, "{PASSWORD}").unwrap();
    settings.password_file = Some(password_file);
    let smtp = settings.validate().unwrap();
    let recipient = Secret::new(RECIPIENT);
    let error = smtp.send(&recipient, "Fixture notification", CODE).await.unwrap_err();
    assert_eq!(error, SmtpError::Rejected);

    let worker = fixture.worker(smtp.clone());
    let failed = fixture.enqueue(MailKind::Invitation, Locale::En).await;
    assert!(worker.run_once().await.unwrap());
    let sent = fixture.enqueue(MailKind::Invitation, Locale::Fr).await;
    assert!(worker.run_once().await.unwrap());
    assert_eq!(job(&fixture.store, failed).await.status, "failed");
    assert_eq!(job(&fixture.store, sent).await.status, "sent");
    assert_eq!(relay.capture.authentications.load(Ordering::SeqCst), 3);
    let captured = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(captured.contains("smtp_rejected") && captured.contains("sent"));
    let diagnostics = format!("{error} {error:?} {settings:?} {smtp:?} {worker:?} {captured}");
    for private in [RECIPIENT, SENDER, USERNAME, PASSWORD, CODE, INVITATION_LINK] {
        assert!(!diagnostics.contains(private));
    }
    let auth = STANDARD.encode(format!("\0{USERNAME}\0{PASSWORD}"));
    assert!(!diagnostics.contains(&auth));
}

#[tokio::test]
async fn email_links_contain_no_codes() {
    let fixture = Fixture::open().await;
    let relay = Relay::start(Mode::StartTls, ["250 accepted"; 4]).await;
    let worker = fixture.worker(relay.settings().validate().unwrap());
    for (kind, locale, path, subject) in [
        (
            MailKind::Invitation,
            Locale::Fr,
            "/app/invitations/accept",
            "Invitation",
        ),
        (
            MailKind::ResetPassword,
            Locale::En,
            "/app/recover",
            "Reset your password",
        ),
        (
            MailKind::EmailSignIn,
            Locale::Fr,
            "/app/email-sign-in",
            "Code de connexion",
        ),
        (
            MailKind::VerifyEmail,
            Locale::En,
            "/app/account",
            "Verify your email address",
        ),
    ] {
        let id = fixture.enqueue(kind, locale).await;
        assert!(worker.run_once().await.unwrap());
        assert_eq!(job(&fixture.store, id).await.status, "sent");
        let messages = relay.capture.messages.lock().unwrap();
        let (headers, encoded) = messages.last().unwrap().split_once("\r\n\r\n").unwrap();
        assert!(headers.lines().any(|line| line == format!("Subject: {subject}")));
        let encoded = encoded.lines().collect::<String>();
        let body = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
        assert!(body.lines().any(|line| line == CODE));
        let links = body.split_whitespace().filter(|part| part.starts_with("https://"));
        assert_eq!(links.collect::<Vec<_>>(), [format!("https://example.org{path}")]);
        assert!(!headers.contains(CODE));
    }
}

#[tokio::test]
async fn email_links_open_the_console_when_it_is_there() {
    let fixture = Fixture::open().await;
    let relay = Relay::start(Mode::StartTls, ["250 accepted"; 4]).await;
    let worker = fixture.worker(relay.settings().validate().unwrap()).with_console(true);
    for (kind, screen) in [
        (MailKind::Invitation, "/invitation"),
        (MailKind::ResetPassword, "/recover?step=code"),
        (MailKind::EmailSignIn, "/email-sign-in?step=code"),
        (MailKind::VerifyEmail, "/account"),
    ] {
        fixture.enqueue(kind, Locale::En).await;
        assert!(worker.run_once().await.unwrap());
        let messages = relay.capture.messages.lock().unwrap();
        let (_, encoded) = messages.last().unwrap().split_once("\r\n\r\n").unwrap();
        let body = String::from_utf8(STANDARD.decode(encoded.lines().collect::<String>()).unwrap()).unwrap();
        let links = body.split_whitespace().filter(|part| part.starts_with("https://"));
        assert_eq!(
            links.collect::<Vec<_>>(),
            [format!("https://example.org/console/#{screen}")]
        );
    }
}

#[tokio::test]
async fn smtp_platform_invitation_activates_an_account_without_a_membership() {
    const ADMIN: &str = "admin@example.test";
    const INVITEE: &str = RECIPIENT;
    const PASSPHRASE: &str = "fixture admin password";
    const SIGN_IN: &str = "/app/sign-in";
    const ACCEPT: &str = "/app/invitations/accept";
    const USERS: &str = "/platform/users";
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(&data.path().join("db")).await.unwrap();
    let key = Key::from_bytes(&[7; 32]);
    let relay = Relay::start(Mode::StartTls, ["250 accepted"]).await;
    let settings = Settings {
        public_url: "https://status.example.test".parse().unwrap(),
        smtp: Some(relay.settings()),
        ..Settings::default()
    };
    let smtp = settings.smtp_transport().unwrap();
    let runtime = Runtime::new_with_clock(store.clone(), key.clone(), &settings, smtp.clone(), Arc::new(|| NOW))
        .await
        .unwrap();
    runtime
        .identity()
        .bootstrap_admin(ADMIN, Secret::new(PASSPHRASE), NOW)
        .await
        .unwrap();
    let app = runtime.router();
    let sign_in = browser(&app, SIGN_IN, None, None).await;
    let pre = browser_cookie(&sign_in, PRE_SESSION_COOKIE);
    let signed_in = browser(
        &app,
        SIGN_IN,
        Some(pre),
        Some(&[("email", ADMIN), ("password", PASSPHRASE)]),
    )
    .await;
    assert_eq!(signed_in.status(), StatusCode::SEE_OTHER);
    let session = browser_cookie(&signed_in, SESSION_COOKIE);
    let invitation = browser(
        &app,
        "/platform/users/invitations",
        Some(session),
        Some(&[("email", INVITEE)]),
    )
    .await;
    assert_eq!(invitation.status(), StatusCode::SEE_OTHER);
    assert_eq!(invitation.headers()[header::LOCATION], "/platform/users?notice=invited");
    let page = browser(&app, USERS, Some(session), None).await;
    assert_eq!(page.status(), StatusCode::OK);
    let page = String::from_utf8(to_bytes(page.into_body(), 128 * 1024).await.unwrap().to_vec()).unwrap();
    assert!(page.contains(INVITEE) && page.contains("Invitation pending"));

    let queued = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id, org_id, account_id FROM mail_job WHERE kind = 'invitation'",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )?)
        })
        .await
        .unwrap();
    assert_eq!((queued.1, queued.2), (None, None));
    let worker = MailWorker::new(store.clone(), key, settings.public_url, smtp)
        .unwrap()
        .with_clock(|| NOW);
    assert!(worker.run_once().await.unwrap());
    assert_eq!(job(&store, queued.0).await.status, "sent");
    let code = {
        let messages = relay.capture.messages.lock().unwrap();
        let (headers, encoded) = messages.last().unwrap().split_once("\r\n\r\n").unwrap();
        assert!(headers.lines().any(|line| line == format!("To: {INVITEE}")));
        let decoded = STANDARD.decode(encoded.lines().collect::<String>()).unwrap();
        let body = String::from_utf8(decoded).unwrap();
        assert!(body.contains("activate your platform account"));
        let links = body.split_whitespace().filter(|part| part.starts_with("https://"));
        assert_eq!(
            links.collect::<Vec<_>>(),
            ["https://status.example.test/app/invitations/accept"]
        );
        let (_, after_label) = body.split_once("One-time code\r\n").unwrap();
        let code = after_label.lines().next().unwrap();
        assert!(!headers.contains(code));
        code.to_owned()
    };
    assert!(!page.contains(&code));
    let acceptance = browser(&app, ACCEPT, None, None).await;
    let pre = browser_cookie(&acceptance, PRE_SESSION_COOKIE);
    let accepted = browser(
        &app,
        ACCEPT,
        Some(pre),
        Some(&[
            ("email", INVITEE),
            ("code", &code),
            ("password", "fixture user password"),
        ]),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
    assert_eq!(accepted.headers()[header::LOCATION], SIGN_IN);
    let account = store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT email_verified_at, platform_admin, can_create_organisations,
                        (SELECT count(*) FROM membership WHERE account_id = account.id)
                 FROM account WHERE email = ?1",
                [INVITEE],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )?)
        })
        .await
        .unwrap();
    assert_eq!(account, (NOW, false, false, 0));
}

async fn browser(app: &Router, path: &str, cookie: Option<&str>, fields: Option<&[(&str, &str)]>) -> Response {
    let mut request = Request::builder()
        .uri(path)
        .header(header::HOST, "status.example.test")
        .header(header::ACCEPT, "text/html")
        .extension(ConnectInfo(SocketAddr::from(([192, 0, 2, 10], 42000))));
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some(fields) = fields {
        request = request
            .method("POST")
            .header(header::ORIGIN, "https://status.example.test")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let token = csrf_token(cookie.unwrap().split_once('=').unwrap().1);
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.append_pair("csrf_token", token.expose());
        form.extend_pairs(fields.iter().copied());
        Body::from(form.finish())
    } else {
        Body::empty()
    };
    app.clone().oneshot(request.body(body).unwrap()).await.unwrap()
}

fn browser_cookie<'a>(response: &'a Response, name: &str) -> &'a str {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .find_map(|value| {
            let pair = value.to_str().ok()?.split(';').next()?;
            (pair.split_once('=')?.0 == name).then_some(pair)
        })
        .unwrap()
}

#[tokio::test]
async fn smtp_requires_tls_and_checks_the_peer() {
    let recipient = Secret::new(RECIPIENT);
    let plaintext = Relay::start(Mode::NoStartTls, []).await;
    let settings = plaintext.settings();
    assert_eq!(settings.tls, SmtpTls::StartTls);
    assert_eq!(
        settings.validate().unwrap().send(&recipient, "subject", CODE).await,
        Err(SmtpError::Protocol)
    );
    assert_eq!(plaintext.attempts(), 0);

    let untrusted = Relay::start(Mode::StartTls, []).await;
    let mut settings = untrusted.settings();
    settings.ca_file = None;
    assert_eq!(
        settings.validate().unwrap().send(&recipient, "subject", CODE).await,
        Err(SmtpError::Tls)
    );
    assert_eq!(untrusted.attempts(), 0);

    let wrong_name = Relay::start(Mode::WrongName, []).await;
    assert_eq!(
        wrong_name
            .settings()
            .validate()
            .unwrap()
            .send(&recipient, "subject", CODE)
            .await,
        Err(SmtpError::Tls)
    );
    assert_eq!(wrong_name.attempts(), 0);
}

#[tokio::test]
async fn smtp_validates_settings_and_bounds_messages_before_connecting() {
    let relay = Relay::start(Mode::StartTls, []).await;
    let mut settings = relay.settings();
    settings.username = Some(Secret::new(USERNAME));
    assert!(settings.validate().is_err());
    settings.password_file = Some(relay.ca_file.path().join("missing-password"));
    assert!(settings.validate().is_err());
    settings.username = None;
    settings.password_file = None;
    settings.port = Some(0);
    assert!(settings.validate().is_err());
    settings.port = Some(relay.port);
    settings.from = Secret::new(format!("{SENDER}\r\nBcc: other@example.net"));
    assert!(settings.validate().is_err());

    let smtp = relay.settings().validate().unwrap();
    let invalid = Secret::new(format!("{RECIPIENT}, other@example.net"));
    assert_eq!(
        smtp.send(&invalid, "subject", "body").await,
        Err(SmtpError::InvalidRecipient)
    );
    let recipient = Secret::new(RECIPIENT);
    assert_eq!(
        smtp.send(&recipient, "subject\r\nBcc: other@example.net", "body").await,
        Err(SmtpError::InvalidMessage)
    );
    assert_eq!(
        smtp.send(&recipient, "subject", &"a".repeat(32 * 1024)).await,
        Err(SmtpError::MessageTooLarge)
    );
    assert_eq!(relay.capture.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn smtp_send_timeout_covers_the_relay_reply() {
    let relay = Relay::start(Mode::StartTls, [""]).await;
    let smtp = relay.settings().validate().unwrap();
    let send = tokio::spawn(async move { smtp.send(&Secret::new(RECIPIENT), "subject", CODE).await });
    tokio::time::timeout(Duration::from_secs(3), relay.capture.received.notified())
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(11)).await;
    assert_eq!(send.await.unwrap(), Err(SmtpError::Timeout));
}

#[tokio::test]
async fn smtp_in_flight_attempt_expires_with_the_challenge() {
    let fixture = Fixture::open().await;
    let id = fixture.enqueue(MailKind::EmailSignIn, Locale::En).await;
    fixture.set_time(EXPIRY - 1);
    let relay = Relay::start(Mode::StartTls, [""]).await;
    let worker = fixture.worker(relay.settings().validate().unwrap());
    let attempt = tokio::spawn(async move { worker.run_once().await });
    tokio::time::timeout(Duration::from_secs(3), relay.capture.received.notified())
        .await
        .unwrap();
    fixture.set_time(EXPIRY);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();
    assert!(attempt.await.unwrap().unwrap());
    let row = job(&fixture.store, id).await;
    assert_eq!(row.status, "expired");
    assert_eq!(row.completed_at, Some(EXPIRY));
    assert!(row.payload.is_none() && row.lease_until.is_none());
}

struct Fixture {
    data: TempDir,
    store: Store,
    queue: AccountMailQueue,
    key: Key,
    account: i64,
    now: Arc<AtomicI64>,
}

impl Fixture {
    async fn open() -> Self {
        let data = tempfile::tempdir().unwrap();
        let store = Store::open(&data.path().join("db")).await.unwrap();
        let account = store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO account (email, password_hash, created_at) VALUES (?1, '', ?2)",
                    params![RECIPIENT, NOW],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .await
            .unwrap();
        let key = Key::from_bytes(&[7; 32]);
        Self {
            store,
            data,
            queue: AccountMailQueue::new(key.clone()),
            key,
            account,
            now: Arc::new(AtomicI64::new(NOW)),
        }
    }

    async fn enqueue(&self, kind: MailKind, locale: Locale) -> i64 {
        let queue = self.queue.clone();
        let account = self.account;
        self.store
            .write(move |tx| {
                if kind != MailKind::Invitation {
                    insert_challenge(tx, account, kind)?;
                }
                enqueue(&queue, tx, account, kind, locale)
            })
            .await
            .unwrap()
    }

    fn worker(&self, transport: SmtpTransport) -> MailWorker {
        self.worker_for(self.store.clone(), transport)
    }

    fn worker_for(&self, store: Store, transport: SmtpTransport) -> MailWorker {
        let now = self.now.clone();
        let public_url = Url::parse("https://example.org/base?unused=fixture#fragment").unwrap();
        MailWorker::new(store, self.key.clone(), public_url, Some(transport))
            .unwrap()
            .with_clock(move || now.load(Ordering::SeqCst))
    }

    fn set_time(&self, at: i64) {
        self.now.store(at, Ordering::SeqCst);
    }
}

fn insert_challenge(tx: &Transaction<'_>, account: i64, kind: MailKind) -> Result<()> {
    tx.execute(
        "INSERT INTO account_challenge (account_id, kind, token_hash, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![account, kind.as_str(), credential_digest(CODE), NOW, EXPIRY],
    )?;
    Ok(())
}

fn enqueue(queue: &dyn MailQueue, tx: &Transaction<'_>, account: i64, kind: MailKind, locale: Locale) -> Result<i64> {
    let invitation = kind == MailKind::Invitation;
    queue.enqueue(
        tx,
        AccountMail {
            scope: invitation.then_some(OrgScope { org_id: 1 }),
            account_id: (!invitation).then_some(account),
            kind,
            recipient: &Secret::new(RECIPIENT),
            code: &Secret::new(CODE),
            locale,
            created_at: NOW,
            expires_at: EXPIRY,
        },
    )
}

async fn counts(store: &Store) -> (i64, i64) {
    store
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT count(*) FROM account_challenge), (SELECT count(*) FROM mail_job)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

struct JobRow {
    status: String,
    payload: Option<Vec<u8>>,
    attempts: i64,
    next_attempt_at: i64,
    lease_until: Option<i64>,
    completed_at: Option<i64>,
}

async fn job(store: &Store, id: i64) -> JobRow {
    store
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT status, payload, attempts, next_attempt_at, lease_until, completed_at FROM mail_job WHERE id = ?1",
                [id],
                |row| {
                    Ok(JobRow {
                        status: row.get(0)?,
                        payload: row.get(1)?,
                        attempts: row.get(2)?,
                        next_attempt_at: row.get(3)?,
                        lease_until: row.get(4)?,
                        completed_at: row.get(5)?,
                    })
                },
            )?)
        })
        .await
        .unwrap()
}

#[derive(Clone, Copy)]
enum Mode {
    StartTls,
    Implicit,
    NoStartTls,
    WrongName,
}

struct Relay {
    port: u16,
    mode: Mode,
    ca_file: TempDir,
    capture: Arc<Capture>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct Capture {
    connections: AtomicUsize,
    authentications: AtomicUsize,
    messages: Mutex<Vec<String>>,
    received: Notify,
}

impl Relay {
    async fn start(mode: Mode, replies: impl IntoIterator<Item = &'static str>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let ca_file = tempfile::tempdir().unwrap();
        let name = match mode {
            Mode::WrongName => "other.example.org".to_owned(),
            _ => Ipv4Addr::LOCALHOST.to_string(),
        };
        let params = rcgen::CertificateParams::new(vec![name]).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let certificate = params.self_signed(&key).unwrap();
        let certificate_der = certificate.der();
        let pem = format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(certificate_der)
        );
        std::fs::write(ca_file.path().join("ca.pem"), pem).unwrap();
        let tls = ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate_der.clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let tls = TlsAcceptor::from(Arc::new(tls));
        let capture = Arc::new(Capture::default());
        let mut replies: VecDeque<_> = replies.into_iter().collect();
        let task = tokio::spawn({
            let capture = capture.clone();
            async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    capture.connections.fetch_add(1, Ordering::SeqCst);
                    let _ = serve(stream, &tls, mode, &mut replies, &capture).await;
                }
            }
        });
        Self {
            port,
            mode,
            ca_file,
            capture,
            task,
        }
    }

    fn settings(&self) -> SmtpSettings {
        let mut settings: SmtpSettings = serde_json::from_value(serde_json::json!({
            "host": Ipv4Addr::LOCALHOST.to_string(),
            "port": self.port,
            "from": SENDER,
        }))
        .unwrap();
        settings.ca_file = Some(self.ca_file.path().join("ca.pem"));
        if matches!(self.mode, Mode::Implicit) {
            settings.tls = SmtpTls::Implicit;
        }
        settings
    }

    fn attempts(&self) -> usize {
        self.capture.messages.lock().unwrap().len()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    stream: TcpStream,
    tls: &TlsAcceptor,
    mode: Mode,
    replies: &mut VecDeque<&str>,
    capture: &Capture,
) -> io::Result<()> {
    let mut plain = BufReader::new(stream);
    if matches!(mode, Mode::StartTls | Mode::WrongName | Mode::NoStartTls) {
        plain.write_all(b"220 example.org SMTP\r\n").await?;
        let mut line = String::new();
        plain.read_line(&mut line).await?;
        assert!(line.starts_with("EHLO "));
        if matches!(mode, Mode::NoStartTls) {
            plain.write_all(b"250 example.org\r\n").await?;
            line.clear();
            plain.read_line(&mut line).await?;
            assert!(line.is_empty() || line == "QUIT\r\n");
            if !line.is_empty() {
                plain.write_all(b"221 bye\r\n").await?;
            }
            return Ok(());
        }
        plain.write_all(b"250-example.org\r\n250 STARTTLS\r\n").await?;
        line.clear();
        plain.read_line(&mut line).await?;
        assert_eq!(line, "STARTTLS\r\n");
        plain.write_all(b"220 ready\r\n").await?;
    }
    let mut encrypted = BufReader::new(tls.accept(plain.into_inner()).await?);
    if matches!(mode, Mode::Implicit) {
        encrypted.write_all(b"220 example.org SMTP\r\n").await?;
    }
    transaction(encrypted, replies, capture).await
}

async fn transaction<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: BufReader<S>,
    replies: &mut VecDeque<&str>,
    capture: &Capture,
) -> io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let reply = if line.starts_with("EHLO ") {
            "250-example.org\r\n250 AUTH PLAIN"
        } else if let Some(auth) = line.strip_prefix("AUTH PLAIN ") {
            let fields = STANDARD.decode(auth.trim_end()).unwrap();
            assert!(fields == format!("\0{USERNAME}\0{PASSWORD}").as_bytes());
            capture.authentications.fetch_add(1, Ordering::SeqCst);
            "235 authenticated"
        } else if line.starts_with("MAIL FROM:") {
            assert!(line.trim_end() == format!("MAIL FROM:<{SENDER}>"));
            "250 sender accepted"
        } else if line.starts_with("RCPT TO:") {
            assert!(line.trim_end() == format!("RCPT TO:<{RECIPIENT}>"));
            "250 recipient accepted"
        } else if line == "DATA\r\n" {
            stream.write_all(b"354 end with a dot\r\n").await?;
            let mut message = String::new();
            loop {
                line.clear();
                if stream.read_line(&mut line).await? == 0 || line == ".\r\n" {
                    break;
                }
                message.push_str(&line);
            }
            capture.messages.lock().unwrap().push(message);
            capture.received.notify_one();
            let reply = replies.pop_front().expect("unexpected SMTP delivery");
            if reply.is_empty() {
                // Leave DATA unanswered until the client disconnects.
                line.clear();
                stream.read_line(&mut line).await?;
                return Ok(());
            }
            reply
        } else if line == "QUIT\r\n" {
            stream.write_all(b"221 bye\r\n").await?;
            return stream.shutdown().await;
        } else {
            panic!("unexpected fixture SMTP command");
        };
        stream.write_all(reply.as_bytes()).await?;
        stream.write_all(b"\r\n").await?;
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
