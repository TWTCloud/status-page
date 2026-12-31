mod agent;
mod collector;
mod local_tls;
mod server;

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use tokio::signal::unix::{signal, SignalKind};
use tracing_subscriber::{filter::Targets, layer::SubscriberExt, util::SubscriberInitExt};
use twt_status::apt;
use twt_status::backup::{self, RestoreSource, S3Storage};
use twt_status::clock;
use twt_status::crypto::Key;
use twt_status::error::{Error, Result};
use twt_status::http::admin::identity::reset_admin_password_from_file;
use twt_status::http::admin::runtime::{identity_providers, instance_identity};
use twt_status::http::{healthcheck, snapshot_gateway};
use twt_status::import;
use twt_status::page_domains::{CustomDomains, SystemDns};
use twt_status::phase3::Phase3;
use twt_status::public_snapshot::SnapshotStorage;
use twt_status::settings::{Mode, Settings, SettingsSource};
use twt_status::store::Store;

const USAGE: &str = "Usage: twt-status [server|snapshot-gateway|healthcheck|check-settings|migrate|backup PATH|restore SOURCE [--sha256 HEX]|import FILE|import-kuma FILE [--organization SLUG]|export [--organization SLUG]] [--settings PATH]\n       twt-status (create-admin|reset-admin-password) --email EMAIL --password-file PATH [--settings PATH]\n       twt-status agent [--server-url URL] [--token-file PATH] --data-dir DIR [--listen ADDRESS]\n       twt-status pair --server-url URL --data-dir DIR\n       twt-status export-shell --api URL [--page SLUG] --out DIR\n       twt-status --version";

#[derive(Clone, Copy)]
enum AdminPasswordAction {
    Create,
    Reset,
}

enum Command {
    Server,
    SnapshotGateway,
    Healthcheck,
    CheckSettings,
    Migrate,
    Backup(PathBuf),
    Restore(OsString, Option<String>),
    Import(PathBuf),
    ImportKuma(PathBuf, String),
    Export(String),
    AdminPassword {
        action: AdminPasswordAction,
        email: Option<String>,
        password_file: Option<PathBuf>,
    },
}

enum Args {
    Version,
    DockerUpdateHelper {
        data_dir: PathBuf,
        job_id: String,
    },
    DockerUpdateContainer {
        name: String,
        image: String,
        data_dir: PathBuf,
    },
    Agent {
        /// Absent for a collector that resumes its pairing.
        server_url: Option<String>,
        token_file: Option<PathBuf>,
        data_dir: PathBuf,
        listen: Option<SocketAddr>,
    },
    Pair {
        server_url: String,
        data_dir: PathBuf,
    },
    /// What `twt-status-update.service` runs, as root; not for a person to type.
    AptUpdateHelper {
        recover: bool,
    },
    Server {
        command: Command,
        settings: Option<PathBuf>,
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
    let mut listen = None;
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            "--server-url" if server_url.is_none() => server_url = Some(args.next()?.into_string().ok()?),
            "--token-file" if token_file.is_none() => token_file = Some(args.next()?.into()),
            "--data-dir" if data_dir.is_none() => data_dir = Some(args.next()?.into()),
            "--listen" if listen.is_none() => listen = Some(args.next()?.to_str()?.parse().ok()?),
            _ => return None,
        }
    }
    // A token file runs without a saved pairing: it needs its server, and serves no page.
    if token_file.is_some() && (server_url.is_none() || listen.is_some()) {
        return None;
    }
    Some(Args::Agent {
        server_url,
        token_file,
        data_dir: data_dir?,
        listen,
    })
}

