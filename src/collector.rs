use crate::agent::{client_tls, installation::Installation};
use axum::serve::ListenerExt;
use axum::{Extension, Router};
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use tokio::sync::watch;
use tokio::task::JoinSet;
use twt_status::crypto::Secret;
use twt_status::error::{Error, Result};
use twt_status::http::admin::Locale;
use twt_status::http::setup::session::{SetupTls, HTTPS_PORT};
use twt_status::http::setup::{collector_status_routes, CollectorSetupError, Contact};
use twt_status::settings::Settings;

pub const PAIRING_CODE_ENV: &str = "TWT_STATUS_AGENT_PAIRING_CODE";

/// Serve a collector: pair it first when a server is named, else resume its pairing.
pub async fn agent_command(
    directory: &Path,
    server: Option<&str>,
    listen: Option<SocketAddr>,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let mut settings = Settings {
        data_dir: directory.to_owned(),
        ..Settings::default()
    };
    if let Some(listen) = listen {
        settings.listen = listen;
    }
    let _database_guard = twt_status::backup::lock_database(directory)?;
    let _role_guard = crate::agent::installation::lock(directory)?;
    let tls = client_tls()?;
    let installed = match server {
        Some(server) => Installation::pair(directory, server, pairing_code(), None, tls.clone()).await,
        None => Ok(Installation::resume(directory, true, client_tls)
            .await?
            .ok_or(Error::Code("this collector is not paired yet"))?),
    };
    serve(&settings, installed, tls, shutdown).await
}

/// Pair a collector and stop there, for the service that will run it.
pub async fn pair_only(directory: &Path, server: &str) -> Result<()> {
    let _database_guard = twt_status::backup::lock_database(directory)?;
    let _role_guard = crate::agent::installation::lock(directory)?;
    let installed = Installation::pair(directory, server, pairing_code(), None, client_tls()?)
        .await
        .map_err(|error| Error::Code(error.message()))?;
    println!("Paired with {}", installed.server());
    Ok(())
}

fn pairing_code() -> Option<Secret> {
    twt_status::former_name::var(PAIRING_CODE_ENV).ok().map(Secret::new)
}

pub fn start_worker(
    installation: Installation,
    directory: &Path,
    tls: rustls::ClientConfig,
    stop: watch::Receiver<bool>,
) -> (Router, tokio::task::JoinHandle<()>) {
    let contact = Contact::default();
    let routes = collector_status_routes(
        Some(installation.server().to_owned()),
        installation.locale().map(Locale::from_language_tag),
        contact.clone(),
        None,
    );
    let directory = directory.to_owned();
    let worker = tokio::spawn(async move {
        if let Err(error) = installation.run(&directory, tls, contact, stopping(stop)).await {
            tracing::warn!(%error, "collector stopped");
        }
    });
    (routes, worker)
}

pub async fn serve(
    settings: &Settings,
    installed: std::result::Result<Installation, CollectorSetupError>,
    tls: rustls::ClientConfig,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(settings.listen)
        .await
        .map_err(|_| Error::Code("cannot bind collector health listener"))?;
    let tls_address = SocketAddr::new(settings.listen.ip(), HTTPS_PORT);
    let tls_listener = crate::local_tls::bind(&settings.data_dir, tls_address).await?;
    let (stop, requested) = watch::channel(false);
    let (routes, worker) = match installed {
        Ok(installation) => {
            let (routes, worker) = start_worker(installation, &settings.data_dir, tls, requested.clone());
            (routes, Some(worker))
        }
        Err(error) => {
            tracing::warn!(reason = error.message(), "collector could not pair");
            (
                collector_status_routes(None, None, Contact::default(), Some(error)),
                None,
            )
        }
    };
    let mut listeners = JoinSet::new();
    let http_stop = requested.clone();
    let http = routes.clone();
    listeners.spawn(async move {
        axum::serve(listener, http)
            .with_graceful_shutdown(stopping(http_stop))
            .await
    });
    listeners.spawn(async move {
        axum::serve(tls_listener.tap_io(|_| {}), routes.layer(Extension(SetupTls)))
            .with_graceful_shutdown(stopping(requested))
            .await
    });
    let exit = tokio::select! {
        _ = shutdown => None,
        exit = listeners.join_next() => exit,
    };
    stop.send_replace(true);
    let mut failed = exit.is_some_and(|result| !matches!(result, Ok(Ok(()))));
    while let Some(result) = listeners.join_next().await {
        failed |= !matches!(result, Ok(Ok(())));
    }
    if let Some(worker) = worker {
        failed |= worker.await.is_err();
    }
    if failed {
        return Err(Error::Code("collector listener failed"));
    }
    Ok(())
}

pub async fn stopping(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}
