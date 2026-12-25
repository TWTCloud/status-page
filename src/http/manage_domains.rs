//! Custom domains of a page. Without a target configured on the instance, the list is empty
//! and every other call answers that the resource does not exist.

use super::manage_pages::{no_store, ApiResult, Input, Problem, ReadAccess, WriteAccess};
use crate::page_domains::PageDomains;
use crate::store::pages::{DomainProblem, PageDomain};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{middleware, Json, Router};
use serde::{Deserialize, Serialize};

type Domains = State<Option<PageDomains>>;

pub(super) fn router(domains: Option<PageDomains>) -> Router {
    Router::new()
        .route("/api/v1/pages/{page}/domains", get(list).post(create))
        .route("/api/v1/pages/{page}/domains/{domain}", delete(erase))
        .route("/api/v1/pages/{page}/domains/{domain}/check", post(check))
        .layer(middleware::from_fn(no_store))
        .with_state(domains)
}

#[derive(Serialize)]
struct DomainList {
    /// The name customers point their `CNAME` to. Null: custom domains are off.
    target: Option<String>,
    items: Vec<DomainView>,
}

#[derive(Serialize)]
struct DomainView {
    id: i64,
    hostname: String,
    status: &'static str,
    problem: Option<DomainProblem>,
    cname_ok: Option<bool>,
    created_at: i64,
    checked_at: Option<i64>,
    activated_at: Option<i64>,
    records: [Record; 2],
}

#[derive(Serialize)]
struct Record {
    #[serde(rename = "type")]
    kind: &'static str,
    name: String,
    value: String,
}

fn view(domains: &PageDomains, domain: PageDomain) -> DomainView {
    let (name, value) = PageDomains::proof_record(&domain);
    DomainView {
        id: domain.id,
        status: if domain.active { "active" } else { "pending" },
        problem: domain.problem,
        cname_ok: domain.cname_ok,
        created_at: domain.created_at,
        checked_at: domain.checked_at,
        activated_at: domain.activated_at,
        records: [
            Record {
                kind: "TXT",
                name,
                value,
            },
            Record {
                kind: "CNAME",
                name: domain.hostname.clone(),
                value: domains.target().to_owned(),
            },
        ],
        hostname: domain.hostname,
    }
}

fn enabled(domains: Option<PageDomains>) -> ApiResult<PageDomains> {
    domains.ok_or(Problem::status(StatusCode::NOT_FOUND))
}

async fn list(
    ReadAccess(scope): ReadAccess,
    State(domains): Domains,
    Path(page): Path<i64>,
) -> ApiResult<Json<DomainList>> {
    let Some(domains) = domains else {
        return Ok(Json(DomainList {
            target: None,
            items: Vec::new(),
        }));
    };
    let items = domains.list(&scope, page).await?;
    Ok(Json(DomainList {
        target: Some(domains.target().to_owned()),
        items: items.into_iter().map(|domain| view(&domains, domain)).collect(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDomain {
    hostname: String,
}

async fn create(
    WriteAccess(scope, actor): WriteAccess,
    State(domains): Domains,
    Path(page): Path<i64>,
    Input(input): Input<NewDomain>,
) -> ApiResult<(StatusCode, Json<DomainView>)> {
    let domains = enabled(domains)?;
    let domain = domains.add(&scope, actor, page, &input.hostname).await?;
    Ok((StatusCode::CREATED, Json(view(&domains, domain))))
}

async fn check(
    WriteAccess(scope, _): WriteAccess,
    State(domains): Domains,
    Path((page, domain)): Path<(i64, i64)>,
) -> ApiResult<Json<DomainView>> {
    let domains = enabled(domains)?;
    let domain = domains.check(&scope, page, domain).await?;
    Ok(Json(view(&domains, domain)))
}

async fn erase(
    WriteAccess(scope, actor): WriteAccess,
    State(domains): Domains,
    Path((page, domain)): Path<(i64, i64)>,
) -> ApiResult<StatusCode> {
    enabled(domains)?.remove(&scope, actor, page, domain).await?;
    Ok(StatusCode::NO_CONTENT)
}
