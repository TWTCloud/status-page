//! Browser publication of announcements attached to scheduled maintenance.

mod api;
mod compose;
mod view;

pub use api::openapi;
use super::status_admin::{paths, resource_problem, StatusActor, StatusForm};
use super::AdminState;
use crate::error::Error;
use crate::http::admin::{embedded_asset, ApiProblem, Permission};
use crate::store::incidents::{Announcement, Command};
use axum::extract::{OriginalUri, Path, State};
use axum::http::Uri;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use compose::{field, Composer, Form, Selection};
use rusqlite::params;
use serde::{de::DeserializeOwned, Deserialize};

const HISTORY: &str = "/app/o/{slug}/maintenances/{id}/announcements/history";
const DETAIL: &str = "/app/o/{slug}/maintenances/{id}/announcements/{announcement}";
const PREVIEW: &str = "/app/o/{slug}/maintenances/{id}/announcements/preview";
const PUBLISH: &str = "/app/o/{slug}/maintenances/{id}/announcements/publish";
const EDIT_PREVIEW: &str = "/app/o/{slug}/maintenances/{id}/announcements/{announcement}/preview";
const EDIT_PUBLISH: &str = "/app/o/{slug}/maintenances/{id}/announcements/{announcement}/publish";
const WITHDRAW: &str = "/app/o/{slug}/maintenances/{id}/announcements/{announcement}/withdraw";

type Result<T> = std::result::Result<T, ApiProblem>;
type Post = StatusForm<Vec<(String, String)>>;

pub fn routes() -> Router<AdminState> {
    Router::new()
        .merge(api::routes())
        .route(paths::MAINTENANCE_ANNOUNCEMENTS, get(edit))
        .route(HISTORY, get(history))
        .route(DETAIL, get(edit))
        .route(PREVIEW, post(preview))
        .route(EDIT_PREVIEW, post(preview))
        .route(PUBLISH, post(publish))
        .route(EDIT_PUBLISH, post(publish))
        .route(WITHDRAW, post(withdraw))
        .route("/assets/admin/maintenance_announcements.css", get(stylesheet))
}

async fn stylesheet() -> Response {
    embedded_asset(
        "text/css; charset=utf-8",
        include_bytes!("../../../assets/admin/maintenance_announcements.css"),
    )
}

#[derive(Deserialize)]
struct Ids {
    id: String,
    announcement: Option<String>,
}

fn resource_id(raw: &str) -> Result<i64> {
    raw.parse::<i64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(ApiProblem::not_found)
}

fn query<T: DeserializeOwned>(uri: &Uri) -> Result<T> {
    serde_urlencoded::from_str(uri.query().unwrap_or_default()).map_err(|_| ApiProblem::bad_request("invalid_query"))
}

async fn existing(state: &AdminState, actor: &StatusActor, ids: &Ids, rule: i64) -> Result<Option<Announcement>> {
    let Some(id) = &ids.announcement else { return Ok(None) };
    state
        .status_admin()?
        .incidents
        .announcement(
            &actor.scope(),
            &actor.incident_actor().authority,
            rule,
            resource_id(id)?,
        )
        .await
        .map(Some)
        .map_err(resource_problem)
}

async fn edit(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(ids): Path<Ids>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response> {
    let rule = resource_id(&ids.id)?;
    let notice = existing(&state, &actor, &ids, rule).await?;
    let composer = Composer::open(&state, &actor, rule, notice, query::<Selection>(&uri)?).await?;
    view::editor(&state, &actor, composer, view::Feedback::None)
}

async fn history(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(ids): Path<Ids>,
    OriginalUri(uri): OriginalUri,
) -> Result<Response> {
    view::history(&state, &actor, resource_id(&ids.id)?, query(&uri)?).await
}

async fn preview(State(state): State<AdminState>, Path(ids): Path<Ids>, post: Post) -> Result<Response> {
    review_or_publish(&state, ids, post, false).await
}

async fn publish(State(state): State<AdminState>, Path(ids): Path<Ids>, post: Post) -> Result<Response> {
    review_or_publish(&state, ids, post, true).await
}

async fn review_or_publish(state: &AdminState, ids: Ids, post: Post, publish: bool) -> Result<Response> {
    let StatusForm { actor, form } = post;
    let rule = resource_id(&ids.id)?;
    let notice = existing(state, &actor, &ids, rule).await?;
    let input = Form::parse(&form)?;
    let composer = Composer::submitted(state, &actor, rule, notice, input).await?;
    actor.actor().require(Permission::ManageIncidents)?;
    let review = match composer.review(state, &actor).await? {
        Ok(review) => review,
        Err(error) => return view::editor(state, &actor, composer, view::Feedback::Invalid(error)),
    };
    if !publish {
        let token = review.seal(state, &actor)?;
        return view::editor(state, &actor, composer, view::Feedback::Review(review.text, token));
    }
    let Some(key) = review.confirmed_key(state, &actor, field(&form, "review")?)? else {
        return view::editor(
            state,
            &actor,
            composer,
            view::Feedback::Invalid(compose::Invalid::ReviewChanged),
        );
    };
    let result = state
        .status_admin()?
        .incidents
        .execute(
            &actor.scope(),
            &actor.incident_actor(),
            review.command,
            Some(&key),
            state.now(),
        )
        .await;
    let id = match result {
        Ok(result) => result["id"].as_i64().ok_or_else(ApiProblem::internal)?,
        Err(Error::Validation(_)) => {
            return view::editor(
                state,
                &actor,
                composer,
                view::Feedback::Invalid(compose::Invalid::Command),
            );
        }
        Err(error) => return Err(resource_problem(error)),
    };
    let base = paths::maintenance_announcements(&actor.actor().organisation().slug, rule);
    Ok(Redirect::to(&format!("{base}/{id}?published=true")).into_response())
}

async fn withdraw(
    State(state): State<AdminState>,
    Path(ids): Path<Ids>,
    StatusForm { actor, form }: Post,
) -> Result<Response> {
    let rule = resource_id(&ids.id)?;
    let id = resource_id(ids.announcement.as_deref().ok_or_else(ApiProblem::not_found)?)?;
    let scope = actor.scope();
    let repo = &state.status_admin()?.incidents;
    // Include withdrawn rows for a retry of the same keyed command. The repo
    // distinguishes a replay from a new attempt to withdraw the same row.
    state
        .store
        .read(move |conn| {
            if !conn
                .prepare(
                    "SELECT 1 FROM maintenance_announcement a
                     JOIN maintenance m ON m.org_id = a.org_id AND m.id = a.maintenance_id
                     WHERE a.org_id = ?1 AND a.maintenance_id = ?2 AND a.id = ?3",
                )?
                .exists(params![scope.org_id, rule, id])?
            {
                return Err(Error::NotFound);
            }
            Ok(())
        })
        .await
        .map_err(resource_problem)?;
    actor.actor().require(Permission::ManageIncidents)?;
    let key = field(&form, "request_key")?.ok_or_else(|| ApiProblem::bad_request("invalid_form"))?;
    repo.execute(
        &scope,
        &actor.incident_actor(),
        Command::Withdraw(rule, id),
        Some(key),
        state.now(),
    )
    .await
    .map_err(resource_problem)?;
    let base = paths::maintenance_announcements(&actor.actor().organisation().slug, rule);
    Ok(Redirect::to(&format!("{base}/history?withdrawn=true")).into_response())
}
