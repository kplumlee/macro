//! Per-link JMAP mailbox secret storage.
//!
//! A JMAP link is not an OAuth grant: there is no refresh token the
//! authentication service can mint on demand. Its credential (an app password
//! or Stalwart API key, encoded together with the server URL and login
//! principal into the opaque `jmap1:` connection string) has to be stored
//! somewhere the token source can read back by `link_id`. Per the design
//! (section 4) that store is OpenBao, keyed by `link_id`; the stored value is
//! the whole `jmap1:` string produced by
//! `email_api_client::outbound::jmap::connection::JmapConnection::encode`, which
//! the token source hands to the adapter verbatim as the `AccessToken`.
//!
//! The generated `openbao_client` KV calls address a mount named `passwords`.
//! Email-link secrets therefore live in a dedicated OpenBao **namespace**
//! (`email-links`) whose KV v2 mount is named `passwords`, so the existing
//! read/write/destroy calls reach it with `X-Vault-Namespace: email-links`.
//! Authentication is a pre-issued, least-privilege **static service token**
//! (`EMAIL_LINKS_OPENBAO_TOKEN`), not the per-team JWT login `crates/passwords`
//! uses. See `docs/architecture/email-jmap-provider.md` section 4 and 10.

use std::sync::Arc;
use std::time::Duration;

use openbao_client::{Cause, OpenBaoClient, SecretString, Session};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The OpenBao namespace that isolates email-link secrets. Its KV v2 mount is
/// named `passwords` so the generated `openbao_client` KV calls address it.
const EMAIL_LINKS_NAMESPACE: &str = "email-links";

/// Advisory lease for the static-token session; a static token's real lifetime
/// is governed by OpenBao, and this value is never used for renewal.
const STATIC_SESSION_LEASE: Duration = Duration::from_secs(3600);

/// A failure reading or writing a per-link JMAP secret.
#[derive(Debug, thiserror::Error)]
pub enum EmailLinkSecretError {
    /// No secret is stored for this link (the mailbox was never linked, or its
    /// secret was removed). Surfaced to the token source as reauthorization.
    #[error("no stored secret for the link")]
    NotFound,
    /// The secret store is not configured in this environment.
    #[error("the email-link secret store is not configured")]
    Unavailable,
    /// The store rejected or could not serve the request (auth/policy denied,
    /// CAS fence, or transport). Never carries the provider's message.
    #[error("email-link secret store is temporarily unavailable")]
    Backend,
}

/// Storage for per-link JMAP mailbox secrets, keyed by `link_id`.
///
/// Object-safe so the concrete [`super::email_api::JmapTokenSource`] type is
/// fixed regardless of whether OpenBao is configured; absent configuration it
/// holds an [`UnavailableEmailLinkSecrets`].
#[async_trait::async_trait]
pub trait EmailLinkSecretStore: Send + Sync + 'static {
    /// Read the stored `jmap1:` connection string for a link.
    async fn get(&self, link_id: Uuid) -> Result<String, EmailLinkSecretError>;
    /// Store (creating or overwriting) the connection string for a link.
    async fn put(&self, link_id: Uuid, value: &str) -> Result<(), EmailLinkSecretError>;
    /// Remove the stored secret for a link; a missing secret is already removed.
    async fn delete(&self, link_id: Uuid) -> Result<(), EmailLinkSecretError>;
}

/// The KV payload: just the opaque connection string. A struct (not a bare
/// string) so the stored JSON object has a stable, named field.
#[derive(Serialize, Deserialize)]
struct StoredConnection {
    connection: String,
}

/// OpenBao-backed store using a static, namespace-scoped service token.
pub struct OpenBaoEmailLinkSecrets {
    api: OpenBaoClient,
    token: SecretString,
}

impl OpenBaoEmailLinkSecrets {
    /// Build the store from the OpenBao address and a pre-issued service token
    /// bound to the `email-links` namespace policy.
    pub fn new(address: &str, token: String) -> Result<Self, EmailLinkSecretError> {
        let api = OpenBaoClient::new(address).map_err(|_| EmailLinkSecretError::Backend)?;
        Ok(Self {
            api,
            token: SecretString::new(token),
        })
    }

    /// A fresh session wrapping the static token; building one performs no I/O.
    fn session(&self) -> Session {
        Session::from_static_token(
            self.token.clone(),
            EMAIL_LINKS_NAMESPACE.to_string(),
            STATIC_SESSION_LEASE,
        )
    }
}

fn backend(error: openbao_client::Error) -> EmailLinkSecretError {
    // The cause is a safe category; provider messages are never logged here.
    tracing::warn!(cause = ?error.cause(), "email-link secret store operation failed");
    EmailLinkSecretError::Backend
}

#[async_trait::async_trait]
impl EmailLinkSecretStore for OpenBaoEmailLinkSecrets {
    #[tracing::instrument(skip(self), err, name = "email_link_secrets.get", fields(%link_id))]
    async fn get(&self, link_id: Uuid) -> Result<String, EmailLinkSecretError> {
        let session = self.session();
        let path = link_id.to_string();
        let stored: StoredConnection =
            self.api
                .read(&session, &path, None, None)
                .await
                .map_err(|error| match error.cause() {
                    Cause::NotFound => EmailLinkSecretError::NotFound,
                    _ => backend(error),
                })?;
        Ok(stored.connection)
    }

