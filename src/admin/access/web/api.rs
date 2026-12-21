use super::super::super::contract::Role;
use super::super::{members, organisations, tokens, CommandResult};
use super::{audit_page, delete_organisation, page, scoped_read, Id, Pagination, Parameters};
use crate::http::admin::{
    write_once, Actor, AdminState, ApiJson, ApiProblem, IdempotencyRequest, MutationResponse, OrgRequest, Permission,
    SessionRequest,
};
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::Transaction;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::json;

pub(super) const ORGANISATION: &str = "/api/v1/organisation";
pub(super) const ORGANISATIONS: &str = "/api/v1/organisations";
pub(super) const MEMBERS: &str = "/api/v1/members";
pub(super) const MEMBER: &str = "/api/v1/members/{id}";
pub(super) const INVITATIONS: &str = "/api/v1/invitations";
pub(super) const INVITATION: &str = "/api/v1/invitations/{id}";
pub(super) const RESEND: &str = "/api/v1/invitations/{id}/resend";
pub(super) const TOKENS: &str = "/api/v1/tokens";
pub(super) const TOKEN: &str = "/api/v1/tokens/{id}";
pub(super) const AUDIT: &str = "/api/v1/audit";

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(ORGANISATIONS, axum::routing::post(create_organisation))
        .route(
            ORGANISATION,
            get(settings).patch(update_settings).delete(delete_settings),
        )
        .route(MEMBERS, get(list_members))
        .route(MEMBER, get(member).patch(change_role).delete(remove_member))
        .route(INVITATIONS, get(list_invitations).post(invite))
        .route(
            INVITATION,
            get(invitation).patch(revise_invitation).delete(revoke_invitation),
        )
        .route(RESEND, axum::routing::post(resend_invitation))
        .route(TOKENS, get(list_tokens).post(issue_token))
        .route(TOKEN, get(token).delete(revoke_token))
        .route(AUDIT, get(audit))
        .layer(DefaultBodyLimit::max(16 * 1024))
}

struct Mutation<T> {
    actor: Actor,
    key: Option<IdempotencyRequest>,
    body: Option<T>,
}

impl<T: DeserializeOwned> FromRequest<AdminState> for Mutation<T> {
    type Rejection = ApiProblem;

    async fn from_request(request: Request, state: &AdminState) -> CommandResult<Self> {
        let (mut parts, body) = request.into_parts();
        let scoped = OrgRequest::from_request_parts(&mut parts, state).await?;
        let actor = scoped.actor().clone();
        let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
            .await
            .map_err(|error| ApiProblem::new(error.into_response().status(), "invalid_json"))?;
        let key = IdempotencyRequest::from_request(&actor, &parts.method, &parts.uri, &parts.headers, &bytes)?;
        let body = if bytes.is_empty() {
            None
        } else {
            let request = Request::from_parts(parts, Body::from(bytes));
            Some(ApiJson::<T>::from_request(request, state).await?.0)
        };
        Ok(Self { actor, key, body })
    }
}

impl<T: Send + 'static> Mutation<T> {
    fn body(&self) -> CommandResult<&T> {
        self.body
            .as_ref()
            .ok_or_else(|| ApiProblem::bad_request("missing_json"))
    }

    async fn run(
        self,
        state: &AdminState,
        command: impl FnOnce(&Transaction<'_>, &Actor, Option<T>, i64) -> CommandResult<MutationResponse> + Send + 'static,
    ) -> CommandResult<Response> {
        let now = state.now();
        Ok(write_once(&state.store, self.key, now, move |tx| {
            command(tx, &self.actor, self.body, now)
        })
        .await?
        .response)
    }
}

fn input<T>(body: Option<T>) -> CommandResult<T> {
    body.ok_or_else(|| ApiProblem::bad_request("missing_json"))
}

fn reply(status: StatusCode, value: impl Serialize) -> CommandResult<MutationResponse> {
    let body = serde_json::to_value(value).map_err(|_| ApiProblem::internal())?;
    Ok(MutationResponse::json(status, body))
}

async fn create_organisation(
    State(state): State<AdminState>,
    session: SessionRequest,
    ApiJson(input): ApiJson<organisations::Create>,
) -> CommandResult<(StatusCode, Json<organisations::Settings>)> {
    let settings = organisations::create(&state, session, input).await?;
    Ok((StatusCode::CREATED, Json(settings)))
}

