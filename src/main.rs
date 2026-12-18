mod agent;

use status_page::backup::{self, BackupJob, RestoreSource, S3Storage};
use status_page::clock;
use status_page::crypto::Key;
use status_page::error::{Error, Result};
use status_page::http::admin::runtime::{identity_providers, instance_identity, Runtime};
use status_page::http::{healthcheck, snapshot_gateway, ProjectionHealth};
use status_page::import;
use status_page::phase3::Phase3;
use status_page::public_snapshot::SnapshotStorage;
use status_page::settings::{load_settings, Mode, Settings};
use status_page::store::Store;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tracing_subscriber::{filter::Targets, layer::SubscriberExt, util::SubscriberInitExt};

const USAGE: &str = "Usage: status-page <server|snapshot-gateway|healthcheck|check-settings|migrate|backup PATH|restore SOURCE [--sha256 HEX]|import FILE|export [--organization SLUG]|create-admin --email EMAIL --password-file PATH> [--settings PATH]\n       status-page agent --server-url URL --token-file PATH --data-dir DIR\n       status-page export-shell --api URL [--page SLUG] --out DIR";

enum Command {
    Server,
    SnapshotGateway,
    Healthcheck,
    CheckSettings,
    Migrate,
    Backup(PathBuf),
    Restore(OsString, Option<String>),
    Import(PathBuf),
    Export(String),
    CreateAdmin {
        email: Option<String>,
        password_file: Option<PathBuf>,
    },
}

enum Args {
    Agent {
        server_url: String,
        token_file: PathBuf,
        data_dir: PathBuf,
    },
    Server {
        command: Command,
        settings: PathBuf,
    },
    ExportShell {
        api: String,
        page: Option<String>,
        out: PathBuf,
    },
}

fn parse_agent(mut args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut server_url = None;
    let mut token_file = None;
    let mut data_dir = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--server-url" if server_url.is_none() => server_url = Some(args.next()?.into_string().ok()?),
            "--token-file" if token_file.is_none() => token_file = Some(args.next()?.into()),
            "--data-dir" if data_dir.is_none() => data_dir = Some(args.next()?.into()),
            _ => return None,
        }
    }
    Some(Args::Agent {
        server_url: server_url?,
        token_file: token_file?,
        data_dir: data_dir?,
    })
}