fn parse_pair(args: impl Iterator<Item = OsString>) -> Option<Args> {
    match parse_agent(args)? {
        Args::Agent {
            server_url: Some(server_url),
            token_file: None,
            data_dir,
            listen: None,
        } => Some(Args::Pair { server_url, data_dir }),
        _ => None,
    }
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
    let first = args.next().unwrap_or_else(|| OsString::from("server"));
    let mut command = match first.to_str()? {
        "--version" if args.next().is_none() => return Some(Args::Version),
        "docker-update-helper" => {
            let data_dir = args.next()?.into();
            let job_id = args.next()?.into_string().ok()?;
            return args
                .next()
                .is_none()
                .then_some(Args::DockerUpdateHelper { data_dir, job_id });
        }
        "docker-update-container" => {
            let name = args.next()?.into_string().ok()?;
            let image = args.next()?.into_string().ok()?;
            let data_dir = args
                .next()
                .map_or_else(|| PathBuf::from(twt_status::former_name::DATA_DIR), PathBuf::from);
            return args
                .next()
                .is_none()
                .then_some(Args::DockerUpdateContainer { name, image, data_dir });
        }
        "agent" => return parse_agent(args),
        "pair" => return parse_pair(args),
        "apt-update-helper" => {
            let recover = match args.next() {
                None => false,
                Some(flag) if flag.to_str() == Some("--recover") && args.next().is_none() => true,
                Some(_) => return None,
            };
            return Some(Args::AptUpdateHelper { recover });
        }
        "export-shell" => return parse_export_shell(args),
        "server" => Command::Server,
        "snapshot-gateway" => Command::SnapshotGateway,
        "healthcheck" => Command::Healthcheck,
        "check-settings" => Command::CheckSettings,
        "migrate" => Command::Migrate,
        "backup" => Command::Backup(args.next()?.into()),
        "restore" => Command::Restore(args.next()?, None),
        "import" => Command::Import(args.next()?.into()),
        "import-kuma" => Command::ImportKuma(args.next()?.into(), "default".into()),
        "export" => Command::Export("default".into()),
        "create-admin" | "reset-admin-password" => Command::AdminPassword {
            action: if first == "create-admin" {
                AdminPasswordAction::Create
            } else {
                AdminPasswordAction::Reset
            },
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
            ("--organization", Command::Export(_) | Command::ImportKuma(..)) if organization.is_none() => {
                organization = Some(args.next()?.into_string().ok()?);
            }
            ("--sha256", Command::Restore(..)) if sha256.is_none() => {
                sha256 = Some(args.next()?.into_string().ok()?);
            }
            ("--email", Command::AdminPassword { email, .. }) if email.is_none() => {
                *email = Some(args.next()?.into_string().ok()?);
            }
            ("--password-file", Command::AdminPassword { password_file, .. }) if password_file.is_none() => {
                *password_file = Some(args.next()?.into());
            }
            _ => return None,
        }
    }
    if let Some(slug) = organization {
        match &mut command {
            Command::Export(target) | Command::ImportKuma(_, target) => *target = slug,
            _ => return None,
        }
    }
    if let Command::Restore(_, digest) = &mut command {
        *digest = sha256;
    }
    if matches!(
        command,
        Command::AdminPassword { email: None, .. }
            | Command::AdminPassword {
                password_file: None,
                ..
            }
    ) {
        return None;
    }
    Some(Args::Server { command, settings })
}

