use crate::agent::installation::Installation;
use crate::collector::{start_worker as start_collector, stopping};
use axum::extract::{Request, State};
use axum::response::Response;
use axum::serve::ListenerExt;
use axum::{Extension, Router};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tower::ServiceExt;
use twt_status::backup::BackupJob;
use twt_status::crypto::Key;
use twt_status::error::{Error, FieldError, Result};
use twt_status::http::admin::runtime::Runtime;
use twt_status::http::setup::session::{SetupSession, SetupTls, HTTPS_PORT};
use twt_status::http::setup::{CollectorSetupError, Wizard};
use twt_status::http::ProjectionHealth;
use twt_status::phase3::Phase3;
use twt_status::platform_control::{PlatformChange, PlatformControl};
use twt_status::platform_settings::{setup_available, PlatformSettings};
use twt_status::settings::SettingsSource;
use twt_status::store::Store;
use twt_status::updates::UpdateService;

pub async fn run(store: Store, key: Key, mut source: SettingsSource, shutdown: impl Future<Output = ()>) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(source.base().listen)
        .await
        .map_err(|_| Error::Code("cannot bind listener"))?;
    let persisted = PlatformSettings::load(&store, &key).await?;
    let local_https = !source.file_present();
    let onboarding = local_https && setup_available(&store).await?;
    if local_https && !onboarding && persisted.public_url.is_none() {
        source.use_legacy_origin();
    }
    let base = source.base();
    let tls_listener = if local_https {
        let address = SocketAddr::new(base.listen.ip(), HTTPS_PORT);
        Some(super::local_tls::bind(&base.data_dir, address).await?)
    } else {
        None
    };
    let backup = base
        .backup
        .as_ref()
        .map(|config| BackupJob::new(config, &base.data_dir, base.snapshot_bucket()).map(Arc::new))
        .transpose()?;
    let updates = UpdateService::new(store.clone(), base.data_dir.clone());
    let (control, mut changes) = PlatformControl::new(source, store.clone(), key.clone());
    let instance = Instance {
        control,
        store,
        key,
        backup,
        updates: updates.clone(),
    };
    let prepared = instance.prepare(&persisted).await?;
    let directory = &instance.control.source().base().data_dir;
    let (collector_tx, mut collector_rx) = mpsc::channel(1);
    let wizard = if onboarding {
        let wizard = Wizard::start(instance.control.clone(), instance.store.clone(), directory)?;
        let data = directory.clone();
        Some(wizard.with_collector_setup(move |server, code, locale| {
            let tx = collector_tx.clone();
            let data = data.clone();
            Box::pin(async move {
                let tls = crate::agent::client_tls().map_err(|_| CollectorSetupError::Connection)?;
                let installation =
                    Installation::pair(&data, &server, Some(code), Some(locale.code()), tls.clone()).await?;
                let (ready, activated) = oneshot::channel();
                tx.send((installation, tls, ready))
                    .await
                    .map_err(|_| CollectorSetupError::Storage)?;
                activated.await.map_err(|_| CollectorSetupError::Storage)
            })
        }))
    } else {
        SetupSession::clear_code(directory);
        None
    };
    if let Err(error) = prepared.runtime.start_checks().await {
        prepared.runtime.registry().stop_all().await;
        return Err(error);
    }
    let (active, requests) = watch::channel(prepared.app.clone());
    let mut running = Some(prepared.start(false));
    let mut collector = None;
    let (stop, requested) = watch::channel(false);
    let (backup_stop, backup_requested) = watch::channel(false);
    let update_requested = backup_requested.clone();
    let updates_worker = tokio::spawn(async move { updates.run_scheduled(update_requested).await });
    let backup_worker = instance.backup.clone().map(|job| {
        let store = instance.store.clone();
        let key = instance.key.clone();
        tokio::spawn(async move { job.run_scheduled(&store, &key, backup_requested).await })
    });
    let app = Router::new().fallback(dispatch).with_state(requests);
    let app = match wizard {
        Some(wizard) => wizard.guide(app.merge(wizard.routes())),
        None => app,
    };
    let mut servers = JoinSet::new();
    let http_app = app.clone();
    let http_stop = requested.clone();
    servers.spawn(async move {
        axum::serve(listener, http_app.into_make_service_with_connect_info::<SocketAddr>())
            .with_graceful_shutdown(stopping(http_stop))
            .await
    });
    if let Some(tls_listener) = tls_listener {
        let app = app.layer(Extension(SetupTls));
        let tls_stop = requested.clone();
        servers.spawn(async move {
            axum::serve(
                tls_listener.tap_io(|_| {}),
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(stopping(tls_stop))
            .await
        });
    }
    tokio::pin!(shutdown);
    tracing::info!("server started");
    let exit = loop {
        tokio::select! {
            _ = &mut shutdown => break None,
            result = servers.join_next() => break result,
            Some(change) = changes.recv(), if running.is_some() => {
                instance.apply(change, &active, running.as_mut().expect("server role")).await;
            }
            Some((installation, tls, ready)) = collector_rx.recv(), if running.is_some() => {
                let (routes, worker) = start_collector(installation, directory, tls, requested.clone());
                drop(active.send_replace(routes));
                collector = Some(worker);
                backup_stop.send_replace(true);
                let _ = ready.send(());
                if let Some(mut running) = running.take() {
                    running.stop().await;
                }
            }
        }
    };
    stop.send_replace(true);
    backup_stop.send_replace(true);
    drop(collector_rx);
    drop(changes);
    if let Some(mut running) = running {
        running.stop().await;
    }
    if let Some(worker) = collector {
        if worker.await.is_err() {
            tracing::warn!("collector worker failed");
        }
    }
    if let Some(worker) = backup_worker {
        if worker.await.is_err() {
            tracing::warn!("backup worker failed");
        }
    }
    if updates_worker.await.is_err() {
        tracing::warn!("update check worker failed");
    }
    let mut failed = exit.is_some_and(|result| !matches!(result, Ok(Ok(()))));
    while let Some(result) = servers.join_next().await {
        failed |= !matches!(result, Ok(Ok(())));
    }
    if failed {
        return Err(Error::Code("server failed"));
    }
    tracing::info!("server stopped");
    Ok(())
}

