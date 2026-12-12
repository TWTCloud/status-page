use status_page::clock;
use status_page::crypto::Key;
use status_page::error::{Error, Result};
use status_page::http::admin::runtime::{instance_identity, Runtime};
use status_page::http::healthcheck;
use status_page::import;
use status_page::settings::{load_settings, Mode, Settings};
use status_page::store::Store;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tracing_subscriber::{filter::Targets, layer::SubscriberExt, util::SubscriberInitExt};

const USAGE: &str = "Usage: status-page <server|healthcheck|check-settings|migrate|backup PATH|import FILE|export [--organization SLUG]|create-admin --email EMAIL --password-file PATH> [--settings PATH]";

enum Command {
    Server,
    Healthcheck,
    CheckSettings,
    Migrate,
    Backup(PathBuf),
    Import(PathBuf),
    Export(String),
    CreateAdmin {
        email: Option<String>,
        password_file: Option<PathBuf>,
    },
}

struct Args {
    command: Command,
    settings: PathBuf,
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut command = match args.next()?.to_str()? {
        "server" => Command::Server,
        "healthcheck" => Command::Healthcheck,
        "check-settings" => Command::CheckSettings,
        "migrate" => Command::Migrate,
        "backup" => Command::Backup(args.next()?.into()),
        "import" => Command::Import(args.next()?.into()),
        "export" => Command::Export("default".into()),
        "create-admin" => Command::CreateAdmin {
            email: None,
            password_file: None,
        },
        _ => return None,
    };
    let mut settings = None;
    let mut organization = None;
    while let Some(flag) = args.next() {
        match (flag.to_str()?, &mut command) {
            ("--settings", _) if settings.is_none() => settings = Some(PathBuf::from(args.next()?)),
            ("--organization", Command::Export(_)) if organization.is_none() => {
                organization = Some(args.next()?.into_string().ok()?);
            }
            ("--email", Command::CreateAdmin { email, .. }) if email.is_none() => {
                *email = Some(args.next()?.into_string().ok()?);
            }
            ("--password-file", Command::CreateAdmin { password_file, .. }) if password_file.is_none() => {
                *password_file = Some(args.next()?.into());
            }
            _ => return None,
        }
    }
    if let Some(slug) = organization {
        command = Command::Export(slug);
    }
    if matches!(
        command,
        Command::CreateAdmin { email: None, .. }
            | Command::CreateAdmin {
                password_file: None,
                ..
            }
    ) {
        return None;
    }
    let settings = settings.unwrap_or_else(|| PathBuf::from("/etc/status-page/settings.json"));
    Some(Args { command, settings })
}

#[tokio::main]
async fn main() -> ExitCode {
    let Some(args) = parse_args(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let settings = match load_settings(&args.settings) {
        Ok(settings) => settings,
        Err(error) => {
            init_tracing("info");
            tracing::error!(%error);
            return ExitCode::FAILURE;
        }
    };
    init_tracing(&settings.log_level);
    match execute(args.command, settings).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error);
            ExitCode::FAILURE
        }
    }
}

fn init_tracing(level: &str) {
    let level = level.parse::<tracing::Level>().expect("validated log level");
    // HTTP and TLS libraries can trace destinations and peer data.
    tracing_subscriber::registry()
        .with(Targets::new().with_target("status_page", level))
        .with(tracing_subscriber::fmt::layer().json().with_writer(std::io::stderr))
        .init();
}

async fn execute(command: Command, settings: Settings) -> Result<()> {
    match command {
        Command::CheckSettings => {
            settings.smtp_transport()?;
            println!(r#"{{"valid":true}}"#);
            return Ok(());
        }
        Command::Healthcheck => return healthcheck(settings.listen).await,
        Command::CreateAdmin { .. } if settings.mode != Mode::SelfHosted => {
            return Err(Error::Code("create-admin requires self-hosted mode"));
        }
        _ => {}
    }

    let smtp = if matches!(command, Command::Server) {
        settings.smtp_transport()?
    } else {
        None
    };
    let store = Store::open(&settings.data_dir).await?;
    match command {
        Command::Server => {
            let mut terminate =
                signal(SignalKind::terminate()).map_err(|_| Error::Code("cannot listen for SIGTERM"))?;
            let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| Error::Code("cannot listen for SIGINT"))?;
            let listener = tokio::net::TcpListener::bind(settings.listen)
                .await
                .map_err(|_| Error::Code("cannot bind listener"))?;
            status_page::probe::ping::warn_if_icmp_not_permitted();
            let key = engine_key(&store, &settings.secret_key_file).await?;
            let (stop_worker, requested) = watch::channel(false);
            let runtime = Runtime::new(store, key, &settings, smtp)
                .await?
                .with_shutdown(requested.clone());
            runtime.start_checks().await?;
            let registry = runtime.registry().clone();
            let app = runtime.router();
            let workers = tokio::spawn(runtime.run_workers(requested));
            let signal_worker = stop_worker.clone();
            tracing::info!("server started");
            let shutdown = async move {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = interrupt.recv() => {}
                }
                signal_worker.send_replace(true);
            };
            let served = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(shutdown)
                .await;
            stop_worker.send_replace(true);
            registry.stop_all().await;
            if workers.await.is_err() {
                tracing::warn!("background workers failed");
            }
            served.map_err(|_| Error::Code("server failed"))?;
            tracing::info!("server stopped");
            Ok(())
        }
        Command::Backup(path) => store.backup(&path).await,
        Command::CreateAdmin {
            email: Some(email),
            password_file: Some(path),
        } => {
            let key = engine_key(&store, &settings.secret_key_file).await?;
            instance_identity(store, key, &settings)
                .bootstrap_admin_from_file(&email, &path, clock::now())
                .await?;
            Ok(())
        }
        Command::CreateAdmin { .. } => Err(Error::Code("create-admin requires email and a private password file")),
        Command::Import(path) => {
            let key = Key::load(&settings.secret_key_file)?;
            let counts = import::import(&store, &key, &path).await?;
            println!(
                "{}",
                serde_json::to_string(&counts).map_err(|_| Error::Code("cannot format import counts"))?
            );
            Ok(())
        }
        Command::Export(organization) => {
            let scope = store.organization(&organization).await?;
            let key = Key::load(&settings.secret_key_file)?;
            let document = import::export(&scope, &store, &key).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&document).map_err(|_| Error::Code("cannot format export"))?
            );
            Ok(())
        }
        Command::Migrate | Command::CheckSettings | Command::Healthcheck => Ok(()),
    }
}

async fn engine_key(store: &Store, path: &Path) -> Result<Key> {
    if !matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == ErrorKind::NotFound) {
        return Key::load(path);
    }
    if store.has_encrypted_configuration().await? {
        return Err(Error::Code("instance key is missing for existing configuration"));
    }

    // The image starts with an empty volume. Publish a complete, private key
    // without replacing one provisioned by another process.
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|_| Error::Code("cannot create instance key"))?;
    let mut bytes = zeroize::Zeroizing::new([0; 32]);
    aws_lc_rs::rand::fill(&mut bytes[..]).map_err(|_| Error::Code("cannot generate instance key"))?;
    file.write_all(&bytes[..])
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| Error::Code("cannot write instance key"))?;
    if let Err(error) = file.persist_noclobber(path) {
        if error.error.kind() != ErrorKind::AlreadyExists {
            return Err(Error::Code("cannot save instance key"));
        }
    }
    Key::load(path)
}
