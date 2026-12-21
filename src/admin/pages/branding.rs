use super::{scoped_page, AdminState, ApiProblem, Editor, Error, Screen, StatusActor, StatusForm};
use crate::http::admin::status_admin::resource_problem;
use crate::store::pages::{BrandingImage, BrandingKind};
use axum::extract::{multipart::MultipartError, DefaultBodyLimit, Multipart, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use std::collections::BTreeMap;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/app/o/{slug}/pages/{page}/branding/{kind}",
            post(upload_branding).layer(DefaultBodyLimit::max(BrandingKind::Logo.byte_limit() + 16 * 1024)),
        )
        .route(
            "/app/o/{slug}/pages/{page}/branding/{kind}/remove",
            post(remove_branding),
        )
        .route(
            "/app/o/{slug}/pages/{page}/branding/{kind}/{hash}",
            get(preview_branding),
        )
}

#[derive(Deserialize)]
struct BrandingAction {
    page: String,
    kind: BrandingKind,
}

#[derive(Deserialize)]
struct BrandingPreview {
    page: String,
    kind: BrandingKind,
    hash: String,
}

async fn upload_branding(
    State(state): State<AdminState>,
    Path(path): Path<BrandingAction>,
    request: Request,
) -> Result<Response, ApiProblem> {
    let (actor, mut form) = StatusActor::from_multipart(request, &state).await?;
    let screen = Screen::new(&state, &actor)?;
    let repo = &screen.repos.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let audit = actor.page_audit_actor()?;
    let bytes = match uploaded_file(&mut form, path.kind).await {
        Ok(bytes) => bytes,
        Err(error) => return screen.form_error(Editor::existing(&page), error),
    };
    let kind = path.kind;
    let image = tokio::task::spawn_blocking(move || BrandingImage::validate(kind, bytes))
        .await
        .map_err(|_| ApiProblem::internal())?;
    let image = match image {
        Ok(image) => image,
        Err(error) => return screen.form_error(Editor::existing(&page), error),
    };
    repo.set_branding(&actor.scope(), audit, page.id, kind, Some(image))
        .await
        .map_err(resource_problem)?;
    Ok(redirect(&screen, page.id, "image_saved"))
}

async fn uploaded_file(form: &mut Multipart, kind: BrandingKind) -> Result<Vec<u8>, Error> {
    let multipart_error = |error: MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            kind.invalid("too_large")
        } else {
            kind.invalid("image_format")
        }
    };
    let mut field = form
        .next_field()
        .await
        .map_err(multipart_error)?
        .filter(|field| field.name() == Some("image"))
        .ok_or_else(|| kind.invalid("image_format"))?;
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        if chunk.len() > kind.byte_limit() - bytes.len() {
            return Err(kind.invalid("too_large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    drop(field);
    if form.next_field().await.map_err(multipart_error)?.is_some() {
        return Err(kind.invalid("image_format"));
    }
    Ok(bytes)
}

async fn remove_branding(
    State(state): State<AdminState>,
    Path(path): Path<BrandingAction>,
    StatusForm { actor, form: _ }: StatusForm<BTreeMap<String, String>>,
) -> Result<Response, ApiProblem> {
    let screen = Screen::new(&state, &actor)?;
    let repo = &screen.repos.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let audit = actor.page_audit_actor()?;
    repo.set_branding(&actor.scope(), audit, page.id, path.kind, None)
        .await
        .map_err(resource_problem)?;
    Ok(redirect(&screen, page.id, "image_removed"))
}

async fn preview_branding(
    State(state): State<AdminState>,
    Path(path): Path<BrandingPreview>,
    actor: StatusActor,
) -> Result<Response, ApiProblem> {
    let repo = &state.status_admin()?.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let (content_type, bytes) = repo
        .branding(&actor.scope(), page.id, path.kind, path.hash)
        .await
        .map_err(resource_problem)?;
    Ok(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

fn redirect(screen: &Screen<'_>, page: i64, notice: &str) -> Response {
    Redirect::to(&format!("{}?notice={notice}#page-appearance", screen.edit_path(page))).into_response()
}
