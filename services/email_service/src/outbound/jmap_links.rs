//! JMAP credential-link lifecycle.
//!
//! A JMAP link is created from caller-supplied values (server URL, mailbox
//! address, secret) instead of an OAuth consent flow. This service validates
//! those credentials by opening a JMAP session, stores the secret in the
//! per-link secret store (OpenBao) as an encoded `jmap1:` connection string,
//! and writes the `email_links` row. It also handles re-auth (overwrite the
//! secret) and secret removal on unlink.
//!
//! Admin / delegated linking uses Stalwart master-user impersonation: the login
//! principal is `target%service-principal` while the stored `email_address` is
//! the target mailbox. The link is owned by the calling admin's Macro user, so
//! no other member gains visibility (see `docs/CRM_EMAIL_PRIVACY.md`).

use std::sync::Arc;

use email_api_client::outbound::jmap::connection::{JmapAuthKind, JmapConnection};
use jmap_client::{JmapClient, JmapError};
use macro_user_id::email::EmailStr;
use macro_user_id::user_id::MacroUserIdStr;
use models_email::service::link::{Link, UserProvider};
use sqlx::PgPool;
use uuid::Uuid;

use crate::outbound::email_link_secrets::{EmailLinkSecretError, EmailLinkSecretStore};

/// A failure creating, validating, or re-authorizing a JMAP link.
#[derive(Debug, thiserror::Error)]
pub enum JmapLinkError {
    /// The supplied server URL, principal, or secret was rejected by Stalwart.
    #[error("the JMAP credentials were rejected")]
    InvalidCredentials,
    /// The server URL is malformed or the server is not a JMAP mail server.
    #[error("the server is not a usable JMAP mail endpoint")]
    InvalidServer,
    /// The email address is not a valid mailbox address.
    #[error("the mailbox address is not valid")]
    InvalidAddress,
    /// The server could not be reached or failed transiently.
    #[error("the JMAP server is temporarily unavailable")]
    Unavailable,
    /// The secret store could not persist or remove the credential.
    #[error("the credential store is unavailable")]
    SecretStore,
    /// The link does not exist, is not owned by the caller, or is not JMAP.
    #[error("the link was not found")]
    NotFound,
    /// A database error occurred while writing the link row.
    #[error("the link could not be persisted")]
    Persistence,
}

/// The validated, caller-supplied inputs for a JMAP link.
pub struct JmapLinkRequest {
    /// The Stalwart JMAP base URL (e.g. `https://mail.example.test`).
    pub server_url: String,
    /// The mailbox address to link (the stored `email_address`).
    pub email: String,
    /// The app password or API key.
    pub secret: String,
    /// Which HTTP authentication scheme the secret uses.
    pub kind: JmapAuthKind,
    /// For an admin/delegated link, the master service principal to impersonate
    /// through (`target%principal`). `None` for an ordinary self link.
    pub service_principal: Option<String>,
    /// For an admin/service link that impersonates by account id (a Stalwart
    /// Bearer API key), the target mailbox's account id. `None` for a self link.
    pub account_id: Option<String>,
}

impl JmapLinkRequest {
    /// The JMAP login principal: the mailbox address, or `target%principal` for
    /// an admin/delegated link.
    fn auth_principal(&self) -> String {
        match &self.service_principal {
            Some(principal) => format!("{}%{}", self.email, principal),
            None => self.email.clone(),
        }
    }

    /// Build the opaque connection for the token store.
    fn connection(&self) -> JmapConnection {
        JmapConnection {
            server_url: self.server_url.clone(),
            auth_principal: self.auth_principal(),
            kind: self.kind,
            secret: self.secret.clone(),
            // Normal user links use the session primary account; admin/service
            // links that impersonate a specific mailbox set this to its id.
            account_id: self.account_id.clone(),
        }
    }
}

/// The outcome of a successful link.
pub struct LinkedInbox {
    /// The link row's id (the OpenBao secret key).
    pub link_id: Uuid,
    /// The stored mailbox address.
    pub email: String,
}

/// JMAP credential-link lifecycle over the secret store and the email database.
#[derive(Clone)]
pub struct JmapLinkService {
    secrets: Arc<dyn EmailLinkSecretStore>,
    db: PgPool,
}

impl JmapLinkService {
    /// Build the service over the configured secret store and database pool.
    pub fn new(secrets: Arc<dyn EmailLinkSecretStore>, db: PgPool) -> Self {
        Self { secrets, db }
    }

