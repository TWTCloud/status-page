//! Read-only component embeds and event feeds for the public status router.

mod badge;
mod feed;
pub mod port;
mod xml;

use axum::extract::{rejection::PathRejection, Path, Request, State};
use axum::response::Response;
use axum::routing::{get, MethodRouter};
use axum::Router;
use badge::Badge;
pub(crate) use feed::automatic_mark;
use feed::Feed;
use port::{Document, Projection, ProjectionError};
use serde::Deserialize;
use std::sync::Arc;

/// Merge into the public router under its trusted binding and rate-limit layers.
pub fn router<P: Projection>(projection: Arc<P>) -> Router {
    routes(projection, true)
}

pub(crate) fn derivatives<P: Projection>(projection: Arc<P>) -> Router {
    routes(projection, false)
}

fn routes<P: Projection>(projection: Arc<P>, include_embed: bool) -> Router {
    let mut routes = Router::new()
        .route("/components/{id}/badge/{file}", read_route(Endpoint::Badge))
        .route("/rss.xml", read_route(Endpoint::Feed(Feed::Rss)))
        .route("/atom.xml", read_route(Endpoint::Feed(Feed::Atom)));
    if include_embed {
        routes = routes.route("/components/{file}", read_route(Endpoint::Embed));
    }
    routes.clone().nest("/p/{slug}", routes).with_state(projection)
}

#[derive(Clone, Copy)]
enum Endpoint {
    Embed,
    Badge,
    Feed(Feed),
}

#[derive(Deserialize)]
struct RoutePath {
    slug: Option<String>,
    id: Option<String>,
    file: Option<String>,
}

fn read_route<P: Projection>(endpoint: Endpoint) -> MethodRouter<Arc<P>> {
    // Axum runs GET for HEAD and removes the body after setting its headers.
    get(move |state, path, request| serve::<P>(state, path, request, endpoint)).fallback(reject_method::<P>)
}

async fn reject_method<P: Projection>(State(projection): State<Arc<P>>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    projection.respond(&parts, None, Err(ProjectionError::MethodNotAllowed))
}

async fn serve<P: Projection>(
    State(projection): State<Arc<P>>,
    path: Result<Path<RoutePath>, PathRejection>,
    request: Request,
    endpoint: Endpoint,
) -> Response {
    let (parts, _) = request.into_parts();
    let Ok(Path(path)) = path else {
        return projection.respond(&parts, None, Err(ProjectionError::NotFound));
    };
    let page = match projection.resolve_page(&parts, path.slug.as_deref()).await {
        Ok(page) => page,
        Err(error) => return projection.respond(&parts, None, Err(error)),
    };
    let document = document(&*projection, &page, path, endpoint).await;
    let visible_page = document.is_ok().then_some(&page);
    projection.respond(&parts, visible_page, document)
}

async fn document<P: Projection>(
    projection: &P,
    page: &P::Page,
    path: RoutePath,
    endpoint: Endpoint,
) -> Result<Document, ProjectionError> {
    let (id, badge) = match endpoint {
        Endpoint::Embed => (path.file.as_deref().and_then(|file| file.strip_suffix(".json")), None),
        Endpoint::Badge => (
            path.id.as_deref(),
            Some(
                path.file
                    .as_deref()
                    .and_then(Badge::from_file)
                    .ok_or(ProjectionError::NotFound)?,
            ),
        ),
        Endpoint::Feed(format) => {
            let (page, updates) = projection.published_updates(page, feed::UPDATE_LIMIT).await?;
            return format.document(page, updates);
        }
    };
    let id = id.filter(|id| is_public_id(id)).ok_or(ProjectionError::NotFound)?;
    let state = projection.embed_state(page, id).await?;
    if let Some(badge) = badge {
        return Ok(badge.document(&state, projection.locale(page)));
    }
    Ok(Document {
        content_type: "application/json",
        bytes: serde_json::to_vec(&state).map_err(|_| ProjectionError::Unavailable)?,
    })
}

fn is_public_id(id: &str) -> bool {
    fn alphanumeric(byte: &u8) -> bool {
        byte.is_ascii_lowercase() || byte.is_ascii_digit()
    }
    id.len() <= 63
        && id.as_bytes().first().is_some_and(alphanumeric)
        && id.as_bytes().iter().all(|byte| alphanumeric(byte) || *byte == b'-')
}