async fn dispatch(State(active): State<watch::Receiver<Router>>, request: Request) -> Response {
    let app = active.borrow().clone();
    match app.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

struct Instance {
    control: PlatformControl,
    store: Store,
    key: Key,
    backup: Option<Arc<BackupJob>>,
    updates: UpdateService,
}

impl Instance {
    async fn prepare(&self, candidate: &PlatformSettings) -> Result<Prepared> {
        let config = self.control.source().resolve(candidate)?;
        let phase3 = Arc::new(
            super::configure_phase3(self.store.clone(), &self.key, &config.settings)?.with_mail(config.smtp.clone()),
        );
        let (stop, requested) = watch::channel(false);
        let runtime = Runtime::new_with_auth(
            self.store.clone(),
            self.key.clone(),
            &config.settings,
            config.smtp,
            &config.auth,
        )
        .await?
        .with_public_url_source(config.sources.public_url)
        .with_shutdown(requested)
        .with_updates(self.updates.clone())
        .with_platform_control(self.control.clone());
        let app = runtime.router_with_phase3(&phase3)?.layer(Extension(ProjectionHealth {
            phase3: phase3.clone(),
            backup: self.backup.clone(),
        }));
        Ok(Prepared {
            app,
            runtime,
            phase3,
            stop,
        })
    }

    async fn apply(&self, mut change: PlatformChange, active: &watch::Sender<Router>, running: &mut Running) {
        let result = async {
            let current = self.control.current().await?;
            let sources = self.control.source().resolve(&current)?.sources;
            let candidate = &change.candidate;
            let locked_changes = [
                (
                    "public_url",
                    sources.public_url,
                    current.public_url != candidate.public_url,
                ),
                (
                    "trusted_proxies",
                    sources.trusted_proxies,
                    current.trusted_proxies != candidate.trusted_proxies,
                ),
                ("smtp", sources.smtp, current.smtp != candidate.smtp),
                ("oidc", sources.oidc, current.oidc != candidate.oidc),
                (
                    "telegram_api",
                    sources.telegram_api,
                    current.telegram_api != candidate.telegram_api,
                ),
            ];
            let fields = locked_changes
                .into_iter()
                .filter(|(_, source, changed)| source.is_locked() && *changed)
                .map(|(field, _, _)| FieldError {
                    field,
                    code: "read_only",
                })
                .collect::<Vec<_>>();
            if !fields.is_empty() {
                return Err(Error::Validation(fields));
            }
            // Validate and construct every consumer before committing the new configuration.
            let next = self.prepare(candidate).await?;
            change.commit(&self.store, &self.key).await?;
            running.stop().await;
            drop(active.send_replace(next.app.clone()));
            *running = next.start(true);
            Ok(())
        }
        .await;
        let _ = change.reply.send(result);
    }
}

struct Prepared {
    app: Router,
    runtime: Runtime,
    phase3: Arc<Phase3>,
    stop: watch::Sender<bool>,
}

impl Prepared {
    fn start(self, reconcile: bool) -> Running {
        let worker_stop = self.stop.subscribe();
        let phase3_stop = worker_stop.clone();
        let targets = self.runtime.targets().clone();
        let registry = self.runtime.registry().clone();
        let task = tokio::spawn(async move {
            if reconcile {
                // A failed refresh (for example during a busy SQLite write) is retried.
                tokio::select! {
                    _ = stopping(worker_stop.clone()) => {}
                    _ = async {
                        while let Err(error) = self.runtime.start_checks().await {
                            tracing::warn!(%error, "cannot refresh checks after settings change");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    } => {}
                }
            }
            tokio::join!(
                self.runtime.run_workers(worker_stop),
                self.phase3.run(phase3_stop, targets)
            );
            registry.stop_all().await;
        });
        Running { stop: self.stop, task }
    }
}

struct Running {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn stop(&mut self) {
        self.stop.send_replace(true);
        if (&mut self.task).await.is_err() {
            tracing::warn!("background workers failed");
        }
    }
}