    /// Validate the credentials by opening a JMAP session. A successful connect
    /// confirms the server advertises the mail capability and the principal
    /// resolves to a primary account.
    #[tracing::instrument(skip(self, request), err, fields(server = %request.server_url))]
    pub async fn validate(&self, request: &JmapLinkRequest) -> Result<(), JmapLinkError> {
        let principal = request.auth_principal();
        let result = match request.kind {
            JmapAuthKind::Basic => {
                JmapClient::connect_basic(&request.server_url, &principal, &request.secret).await
            }
            JmapAuthKind::ApiKey => {
                JmapClient::connect_bearer(&request.server_url, &request.secret).await
            }
        };
        result.map(|_| ()).map_err(map_connect_error)
    }

    /// Validate, persist, and link a JMAP mailbox.
    ///
    /// The link row is upserted first so its id is authoritative (an existing
    /// row for the same (user, address, provider) is reused), then the secret
    /// is written under that id. Returns the link id for the sync trigger.
    #[tracing::instrument(skip(self, request), err, fields(%actor, server = %request.server_url))]
    pub async fn link(
        &self,
        actor: &MacroUserIdStr<'static>,
        actor_fusion_id: &str,
        request: &JmapLinkRequest,
    ) -> Result<LinkedInbox, JmapLinkError> {
        self.validate(request).await?;

        let email =
            EmailStr::try_from(request.email.clone()).map_err(|_| JmapLinkError::InvalidAddress)?;

        let now = chrono::Utc::now();
        let link = Link {
            id: Uuid::new_v4(),
            macro_id: actor.clone(),
            fusionauth_user_id: actor_fusion_id.to_string(),
            email_address: email,
            provider: UserProvider::Jmap,
            is_sync_active: true,
            is_primary: false,
            needs_reauth: false,
            last_sync_error_at: None,
            created_at: now,
            updated_at: now,
        };

        let mut conn = self.db.acquire().await.map_err(|error| {
            tracing::error!(error=?error, "failed to acquire a connection to upsert the JMAP link");
            JmapLinkError::Persistence
        })?;
        // `PoolConnection` derefs to the `PgConnection` the upsert expects.
        let persisted = email_db_client::links::insert::upsert_link(&mut conn, link)
            .await
            .map_err(|error| {
                tracing::error!(error=?error, "failed to upsert the JMAP link row");
                JmapLinkError::Persistence
            })?;
        drop(conn);

        // Write the secret under the authoritative (possibly pre-existing) id.
        let connection = request.connection().encode();
        self.secrets
            .put(persisted.id, &connection)
            .await
            .map_err(|error| {
                tracing::error!(error=?error, link_id=%persisted.id, "failed to store the JMAP link secret");
                JmapLinkError::SecretStore
            })?;

        // Seed the folder-catalog sync stream so the JMAP sync worker's
        // discovery claims this link and enumerates its folders, exactly as the
        // Outlook connect path seeds it (services/.../mailbox_init). Without this
        // row nothing becomes claimable and the mailbox never syncs.
        sqlx::query!(
            r#"
            INSERT INTO email_sync_streams (id, link_id, generation, kind, scope_id)
            SELECT $1, id, sync_generation, 'folder_catalog', 'mail' FROM email_links WHERE id = $2
            ON CONFLICT DO NOTHING
            "#,
            Uuid::new_v4(),
            persisted.id
        )
        .execute(&self.db)
        .await
        .map_err(|error| {
            tracing::error!(error=?error, link_id=%persisted.id, "failed to seed the JMAP catalog stream");
            JmapLinkError::Persistence
        })?;

        Ok(LinkedInbox {
            link_id: persisted.id,
            email: request.email.clone(),
        })
    }

    /// Re-authorize an existing JMAP link: validate the new credentials and
    /// overwrite the stored secret, then clear any `needs_reauth` flag.
    #[tracing::instrument(skip(self, request), err, fields(%actor, %link_id))]
    pub async fn reauth(
        &self,
        actor: &MacroUserIdStr<'static>,
        link_id: Uuid,
        request: &JmapLinkRequest,
    ) -> Result<(), JmapLinkError> {
        self.require_owned_jmap_link(actor, link_id).await?;
        self.validate(request).await?;

        let connection = request.connection().encode();
        self.secrets
            .put(link_id, &connection)
            .await
            .map_err(|error| {
                tracing::error!(error=?error, %link_id, "failed to overwrite the JMAP link secret");
                JmapLinkError::SecretStore
            })?;

        email_db_client::links::update::clear_link_needs_reauth(&self.db, link_id)
            .await
            .inspect_err(|error| {
                tracing::warn!(error=?error, %link_id, "failed to clear needs_reauth after JMAP reauth");
            })
            .ok();
        Ok(())
    }

