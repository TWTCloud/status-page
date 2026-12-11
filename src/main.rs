use status_page::config::Config;
use status_page::db::{Pg, Store};
use status_page::error::{fail, Result};
use status_page::{clock, files, probe, run, serve, source};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: status-page <check-config|collect-once|health|serve> \
[--config PATH] [--health-file PATH] [--credential-file PATH]";

struct Args {
    command: String,
    config: PathBuf,
    health_file: PathBuf,
    credential_file: Option<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut items = std::env::args().skip(1);
    let mut args = Args {
        command: items.next().unwrap_or_default(),
        config: PathBuf::from("/etc/status-page/config.json"),
        health_file: PathBuf::from("/var/lib/status-page/health.json"),
        credential_file: None,
    };
    while let Some(flag) = items.next() {
        match (flag.as_str(), items.next().map(PathBuf::from)) {
            ("--config", Some(v)) => args.config = v,
            ("--health-file", Some(v)) => args.health_file = v,
            ("--credential-file", Some(v)) => args.credential_file = Some(v),
            _ => return fail("invalid arguments"),
        }
    }
    Ok(args)
}

fn credential(args: &Args) -> Result<PathBuf> {
    if let Some(path) = &args.credential_file {
        return Ok(path.clone());
    }
    // systemd LoadCredential= exposes a private copy of the file here.
    match std::env::var_os("CREDENTIALS_DIRECTORY") {
        Some(dir) => Ok(PathBuf::from(dir).join("db-uri")),
        None => fail("private credential file required"),
    }
}

fn execute(args: Args) -> Result<ExitCode> {
    match args.command.as_str() {
        "health" => {
            let result = run::readiness(&args.health_file, clock::now());
            println!("{}", serde_json::to_string(&result).unwrap_or_default());
            Ok(if result.ready {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "check-config" => {
            let config = source::load_file(&args.config)?;
            println!(
                "{{\"valid\":true,\"enabled\":{},\"tenants\":{}}}",
                config.enabled,
                config.tenants.len()
            );
            Ok(ExitCode::SUCCESS)
        }
        "serve" => {
            serve::serve(&source::load_file(&args.config)?)?;
            Ok(ExitCode::SUCCESS)
        }
        "collect-once" => {
            let config = source::load_file(&args.config)?;
            if !config.enabled {
                return fail("collection disabled");
            }
            let uri = credential(&args)?;
            let connect = |c: &Config| Pg::connect(c, &uri).map(|pg| Box::new(pg) as Box<dyn Store>);
            let deps = run::Deps {
                probe: &probe::collect,
                connect: &connect,
            };
            let health = run::collect_once(&config, clock::now(), deps)?;
            println!(
                "status-page: published; {} spool entries flushed, {} pending",
                health.flushed,
                health.spool_files.unwrap_or_default()
            );
            Ok(ExitCode::SUCCESS)
        }
        _ => {
            eprintln!("{USAGE}");
            Ok(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    files::set_umask(0o077);
    match parse_args().and_then(execute) {
        Ok(code) => code,
        Err(error) => {
            // A fixed code only: library messages may contain URIs or hosts.
            eprintln!("status-page: {error}");
            ExitCode::FAILURE
        }
    }
}
