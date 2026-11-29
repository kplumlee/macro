//! Credential-based JMAP (Stalwart) inbox linking.
//!
//! Parallel to the Google OAuth connect flow, but a JMAP link is created from
//! caller-supplied credentials instead of a consent redirect: the handler
//! validates them against the server, stores the secret, writes the link row,
//! and triggers an initial backfill. The admin/delegated mode links a mailbox
//! through a Stalwart master service principal; it is owned by the calling
//! admin's own Macro user (see `docs/CRM_EMAIL_PRIVACY.md`).

use crate::api::context::{ApiContext, AuthorizationService};
use crate::outbound::jmap_links::{JmapLinkError, JmapLinkRequest};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use email_api_client::outbound::jmap::connection::JmapAuthKind;
use macro_authorization::{MacroAuthorizationExtractor, UserOrInternal};
use model::response::ErrorResponse;
use utoipa::ToSchema;
use uuid::Uuid;

/// How the supplied JMAP secret authenticates.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JmapAuthMethod {
    /// HTTP Basic: the secret is an app password for the mailbox.
    Basic,
    /// HTTP Bearer: the secret is a Stalwart API key.
    ApiKey,
}

impl From<JmapAuthMethod> for JmapAuthKind {
    fn from(method: JmapAuthMethod) -> Self {
        match method {
            JmapAuthMethod::Basic => JmapAuthKind::Basic,
            JmapAuthMethod::ApiKey => JmapAuthKind::ApiKey,
        }
    }
}

/// The request body for linking a JMAP mailbox.
#[derive(Debug, serde::Serialize, serde::Deserialize, ToSchema)]
pub struct ConnectJmapRequest {
    /// The Stalwart JMAP base URL, e.g. `https://mail.example.test`.
    pub server_url: String,
    /// The mailbox address to link.
    pub email: String,
    /// The app password or API key. Never logged.
    pub secret: String,
    /// Which scheme `secret` uses. Defaults to `basic`.
    #[serde(default = "default_auth_method")]
    pub auth_method: JmapAuthMethod,
    /// Link as an admin through a master service principal (delegated inbox).
    /// Only team admins may set this; the UI hides it otherwise.
    #[serde(default)]
    pub connect_as_admin: bool,
    /// The master service principal to impersonate through when
    /// `connect_as_admin` is set (e.g. `macro-svc@example.test`).
    #[serde(default)]
    pub service_principal: Option<String>,
    /// For an admin link that impersonates by Stalwart account id: the target
    /// mailbox's account id, used with a Bearer API key (`auth_method: api_key`)
    /// for JMAP-native impersonation. Preferred over `service_principal`.
    #[serde(default)]
    pub account_id: Option<String>,
}

fn default_auth_method() -> JmapAuthMethod {
    JmapAuthMethod::Basic
}

/// The response from a successful JMAP link.
#[derive(Debug, serde::Serialize, serde::Deserialize, ToSchema)]
pub struct ConnectJmapResponse {
    /// The link id (also the sync/backfill handle).
    pub link_id: Uuid,
    /// The linked mailbox address.
    pub email: String,
    /// Whether provider sync has started. False until the JMAP sync worker
    /// exists; the link is live and a resync will begin sync then.
    pub sync_started: bool,
}

fn request_from_body(body: ConnectJmapRequest) -> Result<JmapLinkRequest, JmapLinkError> {
    if body.server_url.trim().is_empty() || body.email.trim().is_empty() {
        return Err(JmapLinkError::InvalidServer);
    }
    if body.secret.is_empty() {
        return Err(JmapLinkError::InvalidCredentials);
    }
    let kind: JmapAuthKind = body.auth_method.into();
    // Two admin impersonation models, both verified against Stalwart:
    //  - account id (preferred): a Bearer API key plus the target mailbox's
    //    Stalwart account id (JMAP-native impersonation). The service key never
    //    enumerates the mailboxes it can reach, so the id is supplied here.
    //  - principal (`target%principal`): password-auth impersonation.
    // A self link uses neither.
    let (service_principal, account_id) = if body.connect_as_admin {
        match body.account_id.filter(|a| !a.trim().is_empty()) {
            Some(account_id) if matches!(kind, JmapAuthKind::ApiKey) => (None, Some(account_id)),
            // An account id only works with a Bearer API key.
            Some(_) => return Err(JmapLinkError::InvalidCredentials),
            None => match body.service_principal.filter(|p| !p.trim().is_empty()) {
                Some(principal) => (Some(principal), None),
                // Admin linking needs a principal or an account id to impersonate.
                None => return Err(JmapLinkError::InvalidCredentials),
            },
        }
    } else {
        (None, None)
    };
    Ok(JmapLinkRequest {
        server_url: body.server_url,
        email: body.email,
        secret: body.secret,
        kind,
        service_principal,
        account_id,
    })
}

/// Validate credentials, store the secret, write the link row, trigger sync.
#[utoipa::path(
    post,
    tag = "Links",
    path = "/email/links/jmap",
    operation_id = "connect_jmap",
    request_body = ConnectJmapRequest,
    responses(
            (status = 201, body = ConnectJmapResponse),
            (status = 400, body = ErrorResponse),
            (status = 401, body = ErrorResponse),
            (status = 403, body = ErrorResponse),
            (status = 502, body = ErrorResponse),
            (status = 500, body = ErrorResponse),
    )
)]
#[tracing::instrument(skip(ctx, authorization, body), fields(fusionauth_user_id=authorization.authorization.user.user_context.fusion_user_id), err)]
pub async fn connect_jmap_handler(
    State(ctx): State<ApiContext>,
    authorization: MacroAuthorizationExtractor<AuthorizationService, UserOrInternal>,
    Json(body): Json<ConnectJmapRequest>,
) -> Result<Response, JmapLinkHttpError> {
    let actor = authorization.authorization.user.macro_user_id.clone();
    let fusion_id = authorization
        .authorization
        .user
        .user_context
        .fusion_user_id
        .to_string();

    let request = request_from_body(body)?;
    let linked = ctx.jmap_links.link(&actor, &fusion_id, &request).await?;

    // The link seeds its folder-catalog sync stream, so the dedicated JMAP
    // sync worker's discovery claims it and begins the backfill without any
    // enqueue here (JMAP uses the account-wide list_changes_page model).
    Ok((
        StatusCode::CREATED,
        Json(ConnectJmapResponse {
            link_id: linked.link_id,
            email: linked.email,
            sync_started: true,
        }),
    )
        .into_response())
}

