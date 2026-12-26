//! Organisation-scoped browser routes for status pages.

mod branding;
mod form;
mod view;

use super::status_admin::{paths, resource_problem, StatusActor, StatusForm};
use super::{AdminState, ApiProblem};
use crate::error::Error;
use crate::http::admin::{embedded_asset, OpenApiOperation, Permission};
use crate::store::pages::{Page, PageRepo};
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use std::collections::BTreeMap;

use form::Fields;
use view::{Editor, Notice, Screen};

pub fn openapi() -> Vec<OpenApiOperation> {
    branding::openapi()
}

pub fn routes() -> Router<AdminState> {
    let router = Router::new()
        .route(paths::PAGES, get(list))
        .route("/app/o/{slug}/pages/new", get(new).post(save_new))
        .route(paths::PAGE_EDIT, get(edit).post(save_edit))
        .merge(branding::routes())
        .route(
            "/assets/admin/pages.css",
            get(|| async { embedded_asset("text/css; charset=utf-8", include_bytes!("../../../assets/admin/pages.css")) }),
        )
        .route(
            "/assets/admin/pages.js",
            get(|| async {
                embedded_asset("text/javascript; charset=utf-8", include_bytes!("../../../assets/admin/pages.js"))
            }),
        );
    [
        ("/app/o/{slug}/pages/{page}/publish", Action::Publish),
        ("/app/o/{slug}/pages/{page}/unpublish", Action::Unpublish),
        ("/app/o/{slug}/pages/{page}/delete", Action::Delete),
    ]
    .into_iter()
    .fold(router, |router, (path, action)| {
        router.route(path, post(move |state, path, form| change_lifecycle(state, path, form, action)))
    })
}

#[derive(Deserialize)]
struct PagePath {
    page: String,
}

#[derive(Clone, Copy)]
enum Action {
    Publish,
    Unpublish,
    Delete,
}

#[derive(Deserialize)]
struct Feedback {
    notice: Option<Notice>,
}

fn feedback(query: Option<&str>) -> Option<Notice> {
    serde_urlencoded::from_str::<Feedback>(query?).ok()?.notice
}

async fn scoped_page(repo: &PageRepo, actor: &StatusActor, id: &str) -> Result<Page, ApiProblem> {
    let id = id.parse().map_err(|_| ApiProblem::not_found())?;
    repo.get(&actor.scope(), id).await.map_err(resource_problem)
}

async fn list(
    State(state): State<AdminState>,
    actor: StatusActor,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    screen.list(feedback(query.as_deref())).await
}

async fn new(State(state): State<AdminState>, actor: StatusActor) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    actor.actor().require(Permission::ManagePages)?;
    screen.editor(Editor::new(Fields::new(screen.locale)), StatusCode::OK)
}

async fn edit(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(path): Path<PagePath>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let page = scoped_page(&screen.repos.pages, &actor, &path.page).await?;
    let mut editor = Editor::existing(&page);
    editor.notice = feedback(query.as_deref());
    screen.editor(editor, StatusCode::OK)
}

async fn save_new(
    State(state): State<AdminState>,
    StatusForm { actor, form }: StatusForm<Fields>,
) -> Result<Response, ApiProblem> {
    save(&state, &actor, None, form).await
}

async fn save_edit(
    State(state): State<AdminState>,
    Path(path): Path<PagePath>,
    StatusForm { actor, form }: StatusForm<Fields>,
) -> Result<Response, ApiProblem> {
    let page = scoped_page(&state.status_admin()?.pages, &actor, &path.page).await?;
    save(&state, &actor, Some(&page), form).await
}

async fn save(
    state: &AdminState,
    actor: &StatusActor,
    page: Option<&Page>,
    mut form: Fields,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(state, actor)?;
    let audit = actor.page_audit_actor()?;
    let focus = form.change_links();
    let mut editor = Editor::with_fields(page, form);
    if let Some(focus) = focus {
        editor.focus = Some(focus);
        return screen.editor(editor, StatusCode::OK);
    }
    let fields = match editor.fields.page_fields() {
        Ok(fields) => fields,
        Err(error) => return screen.form_error(editor, error),
    };
    let repo = &screen.repos.pages;
    let scope = actor.scope();
    let (result, notice) = match page {
        Some(page) => (repo.update_settings(&scope, audit, page.id, fields).await, "saved"),
        None => (repo.create(&scope, audit, fields).await, "created"),
    };
    match result {
        Ok(page) => Ok(redirect(&screen.edit_path(page.id), notice)),
        Err(error @ Error::Validation(_)) => {
            let current = match page {
                Some(page) => Some(repo.get(&scope, page.id).await.map_err(resource_problem)?),
                None => None,
            };
            screen.form_error(Editor::with_fields(current.as_ref(), editor.fields), error)
        }
        Err(error) => Err(resource_problem(error)),
    }
}

async fn change_lifecycle(
    State(state): State<AdminState>,
    Path(path): Path<PagePath>,
    StatusForm { actor, form: _ }: StatusForm<BTreeMap<String, String>>,
    action: Action,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let repo = &screen.repos.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let scope = actor.scope();
    let audit = actor.page_audit_actor()?;
    let (result, notice) = match action {
        Action::Publish => (repo.publish(&scope, audit, page.id).await, "published"),
        Action::Unpublish => (repo.unpublish(&scope, audit, page.id).await, "unpublished"),
        Action::Delete => {
            repo.delete(&scope, audit, page.id).await.map_err(resource_problem)?;
            return Ok(redirect(&screen.root, "deleted"));
        }
    };
    match result {
        Ok(page) => Ok(redirect(&screen.edit_path(page.id), notice)),
        Err(error @ Error::Validation(_)) => {
            let current = repo.get(&scope, page.id).await.map_err(resource_problem)?;
            screen.form_error(Editor::existing(&current), error)
        }
        Err(error) => Err(resource_problem(error)),
    }
}

fn redirect(path: &str, notice: &str) -> Response {
    Redirect::to(&format!("{path}?notice={notice}")).into_response()
}