fn parse_export_shell(mut args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut api = None;
    let mut page = None;
    let mut out = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--api" if api.is_none() => api = Some(args.next()?.into_string().ok()?),
            "--page" if page.is_none() => page = Some(args.next()?.into_string().ok()?),
            "--out" if out.is_none() => out = Some(args.next()?.into()),
            _ => return None,
        }
    }
    Some(Args::ExportShell {
        api: api?,
        page,
        out: out?,
    })
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<Args> {
    let mut command = match args.next()?.to_str()? {
        "agent" => return parse_agent(args),
        "export-shell" => return parse_export_shell(args),
        "server" => Command::Server,
        "snapshot-gateway" => Command::SnapshotGateway,
        "healthcheck" => Command::Healthcheck,
        "check-settings" => Command::CheckSettings,
        "migrate" => Command::Migrate,
        "backup" => Command::Backup(args.next()?.into()),
        "restore" => Command::Restore(args.next()?, None),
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
    let mut sha256 = None;
    while let Some(flag) = args.next() {
        match (flag.to_str()?, &mut command) {
            ("--settings", _) if settings.is_none() => settings = Some(PathBuf::from(args.next()?)),
            ("--organization", Command::Export(_)) if organization.is_none() => {
                organization = Some(args.next()?.into_string().ok()?);
            }
            ("--sha256", Command::Restore(..)) if sha256.is_none() => {
                sha256 = Some(args.next()?.into_string().ok()?);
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
    if let Command::Restore(_, digest) = &mut command {
        *digest = sha256;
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
    Some(Args::Server { command, settings })
}

fn main() -> ExitCode {
    #[cfg(feature = "probe-kafka-producer")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(status_page::probe::kafka_producer::WORKER_ARG))
    {
        return status_page::probe::kafka_producer::run_worker();
    }
    run_main()
}

#[tokio::main]
async fn run_main() -> ExitCode {
    let Some(args) = parse_args(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error);
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args) -> Result<()> {
    match args {
        Args::Agent {
            server_url,
            token_file,
            data_dir,
        } => {
            init_tracing("info");
            agent::run(&server_url, &token_file, &data_dir, shutdown_signal()?).await
        }
        Args::ExportShell { api, page, out } => {
            init_tracing("info");
            status_page::page_files::export(&api, page.as_deref(), &out)
        }
        Args::Server { command, settings } => {
            let settings = load_settings(&settings).inspect_err(|_| init_tracing("info"))?;
            init_tracing(&settings.log_level);
            execute(command, settings).await
        }
    }
}

fn shutdown_signal() -> Result<impl std::future::Future<Output = ()>> {
    let mut terminate = signal(SignalKind::terminate()).map_err(|_| Error::Code("cannot listen for SIGTERM"))?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| Error::Code("cannot listen for SIGINT"))?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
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
            identity_providers(&settings)?;
            println!(r#"{{"valid":true}}"#);
            return Ok(());
        }
        Command::Healthcheck => return healthcheck(settings.listen).await,
        Command::Restore(source, checksum) => return restore_database(&settings, source, checksum).await,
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
    let _database_guard = backup::lock_database(&settings.data_dir)?;
    let store = Store::open(&settings.data_dir).await?;
    match command {
        Command::Server => {
            let signal = shutdown_signal()?;
            let listener = tokio::net::TcpListener::bind(settings.listen)
                .await
                .map_err(|_| Error::Code("cannot bind listener"))?;
            status_page::probe::ping::warn_if_icmp_not_permitted();
            let key = engine_key(&store, &settings.secret_key_file).await?;
            let phase3 = Arc::new(configure_phase3(store.clone(), &key, &settings)?);
            let backup = settings
                .backup
                .as_ref()
                .map(|config| BackupJob::new(config, &settings.data_dir, settings.snapshot_bucket()).map(Arc::new))
                .transpose()?;
            let (stop_worker, requested) = watch::channel(false);
            let runtime = Runtime::new(store.clone(), key.clone(), &settings, smtp)
                .await?
                .with_shutdown(requested.clone());
            let registry = runtime.registry().clone();
            let app = runtime
                .router_with_phase3(&phase3)?
                .layer(axum::Extension(ProjectionHealth {
                    phase3: phase3.clone(),
                    backup: backup.clone(),
                }));
            if let Err(error) = runtime.start_checks().await {
                registry.stop_all().await;
                return Err(error);
            }
            let phase3_worker = {
                let shutdown = stop_worker.subscribe();
                tokio::spawn(async move { phase3.run(shutdown).await })
            };
            let backup_worker = backup.map(|job| {
                let shutdown = stop_worker.subscribe();
                tokio::spawn(async move { job.run_scheduled(&store, &key, shutdown).await })
            });
            let workers = tokio::spawn(runtime.run_workers(requested));
            let signal_worker = stop_worker.clone();
            tracing::info!("server started");
            let shutdown = async move {
                signal.await;
                signal_worker.send_replace(true);
            };
            let served = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(shutdown)
                .await;
            stop_worker.send_replace(true);
            if workers.await.is_err() {
                tracing::warn!("background workers failed");
            }
            registry.stop_all().await;
            if phase3_worker.await.is_err() {
                tracing::warn!("public projection worker failed");
            }
            if let Some(worker) = backup_worker {
                if worker.await.is_err() {
                    tracing::warn!("backup worker failed");
                }
            }
            served.map_err(|_| Error::Code("server failed"))?;
            tracing::info!("server stopped");
            Ok(())
        }
        Command::SnapshotGateway => {
            let key = Key::load(&settings.secret_key_file)?;
            let phase3 = configure_phase3(store, &key, &settings)?;
            let app = snapshot_gateway(&phase3)?;
            let listener = tokio::net::TcpListener::bind(settings.listen)
                .await
                .map_err(|_| Error::Code("cannot bind snapshot gateway"))?;
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .await
                .map_err(|_| Error::Code("snapshot gateway failed"))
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
        Command::Migrate | Command::CheckSettings | Command::Healthcheck | Command::Restore(..) => Ok(()),
    }
}

fn configure_phase3(store: Store, key: &Key, settings: &Settings) -> Result<Phase3> {
    let storage = settings
        .snapshot
        .as_ref()
        .map(|config| {
            config
                .storage(settings.backup_bucket())
                .map(|storage| Arc::new(storage) as Arc<dyn SnapshotStorage>)
        })
        .transpose()?;
    Phase3::with_shell_origin(
        store,
        key,
        settings.status_origin().clone(),
        settings.shell_origin.clone(),
        settings.trusted_proxies.clone(),
        storage,
        Arc::new(status_page::clock::now),
    )
}

async fn restore_database(settings: &Settings, source: OsString, checksum: Option<String>) -> Result<()> {
    let path;
    let storage;
    let source = if let Some(checksum) = checksum.as_deref() {
        path = PathBuf::from(source);
        RestoreSource::File {
            path: &path,
            sha256: checksum,
        }
    } else {
        let key = source.to_str().ok_or(Error::Code("invalid backup object key"))?;
        let backup = settings
            .backup
            .as_ref()
            .ok_or(Error::Code("S3 backups are not configured"))?;
        storage = S3Storage::new(&backup.s3, settings.snapshot_bucket())?;
        RestoreSource::Object { storage: &storage, key }
    };
    let report = backup::restore(
        &settings.data_dir,
        &settings.secret_key_file,
        Store::SCHEMA_VERSION,
        source,
    )
    .await?;
    println!(
        "{}",
        serde_json::json!({"safety_copy": report.safety_copy, "directory_synced": report.directory_synced})
    );
    if !report.directory_synced {
        return Err(Error::Code("restored database directory could not be synchronized"));
    }
    Ok(())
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
