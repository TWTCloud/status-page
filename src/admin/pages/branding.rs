use super::{scoped_page, AdminState, ApiProblem, Editor, Error, PagePath, Screen, StatusActor, StatusForm};
use crate::http::admin::status_admin::{resource_problem, StatusSession};
use crate::http::admin::OpenApiOperation;
use crate::store::pages::{is_asset_path, BrandingImage, BrandingKind, Page};
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{multipart::MultipartError, DefaultBodyLimit, Multipart, Path, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use tokio::sync::Semaphore;

const IMAGES: &str = "/api/v1/pages/{page}/branding";
const IMAGE: &str = "/api/v1/pages/{page}/branding/{kind}";
// Bound decoder memory and CPU across the form and API, including when a client disconnects.
static IMAGE_VALIDATORS: Semaphore = Semaphore::const_new(2);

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
        .route(IMAGES, get(read_branding))
        // The body is the image itself, so the CSRF proof travels in its header.
        .route(
            IMAGE,
            put(replace_branding)
                .layer(DefaultBodyLimit::max(BrandingKind::Logo.byte_limit()))
                .delete(delete_branding),
        )
}

pub(super) fn openapi() -> Vec<OpenApiOperation> {
    [
        (Method::GET, IMAGES, "readPageImages", "Read the images of a status page", "200"),
        (Method::PUT, IMAGE, "uploadPageImage", "Replace the logo or favicon of a status page", "204"),
        (Method::DELETE, IMAGE, "deletePageImage", "Remove the logo or favicon of a status page", "204"),
    ]
    .into_iter()
    .map(|(method, path, operation_id, summary, status)| {
        let mut parameters = vec![
            json!({"$ref": "#/components/parameters/Organisation"}),
            json!({"name": "page", "in": "path", "required": true, "schema": {"type": "integer", "minimum": 1}}),
        ];
        if path == IMAGE {
            parameters.push(
                json!({"name": "kind", "in": "path", "required": true, "schema": {"enum": ["logo", "favicon"]}}),
            );
        }
        if method != Method::GET {
            parameters.push(json!({"$ref": "#/components/parameters/CsrfToken"}));
        }
        let mut operation = json!({
            "operationId": operation_id, "summary": format!("{summary} (browser session only)"),
            "tags": ["Status pages"], "parameters": parameters,
            "responses": {
                (status): {"description": "Success"},
                "401": {"description": "Authentication required"},
                "403": {"description": "Not a browser session, or insufficient permission"},
                "404": {"description": "Page unavailable in the selected organisation"},
                "422": {"description": "PNG, JPEG or WebP only, within 2048 px; 512 KiB for a logo, 128 KiB for a favicon"}
            }
        });
        if method == Method::PUT {
            let image = json!({"schema": {"type": "string", "format": "binary"}});
            operation["requestBody"] = json!({
                "required": true,
                "content": {"image/png": image, "image/jpeg": image, "image/webp": image}
            });
            operation["responses"]["503"] = json!({"description": "Image validation is busy. Retry the upload."});
        }
        OpenApiOperation { method, path, operation }
    })
    .collect()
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
    let image = match validated(&IMAGE_VALIDATORS, path.kind, bytes).await? {
        Ok(image) => image,
        Err(error) => return screen.form_error(Editor::existing(&page), error),
    };
    repo.set_branding(&actor.scope(), audit, page.id, path.kind, Some(image))
        .await
        .map_err(resource_problem)?;
    Ok(redirect(&screen, page.id, "image_saved"))
}

/// Decoding an image is CPU work: it runs off the request's thread.
async fn validated(
    validators: &'static Semaphore,
    kind: BrandingKind,
    bytes: Vec<u8>,
) -> Result<Result<BrandingImage, Error>, ApiProblem> {
    let slot = validators.try_acquire().map_err(|_| ApiProblem::unavailable())?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        BrandingImage::validate(kind, bytes)
    })
    .await
    .map_err(|_| ApiProblem::internal())
}

/// Where an administrator's browser finds the image a page shows, if it shows one.
pub(super) fn image_url(page: &Page, kind: BrandingKind, action_root: &str) -> Option<String> {
    let (hash, legacy) = match kind {
        BrandingKind::Logo => (&page.branding.logo, &page.fields.logo_url),
        BrandingKind::Favicon => (&page.branding.favicon, &page.fields.favicon_url),
    };
    hash.as_ref()
        .map(|hash| format!("{action_root}/{}", kind.asset_path(hash)))
        .or_else(|| legacy.clone().filter(|path| is_asset_path(path)))
}

async fn read_branding(
    State(state): State<AdminState>,
    actor: StatusActor,
    Path(path): Path<PagePath>,
) -> Result<Json<Value>, ApiProblem> {
    let page = scoped_page(&state.status_admin()?.pages, &actor, &path.page).await?;
    let root = format!("/app/o/{}/pages/{}", actor.actor().organisation().slug, page.id);
    Ok(Json(json!({
        "logo": image_url(&page, BrandingKind::Logo, &root),
        "favicon": image_url(&page, BrandingKind::Favicon, &root),
    })))
}

async fn replace_branding(
    State(state): State<AdminState>,
    StatusSession(actor): StatusSession,
    Path(path): Path<BrandingAction>,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ApiProblem> {
    let repo = &state.status_admin()?.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let audit = actor.page_audit_actor()?;
    let bytes = body.map_err(|_| resource_problem(path.kind.invalid("too_large")))?;
    let image = validated(&IMAGE_VALIDATORS, path.kind, bytes.into())
        .await?
        .map_err(resource_problem)?;
    repo.set_branding(&actor.scope(), audit, page.id, path.kind, Some(image))
        .await
        .map_err(resource_problem)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_branding(
    State(state): State<AdminState>,
    StatusSession(actor): StatusSession,
    Path(path): Path<BrandingAction>,
) -> Result<StatusCode, ApiProblem> {
    let repo = &state.status_admin()?.pages;
    let page = scoped_page(repo, &actor, &path.page).await?;
    let audit = actor.page_audit_actor()?;
    repo.set_branding(&actor.scope(), audit, page.id, path.kind, None)
        .await
        .map_err(resource_problem)?;
    Ok(StatusCode::NO_CONTENT)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[tokio::test]
    async fn validation_accepts_an_upload_again_when_capacity_returns() {
        static VALIDATORS: Semaphore = Semaphore::const_new(2);
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(16, 16)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();

        let first = VALIDATORS.try_acquire().unwrap();
        let second = VALIDATORS.try_acquire().unwrap();
        assert!(matches!(
            validated(&VALIDATORS, BrandingKind::Logo, png.clone()).await,
            Err(error) if error.status() == StatusCode::SERVICE_UNAVAILABLE
        ));

        drop(first);
        assert!(validated(&VALIDATORS, BrandingKind::Logo, png).await.unwrap().is_ok());
        drop(second);
    }
}
