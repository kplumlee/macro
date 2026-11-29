//! JMAP (Stalwart) email API service composed with email-service infrastructure.
//!
//! The capability-port adapter (`JmapApiClientRepository`) and the per-link
//! connection encoding live in `email_api_client::outbound::jmap`. Here we
//! compose that adapter into the concrete [`JmapApi`] service the dispatch arms
//! call, and provide the [`JmapTokenSource`] that resolves a link's opaque
//! `AccessToken` from the email-link secret store.
//!
//! Unlike Gmail, a JMAP link has no OAuth grant: the whole per-link connection
//! (server URL, login principal, and secret) is serialized into the opaque
//! `jmap1:` access token and stored in OpenBao keyed by `link_id`. The token
//! source reads that string back verbatim; the adapter decodes it and resolves
//! a cached `JmapClient`.

#[cfg(test)]
mod test;

use std::sync::Arc;

use email_api_client::JmapApiClientRepository;
use email_api_client::domain::models::{AccessToken, TokenError, TokenFreshness};
use email_api_client::domain::ports::{AlwaysAllowRateLimiter, ProviderTokenSource};
use email_api_client::domain::service::EmailApiClientServiceImpl;
use models_email::email::service::pubsub::{LinkManagerMessage, LinkManagerSender};
use models_email::service::link::{Link, UserProvider};
use sqlx::PgPool;
use sqs_client::SQS;
use uuid::Uuid;

use crate::outbound::email_link_secrets::{EmailLinkSecretError, EmailLinkSecretStore};

/// JMAP API service composed with email-service infrastructure adapters.
///
/// JMAP enforces no provider-side request budget of its own here, so the rate
/// limiter is the always-allow one; a single shared [`JmapApiClientRepository`]
/// pools JMAP sessions across all links by `(server, principal)`.
pub type JmapApi =
    EmailApiClientServiceImpl<JmapApiClientRepository, JmapTokenSource, AlwaysAllowRateLimiter>;

/// Compose a [`JmapApi`] from the shared repository and a token source.
///
/// Callers pass a clone of one repository so the `JmapClient` cache is shared.
pub fn jmap_api(repository: JmapApiClientRepository, token_source: JmapTokenSource) -> JmapApi {
    JmapApi::new(repository, token_source, AlwaysAllowRateLimiter)
}

/// Resolves a JMAP link's opaque access token from the email-link secret store.
///
/// The stored value is the encoded `jmap1:` connection string; it is returned
/// verbatim as the [`AccessToken`]. A missing secret is treated as
/// reauthorization (the link must be reconnected), with the same edge-triggered
/// `needs_reauth` health transition and notification the Gmail token source
/// uses for a revoked grant. Teardown reads are health-neutral.
#[derive(Clone)]
pub struct JmapTokenSource {
    secrets: Arc<dyn EmailLinkSecretStore>,
    db: PgPool,
    sqs_client: SQS,
}

impl JmapTokenSource {
    /// Build a token source over the configured secret store.
    pub fn new(secrets: Arc<dyn EmailLinkSecretStore>, db: PgPool, sqs_client: SQS) -> Self {
        Self {
            secrets,
            db,
            sqs_client,
        }
    }

    /// Read the stored connection string, mapping store failures onto
    /// [`TokenError`] via [`map_secret_result`].
    async fn load(&self, link_id: Uuid) -> Result<AccessToken, TokenError> {
        map_secret_result(self.secrets.get(link_id).await)
    }

    /// Clear a possibly-set `needs_reauth` flag after a successful read, or mark
    /// it and notify on the first transition after a reauthorization failure.
    async fn record_health(&self, link_id: Uuid, result: &Result<AccessToken, TokenError>) {
        match result {
            Ok(_) => {
                email_db_client::links::update::clear_link_needs_reauth(&self.db, link_id)
                    .await
                    .inspect_err(|error| {
                        tracing::warn!(error=?error, %link_id, "failed to clear needs_reauth after a JMAP secret read");
                    })
                    .ok();
            }
            Err(TokenError::ReauthRequired) => {
                match email_db_client::links::update::set_link_needs_reauth(&self.db, link_id).await
                {
                    // Edge-triggered: notify only on the false->true transition.
                    Ok(true) => {
                        self.sqs_client
                            .enqueue_link_manager_notification(
                                LinkManagerMessage::NotifyReauthRequired { link_id },
                                LinkManagerSender::Event,
                            )
                            .await
                            .inspect_err(|error| {
                                tracing::error!(error=?error, %link_id, "failed to enqueue JMAP reauth notification");
                            })
                            .ok();
                    }
                    Ok(false) => {}
                    Err(error) => {
                        tracing::error!(error=?error, %link_id, "failed to mark JMAP link as needing reauth");
                    }
                }
            }
            // Transient/permanent acquisition failures leave health untouched.
            Err(_) => {}
        }
    }
}

/// Map a secret-store read onto a token outcome. A missing secret is
/// reauthorization (the link must be reconnected); an unavailable store is
/// permanent misconfiguration; a backend failure is transient and retryable.
fn map_secret_result(
    result: Result<String, EmailLinkSecretError>,
) -> Result<AccessToken, TokenError> {
    match result {
        Ok(connection) => Ok(AccessToken::new(connection)),
        Err(EmailLinkSecretError::NotFound) => Err(TokenError::ReauthRequired),
        Err(EmailLinkSecretError::Unavailable) => Err(TokenError::Permanent {
            message: "JMAP secret store is not configured".to_string(),
        }),
        Err(EmailLinkSecretError::Backend) => Err(TokenError::Transient {
            message: "JMAP secret store is temporarily unavailable".to_string(),
        }),
    }
}

fn require_jmap(link: &Link) -> Result<(), TokenError> {
    if link.provider != UserProvider::Jmap {
        return Err(TokenError::Permanent {
            message: "mailbox provider is not JMAP".to_string(),
        });
    }
    Ok(())
}

impl ProviderTokenSource for JmapTokenSource {
    #[tracing::instrument(skip(self), err)]
    async fn get_access_token(
        &self,
        link_id: Uuid,
        _freshness: TokenFreshness,
    ) -> Result<AccessToken, TokenError> {
        let result = self.load(link_id).await;
        self.record_health(link_id, &result).await;
        result
    }

    async fn get_access_token_for_link(
        &self,
        link: &Link,
        _freshness: TokenFreshness,
    ) -> Result<AccessToken, TokenError> {
        require_jmap(link)?;
        let result = self.load(link.id).await;
        self.record_health(link.id, &result).await;
        result
    }

    async fn get_access_token_health_neutral(
        &self,
        link: &Link,
        _freshness: TokenFreshness,
    ) -> Result<AccessToken, TokenError> {
        require_jmap(link)?;
        // Teardown must neither set needs_reauth nor notify the user.
        self.load(link.id).await
    }
}