    /// Remove a link's stored secret. Idempotent: a missing secret (or a
    /// non-JMAP link that never had one) is already removed.
    #[tracing::instrument(skip(self), err, fields(%link_id))]
    pub async fn remove_secret(&self, link_id: Uuid) -> Result<(), JmapLinkError> {
        match self.secrets.delete(link_id).await {
            Ok(()) | Err(EmailLinkSecretError::NotFound) => Ok(()),
            // An unconfigured store has nothing to remove; don't block unlink.
            Err(EmailLinkSecretError::Unavailable) => Ok(()),
            Err(EmailLinkSecretError::Backend) => Err(JmapLinkError::SecretStore),
        }
    }

    /// Whether the link exists, is owned by the actor, and is a JMAP link.
    /// Used by unlink to decide whether to remove the stored secret without
    /// touching a delegated-access caller's edge on someone else's inbox.
    #[tracing::instrument(skip(self), fields(%link_id))]
    pub async fn is_owned_jmap_link(&self, actor: &MacroUserIdStr<'_>, link_id: Uuid) -> bool {
        matches!(self.require_owned_jmap_link(actor, link_id).await, Ok(()))
    }

    /// Confirm the link exists, is owned by the actor, and is a JMAP link.
    async fn require_owned_jmap_link(
        &self,
        actor: &MacroUserIdStr<'_>,
        link_id: Uuid,
    ) -> Result<(), JmapLinkError> {
        let link = email_db_client::links::get::fetch_link_by_id(&self.db, link_id)
            .await
            .map_err(|error| {
                tracing::error!(error=?error, %link_id, "failed to load the JMAP link for reauth");
                JmapLinkError::Persistence
            })?
            .ok_or(JmapLinkError::NotFound)?;
        if link.provider != UserProvider::Jmap || link.macro_id.as_ref() != actor.as_ref() {
            return Err(JmapLinkError::NotFound);
        }
        Ok(())
    }
}

/// Map a connect failure onto a link error. A 401/403 (or JMAP `Unauthorized`)
/// is a rejected credential; a protocol/URL problem is an unusable server;
/// everything else is transient.
fn map_connect_error(error: JmapError) -> JmapLinkError {
    match error {
        JmapError::Unauthorized
        | JmapError::Http {
            status: 401 | 403, ..
        } => JmapLinkError::InvalidCredentials,
        JmapError::Protocol(_) => JmapLinkError::InvalidServer,
        JmapError::Transport(_) => JmapLinkError::Unavailable,
        JmapError::Http { .. } | JmapError::Method { .. } | JmapError::Set { .. } => {
            JmapLinkError::Unavailable
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn basic_request(delegated: Option<&str>) -> JmapLinkRequest {
        JmapLinkRequest {
            server_url: "https://mail.example.test".to_string(),
            email: "user@example.test".to_string(),
            secret: "app-password".to_string(),
            kind: JmapAuthKind::Basic,
            service_principal: delegated.map(str::to_string),
            account_id: None,
        }
    }

    #[test]
    fn self_link_principal_is_the_address() {
        assert_eq!(basic_request(None).auth_principal(), "user@example.test");
    }

    #[test]
    fn delegated_link_principal_impersonates() {
        assert_eq!(
            basic_request(Some("macro-svc@example.test")).auth_principal(),
            "user@example.test%macro-svc@example.test"
        );
    }

    #[test]
    fn connection_round_trips_and_hides_the_master_suffix_in_email() {
        let request = basic_request(Some("admin@example.test"));
        let decoded = JmapConnection::decode(&request.connection().encode()).expect("decode");
        assert_eq!(
            decoded.auth_principal,
            "user@example.test%admin@example.test"
        );
        // The stored mailbox address strips the impersonation suffix.
        assert_eq!(decoded.target_address(), "user@example.test");
        assert_eq!(decoded.kind, JmapAuthKind::Basic);
    }

    #[test]
    fn unauthorized_connect_is_invalid_credentials() {
        assert!(matches!(
            map_connect_error(JmapError::Unauthorized),
            JmapLinkError::InvalidCredentials
        ));
        assert!(matches!(
            map_connect_error(JmapError::Http {
                status: 403,
                body: String::new()
            }),
            JmapLinkError::InvalidCredentials
        ));
    }

    #[test]
    fn protocol_error_is_invalid_server() {
        assert!(matches!(
            map_connect_error(JmapError::Protocol("bad url".into())),
            JmapLinkError::InvalidServer
        ));
    }
}
