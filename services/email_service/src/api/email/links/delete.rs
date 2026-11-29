use crate::api::context::{ApiContext, AuthorizationService};
use crate::api::email::links::access::InboxActionError;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use email::domain::mailbox::lifecycle::InboxActor;
use macro_authorization::{MacroAuthorizationExtractor, UserOrInternal};
use model::response::{EmptyResponse, ErrorResponse};
use uuid::Uuid;

/// Removes a linked inbox.
///
/// For an inbox the caller owns this enqueues a full cascade teardown
/// (`LinkManagerMessage::DeleteLink`). For an inbox reached via delegation it
/// only drops the `macro_user_links` edge, leaving the owner's data intact.
#[utoipa::path(
    delete,
    tag = "Links",
    path = "/email/links/{link_id}",
    operation_id = "delete_link",
    params(
        ("link_id" = Uuid, Path, description = "Inbox link ID."),
    ),
    responses(
            (status = 204, body=EmptyResponse),
            (status = 401, body=ErrorResponse),
            (status = 403, body=ErrorResponse),
            (status = 404, body=ErrorResponse),
            (status = 500, body=ErrorResponse),
    )
)]
#[tracing::instrument(skip(ctx, authorization), fields(fusionauth_user_id=authorization.authorization.user.user_context.fusion_user_id), err)]
pub async fn delete_link_handler(
    State(ctx): State<ApiContext>,
    authorization: MacroAuthorizationExtractor<AuthorizationService, UserOrInternal>,
    Path(link_id): Path<Uuid>,
) -> Result<Response, InboxActionError> {
    let actor = InboxActor {
        macro_id: authorization.authorization.user.macro_user_id.clone(),
        credential_owner: authorization
            .authorization
            .user
            .user_context
            .fusion_user_id
            .to_string(),
    };
    // Determine ownership before teardown: only the owner of a JMAP link may
    // drop its stored secret. A delegated-access caller unlinks their own edge
    // (inbox_lifecycle.remove), leaving the owner's inbox and secret intact.
    let owned_jmap = ctx
        .jmap_links
        .is_owned_jmap_link(&actor.macro_id, link_id)
        .await;

    ctx.inbox_lifecycle.remove(&actor, link_id).await?;

    // Remove the stored JMAP credential only for an owned JMAP link. Idempotent.
    if owned_jmap
        && let Err(error) = ctx.jmap_links.remove_secret(link_id).await
    {
        tracing::warn!(error=?error, %link_id, "failed to remove the JMAP link secret on unlink");
    }

    Ok(StatusCode::NO_CONTENT.into_response())
}