    #[tracing::instrument(skip(self, value), err, name = "email_link_secrets.put", fields(%link_id))]
    async fn put(&self, link_id: Uuid, value: &str) -> Result<(), EmailLinkSecretError> {
        let session = self.session();
        let path = link_id.to_string();
        // The KV mount requires check-and-set: fence the write on the current
        // version (0 for a first write).
        let cas = match self.api.metadata(&session, &path, None).await {
            Ok(metadata) => metadata.current_version,
            Err(error) if error.cause() == Cause::NotFound => 0,
            Err(error) => return Err(backend(error)),
        };
        let stored = StoredConnection {
            connection: value.to_string(),
        };
        self.api
            .write(&session, &path, cas, &stored, None)
            .await
            .map_err(backend)?;
        Ok(())
    }

    #[tracing::instrument(skip(self), err, name = "email_link_secrets.delete", fields(%link_id))]
    async fn delete(&self, link_id: Uuid) -> Result<(), EmailLinkSecretError> {
        let session = self.session();
        let path = link_id.to_string();
        let metadata = match self.api.metadata(&session, &path, None).await {
            Ok(metadata) => metadata,
            Err(error) if error.cause() == Cause::NotFound => return Ok(()),
            Err(error) => return Err(backend(error)),
        };
        let versions: Vec<u64> = metadata
            .versions
            .keys()
            .filter_map(|version| version.parse().ok())
            .collect();
        if !versions.is_empty() {
            self.api
                .destroy_versions(&session, &path, versions, None)
                .await
                .map_err(backend)?;
        }
        Ok(())
    }
}

/// Store used when OpenBao is not configured: every operation fails as
/// unavailable, exactly like `crates/passwords`' `UnavailableProvider`.
pub struct UnavailableEmailLinkSecrets;

#[async_trait::async_trait]
impl EmailLinkSecretStore for UnavailableEmailLinkSecrets {
    async fn get(&self, _link_id: Uuid) -> Result<String, EmailLinkSecretError> {
        Err(EmailLinkSecretError::Unavailable)
    }
    async fn put(&self, _link_id: Uuid, _value: &str) -> Result<(), EmailLinkSecretError> {
        Err(EmailLinkSecretError::Unavailable)
    }
    async fn delete(&self, _link_id: Uuid) -> Result<(), EmailLinkSecretError> {
        Err(EmailLinkSecretError::Unavailable)
    }
}

/// Resolve the configured email-link secret store. When the OpenBao address and
/// token are both present and non-empty, the OpenBao store is used; otherwise
/// the service composes with an [`UnavailableEmailLinkSecrets`], leaving JMAP
/// links inoperable rather than failing startup (the same posture Passwords
/// takes without its OpenBao config).
pub fn from_config(address: Option<&str>, token: Option<&str>) -> Arc<dyn EmailLinkSecretStore> {
    match (address, token) {
        (Some(address), Some(token)) if !address.trim().is_empty() && !token.trim().is_empty() => {
            match OpenBaoEmailLinkSecrets::new(address, token.to_string()) {
                Ok(store) => Arc::new(store),
                Err(_) => {
                    tracing::error!(
                        "invalid OpenBao configuration for email-link secrets; JMAP links disabled"
                    );
                    Arc::new(UnavailableEmailLinkSecrets)
                }
            }
        }
        (None, None) => {
            // No OpenBao config at all: JMAP links are intentionally inert.
            Arc::new(UnavailableEmailLinkSecrets)
        }
        // Exactly one of address/token present (or one blank) is a misconfig:
        // make it loud, but keep the other providers running rather than
        // failing startup over a JMAP-only setting.
        _ => {
            tracing::error!(
                has_address = address.map(|a| !a.trim().is_empty()).unwrap_or(false),
                has_token = token.map(|t| !t.trim().is_empty()).unwrap_or(false),
                "partial OpenBao config for email-link secrets (need both OPENBAO_ADDRESS and EMAIL_LINKS_OPENBAO_TOKEN); JMAP links disabled"
            );
            Arc::new(UnavailableEmailLinkSecrets)
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! An in-memory store for unit tests.
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// In-memory email-link secret store for tests.
    #[derive(Default)]
    pub(crate) struct InMemoryEmailLinkSecrets {
        secrets: Mutex<HashMap<Uuid, String>>,
    }

    #[async_trait::async_trait]
    impl EmailLinkSecretStore for InMemoryEmailLinkSecrets {
        async fn get(&self, link_id: Uuid) -> Result<String, EmailLinkSecretError> {
            self.secrets
                .lock()
                .expect("mutex not poisoned")
                .get(&link_id)
                .cloned()
                .ok_or(EmailLinkSecretError::NotFound)
        }
        async fn put(&self, link_id: Uuid, value: &str) -> Result<(), EmailLinkSecretError> {
            self.secrets
                .lock()
                .expect("mutex not poisoned")
                .insert(link_id, value.to_string());
            Ok(())
        }
        async fn delete(&self, link_id: Uuid) -> Result<(), EmailLinkSecretError> {
            self.secrets
                .lock()
                .expect("mutex not poisoned")
                .remove(&link_id);
            Ok(())
        }
    }
}
