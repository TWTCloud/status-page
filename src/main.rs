use status_page::error::{Error, Result};
use status_page::http::{router, AppState};
use status_page::settings::{load_settings, Settings};
use status_page::store::Store;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::signal::unix::{signal, SignalKind};

const USAGE: &str = "Usage: status-page <server|check-settings|migrate|backup PATH> [--settings PATH]";

enum Command {
    Server,
    CheckSettings,
    Migrate,
    Backup(PathBuf),
}

struct Args {
    command: Command,
    settings: PathBuf,
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<Args> {
    let command = match args.next()?.to_str()? {
        "server" => Command::Server,
        "check-settings" => Command::CheckSettings,
        "migrate" => Command::Migrate,
        "backup" => Command::Backup(args.next()?.into()),
        _ => return None,
    };
    let settings = match args.next() {
        None => PathBuf::from("/etc/status-page/settings.json"),
        Some(flag) if flag == "--settings" => args.next()?.into(),
        _ => return None,
    };
    if args.next().is_some() {
        return None;
    }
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
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_max_level(level.parse::<tracing::Level>().expect("validated log level"))
        .init();
}

async fn execute(command: Command, settings: Settings) -> Result<()> {
    if matches!(command, Command::CheckSettings) {
        println!(r#"{{"valid":true}}"#);
        return Ok(());
    }

    let store = Store::open(&settings.data_dir).await?;
    match command {
        Command::Server => {
            let mut terminate =
                signal(SignalKind::terminate()).map_err(|_| Error::Code("cannot listen for SIGTERM"))?;
            let mut interrupt = signal(SignalKind::interrupt()).map_err(|_| Error::Code("cannot listen for SIGINT"))?;
            let listener = tokio::net::TcpListener::bind(settings.listen)
                .await
                .map_err(|_| Error::Code("cannot bind listener"))?;
            tracing::info!("server started");
            let shutdown = async move {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = interrupt.recv() => {}
                }
            };
            axum::serve(listener, router(AppState { store }))
                .with_graceful_shutdown(shutdown)
                .await
                .map_err(|_| Error::Code("server failed"))?;
            tracing::info!("server stopped");
            Ok(())
        }
        Command::Backup(path) => store.backup(&path).await,
        Command::Migrate | Command::CheckSettings => Ok(()),
    }
}