/// Re-authorize an existing JMAP link with a fresh secret.
#[utoipa::path(
    post,
    tag = "Links",
    path = "/email/links/jmap/{link_id}/reauth",
    operation_id = "reauth_jmap",
    request_body = ConnectJmapRequest,
    params(("link_id" = Uuid, Path, description = "The JMAP link to re-authorize.")),
    responses(
            (status = 204),
            (status = 400, body = ErrorResponse),
            (status = 401, body = ErrorResponse),
            (status = 404, body = ErrorResponse),
            (status = 502, body = ErrorResponse),
            (status = 500, body = ErrorResponse),
    )
)]
#[tracing::instrument(skip(ctx, authorization, body), fields(fusionauth_user_id=authorization.authorization.user.user_context.fusion_user_id), err)]
pub async fn reauth_jmap_handler(
    State(ctx): State<ApiContext>,
    authorization: MacroAuthorizationExtractor<AuthorizationService, UserOrInternal>,
    Path(link_id): Path<Uuid>,
    Json(body): Json<ConnectJmapRequest>,
) -> Result<Response, JmapLinkHttpError> {
    let actor = authorization.authorization.user.macro_user_id.clone();
    let request = request_from_body(body)?;
    ctx.jmap_links.reauth(&actor, link_id, &request).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// HTTP wrapper mapping [`JmapLinkError`] onto a status and a safe message.
#[derive(Debug)]
pub struct JmapLinkHttpError(JmapLinkError);

impl std::fmt::Display for JmapLinkHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<JmapLinkError> for JmapLinkHttpError {
    fn from(error: JmapLinkError) -> Self {
        Self(error)
    }
}

impl IntoResponse for JmapLinkHttpError {
    fn into_response(self) -> Response {
        let status = match self.0 {
            JmapLinkError::InvalidCredentials => StatusCode::UNAUTHORIZED,
            JmapLinkError::InvalidServer | JmapLinkError::InvalidAddress => StatusCode::BAD_REQUEST,
            JmapLinkError::NotFound => StatusCode::NOT_FOUND,
            JmapLinkError::Unavailable => StatusCode::BAD_GATEWAY,
            JmapLinkError::SecretStore | JmapLinkError::Persistence => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        let message = match self.0 {
            // Don't leak internal detail; the Display strings are already safe.
            JmapLinkError::SecretStore | JmapLinkError::Persistence => "internal error".to_string(),
            other => other.to_string(),
        };
        (
            status,
            Json(ErrorResponse {
                message: message.into(),
            }),
        )
            .into_response()
    }
}


#[cfg(test)]
mod request_from_body_test {
    use super::*;
    use email_api_client::outbound::jmap::connection::JmapAuthKind;

    fn base() -> ConnectJmapRequest {
        ConnectJmapRequest {
            server_url: "https://mail.example.test".to_string(),
            email: "box@example.test".to_string(),
            secret: "app-password".to_string(),
            auth_method: JmapAuthMethod::Basic,
            connect_as_admin: false,
            service_principal: None,
            account_id: None,
        }
    }

    #[test]
    fn self_link_carries_no_impersonation() {
        let request = request_from_body(base()).expect("valid self link");
        assert_eq!(request.kind, JmapAuthKind::Basic);
        assert_eq!(request.service_principal, None);
        assert_eq!(request.account_id, None);
    }

    #[test]
    fn admin_api_key_with_account_id_uses_account_id() {
        let request = request_from_body(ConnectJmapRequest {
            auth_method: JmapAuthMethod::ApiKey,
            connect_as_admin: true,
            account_id: Some("w".to_string()),
            ..base()
        })
        .expect("valid admin account-id link");
        assert_eq!(request.kind, JmapAuthKind::ApiKey);
        assert_eq!(request.service_principal, None);
        assert_eq!(request.account_id.as_deref(), Some("w"));
    }

    #[test]
    fn admin_basic_with_principal_uses_percent_model() {
        let request = request_from_body(ConnectJmapRequest {
            connect_as_admin: true,
            service_principal: Some("svc@example.test".to_string()),
            ..base()
        })
        .expect("valid admin principal link");
        assert_eq!(request.service_principal.as_deref(), Some("svc@example.test"));
        assert_eq!(request.account_id, None);
    }

    #[test]
    fn admin_account_id_without_api_key_is_rejected() {
        let result = request_from_body(ConnectJmapRequest {
            auth_method: JmapAuthMethod::Basic,
            connect_as_admin: true,
            account_id: Some("w".to_string()),
            ..base()
        });
        assert!(matches!(result, Err(JmapLinkError::InvalidCredentials)));
    }

    #[test]
    fn admin_without_principal_or_account_id_is_rejected() {
        let result = request_from_body(ConnectJmapRequest {
            connect_as_admin: true,
            ..base()
        });
        assert!(matches!(result, Err(JmapLinkError::InvalidCredentials)));
    }
}
