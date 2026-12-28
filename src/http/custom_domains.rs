//! Sorts requests by host before any route: a customer domain reaches the public pages only.

use super::public_pages;
use crate::error::Error;
use crate::page_domains::{hostname, CustomDomains};
use crate::public_json::{page_error, request_host};
use crate::store::pages::ServedDomains;
use crate::store::Store;
use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{StatusCode, Uri};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde::Deserialize;
use std::net::IpAddr;
use std::sync::Arc;
use tower::ServiceExt;

/// Asked by the reverse proxy before it obtains a certificate for a name.
const ALLOWED_PATH: &str = "/custom-domains/allowed";

struct Hosts {
    store: Store,
    custom: CustomDomains,
    instance: Router,
    pages: Router,
}

/// The whole service behind the host sorting. Without custom domains, `instance` as it is.
pub(super) fn sort_by_host(instance: Router, store: Store, phase3: &crate::phase3::Phase3) -> Router {
    let Some(domains) = &phase3.domains else {
        return instance;
    };
    let question = Router::new()
        .route(ALLOWED_PATH, get(allowed))
        .with_state(store.clone());
    let pages = public_pages::router(
        phase3.public.clone(),
        phase3.subscribers(),
        phase3.ingress.clone(),
        None,
    )
    .fallback(unknown);
    Router::new().fallback(dispatch).with_state(Arc::new(Hosts {
        store,
        custom: domains.custom().clone(),
        instance: instance.merge(question),
        pages,
    }))
}

async fn dispatch(State(hosts): State<Arc<Hosts>>, request: Request) -> Response {
    let Some(host) = request_host(&request)
        .ok()
        .and_then(|authority| authority.parse::<Authority>().ok())
        .map(|authority| authority.host().to_ascii_lowercase())
    else {
        return unknown().await;
    };
    let relayed = ["x-forwarded-for", "forwarded"]
        .iter()
        .any(|name| request.headers().contains_key(*name));
    let app = if is_instance(&hosts.custom, &host, relayed) {
        &hosts.instance
    } else {
        match ServedDomains::contains(&hosts.store, host).await {
            Ok(true) => &hosts.pages,
            Ok(false) => return unknown().await,
            Err(error) => return page_error(error),
        }
    };
    match app.clone().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// Addresses and single-label names cannot be claimed: the local network, containers and the
/// health check keep using them. A proxy cannot: whoever it relays chooses the host, and would
/// avoid what the proxy asks for on the name of the instance.
fn is_instance(custom: &CustomDomains, host: &str, relayed: bool) -> bool {
    let local = || !host.contains('.') || host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok();
    custom.owns(host) || (!relayed && local())
}

async fn unknown() -> Response {
    page_error(Error::NotFound)
}

#[derive(Deserialize)]
struct Question {
    domain: String,
}

fn question(uri: &Uri) -> Option<Question> {
    serde_urlencoded::from_str(uri.query()?).ok()
}

async fn allowed(State(store): State<Store>, uri: Uri) -> StatusCode {
    let Some(name) = question(&uri).and_then(|question| hostname(&question.domain)) else {
        return StatusCode::NOT_FOUND;
    };
    match ServedDomains::contains(&store, name).await {
        Ok(true) => StatusCode::OK,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page_domains::SystemDns;

    #[test]
    fn only_names_nobody_can_claim_reach_the_instance() {
        let own = "https://app.example.com:8443".parse().unwrap();
        let custom = CustomDomains::new("pages.example.com", [&own], Arc::new(SystemDns)).unwrap();
        for host in [
            "app.example.com",
            "localhost",
            "twt-status",
            "192.0.2.1",
            "[2001:db8::1]",
            "[::1]",
        ] {
            assert!(is_instance(&custom, host, false), "{host}");
            assert_eq!(is_instance(&custom, host, true), host == "app.example.com", "{host}");
        }
        for host in [
            "pages.example.com",
            "status.example.net",
            "x.app.example.com",
            "app.example.com.",
            "localhost.",
        ] {
            assert!(!is_instance(&custom, host, false), "{host}");
        }
    }
}