async fn settings(
    State(state): State<AdminState>,
    request: OrgRequest,
) -> CommandResult<Json<organisations::Settings>> {
    let actor = request.actor();
    actor.require(Permission::ManageOrganisation)?;
    Ok(Json(scoped_read(&state, actor, organisations::settings).await?))
}

async fn update_settings(
    State(state): State<AdminState>,
    request: Mutation<organisations::UpdateSettings>,
) -> CommandResult<Response> {
    if let Some(Some(id)) = request.body()?.default_channel_id {
        scoped_read(&state, &request.actor, move |conn, scope| {
            organisations::channel(conn, scope, id)
        })
        .await?;
    }
    request.actor.require(Permission::ManageOrganisation)?;
    request
        .run(&state, |tx, actor, body, now| {
            reply(StatusCode::OK, organisations::update(tx, actor, input(body)?, now)?)
        })
        .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfirmDelete {
    pub confirm: String,
}

async fn delete_settings(
    State(state): State<AdminState>,
    request: Mutation<ConfirmDelete>,
) -> CommandResult<StatusCode> {
    let confirm = input(request.body)?.confirm;
    // The deleted scope invalidates all subsequent requests and cascades its idempotency records.
    delete_organisation(&state, request.actor, confirm).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_members(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Json<super::Page<members::Member>>> {
    Ok(Json(
        page(
            &state,
            request.actor(),
            "members",
            Permission::ManageMembers,
            p,
            members::list_members,
            |m| m.account_id,
        )
        .await?,
    ))
}

async fn load_member(state: &AdminState, actor: &Actor, id: i64) -> CommandResult<members::Member> {
    scoped_read(state, actor, move |conn, scope| members::member(conn, scope, id)).await
}

async fn member(
    State(state): State<AdminState>,
    request: OrgRequest,
    Id(id): Id,
) -> CommandResult<Json<members::Member>> {
    let actor = request.actor();
    let member = load_member(&state, actor, id).await?;
    actor.require(Permission::ManageMembers)?;
    Ok(Json(member))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleChange {
    role: Role,
}

async fn change_role(
    State(state): State<AdminState>,
    Id(id): Id,
    request: Mutation<RoleChange>,
) -> CommandResult<Response> {
    let current = load_member(&state, &request.actor, id).await?;
    request
        .actor
        .require(members::role_permission(current.role, Some(request.body()?.role)))?;
    request
        .run(&state, move |tx, actor, body, now| {
            reply(
                StatusCode::OK,
                members::change_role(tx, actor, id, input(body)?.role, now)?,
            )
        })
        .await
}

async fn remove_member(State(state): State<AdminState>, Id(id): Id, request: Mutation<()>) -> CommandResult<Response> {
    let current = load_member(&state, &request.actor, id).await?;
    request.actor.require(members::role_permission(current.role, None))?;
    request
        .run(&state, move |tx, actor, _, now| {
            members::remove_member(tx, actor, id, now)?;
            Ok(MutationResponse::no_content())
        })
        .await
}

async fn list_invitations(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Json<super::Page<members::Invitation>>> {
    Ok(Json(
        page(
            &state,
            request.actor(),
            "invitations",
            Permission::ManageMembers,
            p,
            members::list_invitations,
            |i| i.id,
        )
        .await?,
    ))
}

async fn load_invite(state: &AdminState, actor: &Actor, id: i64) -> CommandResult<members::Invitation> {
    scoped_read(state, actor, move |conn, scope| members::invitation(conn, scope, id)).await
}

async fn invitation(
    State(state): State<AdminState>,
    request: OrgRequest,
    Id(id): Id,
) -> CommandResult<Json<members::Invitation>> {
    let current = load_invite(&state, request.actor(), id).await?;
    request.actor().require(Permission::ManageMembers)?;
    Ok(Json(current))
}

async fn invite(State(state): State<AdminState>, request: Mutation<members::Invite>) -> CommandResult<Response> {
    request
        .actor
        .require(members::role_permission(request.body()?.role, None))?;
    let mail = state.mail_queue.clone();
    request
        .run(&state, move |tx, actor, body, now| {
            reply(
                StatusCode::CREATED,
                members::invite(tx, actor, input(body)?, mail.as_ref(), now)?,
            )
        })
        .await
}

async fn revise_invitation(
    State(state): State<AdminState>,
    Id(id): Id,
    request: Mutation<RoleChange>,
) -> CommandResult<Response> {
    let current = load_invite(&state, &request.actor, id).await?;
    request
        .actor
        .require(members::role_permission(current.role, Some(request.body()?.role)))?;
    request
        .run(&state, move |tx, actor, body, now| {
            reply(
                StatusCode::OK,
                members::revise_invitation(tx, actor, id, input(body)?.role, now)?,
            )
        })
        .await
}

async fn resend_invitation(
    State(state): State<AdminState>,
    Id(id): Id,
    request: Mutation<()>,
) -> CommandResult<Response> {
    let current = load_invite(&state, &request.actor, id).await?;
    request.actor.require(members::role_permission(current.role, None))?;
    let mail = state.mail_queue.clone();
    request
        .run(&state, move |tx, actor, _, now| {
            reply(
                StatusCode::OK,
                members::resend_invitation(tx, actor, id, mail.as_ref(), now)?,
            )
        })
        .await
}

async fn revoke_invitation(
    State(state): State<AdminState>,
    Id(id): Id,
    request: Mutation<()>,
) -> CommandResult<Response> {
    let current = load_invite(&state, &request.actor, id).await?;
    request.actor.require(members::role_permission(current.role, None))?;
    request
        .run(&state, move |tx, actor, _, now| {
            members::revoke_invitation(tx, actor, id, now)?;
            Ok(MutationResponse::no_content())
        })
        .await
}

async fn list_tokens(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Json<super::Page<tokens::TokenMetadata>>> {
    let now = state.now();
    let result = page(
        &state,
        request.actor(),
        "tokens",
        Permission::ReadTokens,
        p,
        move |conn, scope, after, size| tokens::list_tokens(conn, scope, now, after, size),
        |token| token.id,
    )
    .await?;
    Ok(Json(result))
}

async fn token(
    State(state): State<AdminState>,
    request: OrgRequest,
    Id(id): Id,
) -> CommandResult<Json<tokens::TokenMetadata>> {
    let actor = request.actor();
    let token = scoped_read(&state, actor, move |conn, scope| tokens::metadata(conn, scope, id)).await?;
    actor.require(Permission::ReadTokens)?;
    Ok(Json(token))
}

async fn issue_token(
    State(state): State<AdminState>,
    request: Mutation<tokens::IssueToken>,
) -> CommandResult<Response> {
    if let Some(monitor) = request.body()?.monitor_id {
        scoped_read(&state, &request.actor, move |conn, scope| {
            tokens::monitor_kind(conn, scope, monitor)
        })
        .await?;
    }
    request.actor.require(Permission::IssueTokens)?;
    request.actor.require_recent_reauthentication(state.now())?;
    request
        .run(&state, |tx, actor, body, now| {
            let (metadata, secret) = tokens::issue(tx, actor, input(body)?, now)?;
            #[derive(Serialize)]
            struct Issued<'a> {
                #[serde(flatten)]
                metadata: tokens::TokenMetadata,
                secret: &'a str,
            }
            Ok(MutationResponse::OneTime(
                (
                    StatusCode::CREATED,
                    Json(Issued {
                        metadata,
                        secret: secret.expose(),
                    }),
                )
                    .into_response(),
            ))
        })
        .await
}

async fn revoke_token(State(state): State<AdminState>, Id(id): Id, request: Mutation<()>) -> CommandResult<Response> {
    scoped_read(&state, &request.actor, move |conn, scope| {
        tokens::metadata(conn, scope, id)
    })
    .await?;
    request.actor.require(Permission::RevokeTokens)?;
    request
        .run(&state, move |tx, actor, _, now| {
            tokens::revoke(tx, actor, id, now)?;
            Ok(MutationResponse::no_content())
        })
        .await
}

async fn audit(
    State(state): State<AdminState>,
    request: OrgRequest,
    Parameters(p): Parameters<Pagination>,
) -> CommandResult<Response> {
    Ok(Json(json!(audit_page(&state, request.actor(), p).await?)).into_response())
}
