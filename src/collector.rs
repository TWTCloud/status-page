use crate::agent::{client_tls, installation::Installation};
use axum::serve::ListenerExt;
use axum::{Extension, Router};
use status_page::crypto::Secret;
use status_page::error::{Error, Result};
use status_page::http::admin::Locale;
use status_page::http::setup::session::SetupTls;
use status_page::http::setup::{collector_status_routes, CollectorSetupError, Contact};
use status_page::settings::Settings;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub const HTTPS_PORT: u16 = 8788;
pub const PAIRING_CODE_ENV: &str = "STATUS_PAGE_AGENT_PAIRING_CODE";

pub async fn pair_command(directory: &Path, server: &str, shutdown: impl Future<Output = ()>) -> Result<()> {
    let settings = Settings {
        data_dir: directory.to_owned(),
        ..Settings::default()
    };
    let _database_guard = status_page::backup::lock_database(directory)?;
    let _role_guard = crate::agent::installation::lock(directory)?;
    let tls = client_tls()?;
    let code = std::env::var(PAIRING_CODE_ENV).ok().map(Secret::new);
    let installed = Installation::pair(directory, server, code, None, tls.clone()).await;
    serve(&settings, installed, tls, shutdown).await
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