fn main() -> ExitCode {
    #[cfg(feature = "probe-kafka-producer")]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(twt_status::probe::kafka_producer::WORKER_ARG))
    {
        return twt_status::probe::kafka_producer::run_worker();
    }
    twt_status::former_name::settle_temporary_files();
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
        Args::Version => {
            println!("{}", twt_status::updates::installed_version());
            Ok(())
        }
        Args::DockerUpdateHelper { data_dir, job_id } => {
            init_tracing("info");
            twt_status::update_docker::run_helper(&data_dir, &job_id).await
        }
        Args::DockerUpdateContainer { name, image, data_dir } => {
            init_tracing("info");
            twt_status::update_docker::run_manual(&name, &image, &data_dir).await
        }
        Args::Agent {
            server_url,
            token_file,
            data_dir,
            listen,
        } => {
            init_tracing("info");
            let shutdown = shutdown_signal()?;
            match (server_url, token_file) {
                (Some(server_url), Some(token_file)) => agent::run(&server_url, &token_file, &data_dir, shutdown).await,
                (server_url, _) => collector::agent_command(&data_dir, server_url.as_deref(), listen, shutdown).await,
            }
        }
        Args::AptUpdateHelper { recover } => {
            init_tracing("info");
            let updater = apt::Updater {
                paths: apt::Paths::default(),
                package: apt::installed_package().ok_or(Error::Code("not installed from a Debian package"))?,
                machine: apt::Host,
            };
            if recover {
                updater.recover()
            } else {
                updater.serve()
            }
        }
        Args::Pair { server_url, data_dir } => {
            init_tracing("info");
            collector::pair_only(&data_dir, &server_url).await
        }
        Args::ExportShell { api, page, out } => {
            init_tracing("info");
            twt_status::page_files::export(&api, page.as_deref(), &out)
        }
        Args::Server { command, settings } => {
            let source = SettingsSource::load(settings.as_deref()).inspect_err(|_| init_tracing("info"))?;
            init_tracing(&source.base().log_level);
            execute(command, source).await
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
        .with(Targets::new().with_target("twt_status", level))
        .with(tracing_subscriber::fmt::layer().json().with_writer(std::io::stderr))
        .init();
}

async fn execute(command: Command, source: SettingsSource) -> Result<()> {
    let settings = source.base();
    match command {
        Command::CheckSettings => {
            settings.smtp_transport()?;
            identity_providers(settings)?;
            println!(r#"{{"valid":true}}"#);
            return Ok(());
        }
        Command::Healthcheck => return healthcheck(settings.listen).await,
        Command::Restore(backup, checksum) => return restore_database(settings, backup, checksum).await,
        Command::AdminPassword { action, .. } if settings.mode != Mode::SelfHosted => {
            return Err(Error::Code(match action {
                AdminPasswordAction::Create => "create-admin requires self-hosted mode",
                AdminPasswordAction::Reset => "reset-admin-password requires self-hosted mode",
            }));
        }
        _ => {}
    }

    let _database_guard = backup::lock_database(&settings.data_dir)?;
    let _role_guard = if matches!(command, Command::Server) {
        let directory = &settings.data_dir;
        let guard = agent::installation::lock(directory)?;
        if let Some(installation) =
            agent::installation::Installation::resume(directory, false, agent::client_tls).await?
        {
            return collector::serve(settings, Ok(installation), agent::client_tls()?, shutdown_signal()?).await;
        }
        Some(guard)
    } else {
        None
    };
    let store = if matches!(
        command,
        Command::AdminPassword {
            action: AdminPasswordAction::Reset,
            ..
        }
    ) {
        Store::open_existing(&settings.data_dir).await?
    } else {
        Store::open(&settings.data_dir).await?
    };
    match command {
        Command::Server => {
            let signal = shutdown_signal()?;
            if !source.file_present() && twt_status::platform_settings::setup_available(&store).await? {
                if let Some(installation) =
                    agent::installation::Installation::resume(&settings.data_dir, true, agent::client_tls).await?
                {
                    drop(store);
                    return collector::serve(settings, Ok(installation), agent::client_tls()?, signal).await;
                }
            }
            twt_status::probe::ping::warn_if_icmp_not_permitted();
            let key = engine_key(&store, &settings.secret_key_file).await?;
            server::run(store, key, source, signal).await
        }
        Command::SnapshotGateway => {
            let key = Key::load(&settings.secret_key_file)?;
            let phase3 = configure_phase3(store, &key, settings)?;
            let app = snapshot_gateway(&phase3)?;
            let listener = tokio::net::TcpListener::bind(settings.listen)
                .await
                .map_err(|_| Error::Code("cannot bind snapshot gateway"))?;
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
                .await
                .map_err(|_| Error::Code("snapshot gateway failed"))
        }
        Command::Backup(path) => store.backup(&path).await,
        Command::AdminPassword {
            action: AdminPasswordAction::Create,
            email: Some(email),
            password_file: Some(path),
        } => {
            let key = engine_key(&store, &settings.secret_key_file).await?;
            instance_identity(store, key, settings)
                .bootstrap_admin_from_file(&email, &path, clock::now())
                .await?;
            Ok(())
        }
        Command::AdminPassword {
            action: AdminPasswordAction::Reset,
            email: Some(email),
            password_file: Some(path),
        } => reset_admin_password_from_file(&store, &email, &path, clock::now()).await,
        Command::AdminPassword { .. } => Err(Error::Code(
            "administrator credentials require email and a private password file",
        )),
        Command::Import(path) => {
            let key = Key::load(&settings.secret_key_file)?;
            let counts = import::import(&store, &key, &path).await?;
            println!(
                "{}",
                serde_json::to_string(&counts).map_err(|_| Error::Code("cannot format import counts"))?
            );
            Ok(())
        }
        Command::ImportKuma(path, organization) => {
            let key = Key::load(&settings.secret_key_file)?;
            let report = import::kuma::import(&store, &key, &path, organization).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|_| Error::Code("cannot format import report"))?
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
    let phase3 = Phase3::with_shell_origin(
        store,
        key,
        settings.status_origin().clone(),
        settings.shell_origin.clone(),
        settings.trusted_proxies.clone(),
        storage,
        Arc::new(twt_status::clock::now),
    )?;
    let Some(custom) = &settings.custom_domains else {
        return Ok(phase3);
    };
    let own = [&settings.public_url, settings.status_origin()];
    let custom = CustomDomains::new(&custom.target, own, Arc::new(SystemDns))?;
    Ok(phase3.with_custom_domains(custom))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_instance_key_refuses_subscriber_secrets() {
        for (table, insert) in [
            (
                "browser_push_key",
                "INSERT INTO browser_push_key (id, private_key) VALUES (1, ?1)",
            ),
            (
                "page_subscriber",
                "INSERT INTO page_subscriber
                (org_id, page_id, kind, address, address_digest, whole_page, every_update, created_at)
                VALUES (1, 1, 'browser', ?1, zeroblob(32), 1, 0, 0)",
            ),
            (
                "page_delivery",
                "INSERT INTO page_delivery
                (org_id, page_id, request, expires_at, next_attempt_at) VALUES (1, 1, ?1, 1, 0)",
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open(&directory.path().join("data")).await.unwrap();
            let path = directory.path().join("instance.key");
            store.write(move |tx| {
                tx.execute(
                    "INSERT INTO status_page (id, org_id, slug, lifecycle, visibility, title, description, locale, footer_links)
                     VALUES (1, 1, 'fixture', 'published', 'public', 'Fixture', '', 'en', '[]')",
                    [],
                )?;
                let sealed = twt_status::crypto::seal(&Key::from_bytes(&[1; 32]), "fixture");
                tx.execute(insert, [sealed])?;
                Ok(())
            }).await.unwrap();
            assert!(
                matches!(
                    engine_key(&store, &path).await,
                    Err(Error::Code("instance key is missing for existing configuration"))
                ),
                "{table}"
            );
            assert!(!path.exists(), "{table}");
        }
    }

    #[test]
    fn agent_still_accepts_an_existing_token_file() {
        let parse = |arguments: &[&str]| parse_args(arguments.iter().map(OsString::from));
        assert!(matches!(
            parse(&["agent", "--server-url", "https://example.com", "--token-file", "/tmp/collector.key", "--data-dir", "/tmp/collector"]),
            Some(Args::Agent { token_file: Some(path), .. }) if path == Path::new("/tmp/collector.key")
        ));
        assert!(matches!(
            parse(&[
                "agent",
                "--server-url",
                "https://example.com",
                "--data-dir",
                "/tmp/collector"
            ]),
            Some(Args::Agent { token_file: None, .. })
        ));
        // The collector package's unit resumes a pairing, and listens on loopback only.
        assert!(matches!(
            parse(&["agent", "--data-dir", "/tmp/collector", "--listen", "127.0.0.1:8787"]),
            Some(Args::Agent {
                server_url: None,
                listen: Some(_),
                ..
            })
        ));
        assert!(matches!(
            parse(&[
                "pair",
                "--server-url",
                "https://example.com",
                "--data-dir",
                "/tmp/collector"
            ]),
            Some(Args::Pair { .. })
        ));
        for refused in [
            &["pair", "--data-dir", "/tmp/collector"][..],
            &[
                "agent",
                "--data-dir",
                "/tmp/collector",
                "--token-file",
                "/tmp/collector.key",
            ],
            &["agent", "--data-dir", "/tmp/collector", "--listen", "localhost"],
        ] {
            assert!(parse(refused).is_none(), "{refused:?}");
        }
        assert!(matches!(
            parse(&[]),
            Some(Args::Server {
                command: Command::Server,
                ..
            })
        ));
    }
}
