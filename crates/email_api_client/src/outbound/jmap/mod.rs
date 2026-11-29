//! Stalwart JMAP outbound adapter.
//!
//! The pure JMAP <-> Macro mapping layer lives in [`convert`]. This module holds
//! the capability-port trait implementations (the JMAP form of
//! `EmailApiClientRepository`), the per-link connection decoding
//! ([`connection`]), and the `JmapClient` cache keyed by the non-secret
//! `(server, principal)` so a mailbox's JMAP session is established once rather
//! than per call.

pub mod connection;
pub mod convert;

mod attachments;
mod blocklist;
mod contacts;
pub mod gateway;
mod labels;
mod messages;
mod send;
mod subscription;
mod sync;

#[cfg(test)]
mod live_test;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use jmap_client::{JmapClient, JmapError, Mailbox};

use crate::domain::models::{AccessToken, EmailApiError, FolderRole, RateLimitOrigin};

pub use connection::{JmapAuthKind, JmapConnection};

/// Maximum ids to request in one JMAP `Email/changes` or `Email/query` page.
pub(crate) const PAGE_LIMIT_CAP: u32 = 500;

/// A resolved, cached JMAP connection: the wire client plus the mailbox role
/// map derived from it at connect time.
#[derive(Clone)]
struct CachedMailbox {
    client: JmapClient,
    #[allow(dead_code)]
    mailboxes: Arc<Vec<Mailbox>>,
    roles: Arc<BTreeMap<String, FolderRole>>,
}

impl CachedMailbox {
    /// The id of the first mailbox carrying `role`, if the account has one.
    fn mailbox_for_role(&self, role: FolderRole) -> Option<String> {
        self.roles
            .iter()
            .find(|(_, r)| **r == role)
            .map(|(id, _)| id.clone())
    }
}

/// JMAP-backed implementation of the email API capability ports.
///
/// One repository serves every JMAP link. Because each link lives on its own
/// server with its own credential, the per-link connection travels inside the
/// opaque `AccessToken` (see [`connection`]); this repository decodes it and
/// resolves a `JmapClient` through a cache keyed by the non-secret
/// `(server, principal)`.
#[derive(Clone, Default)]
pub struct JmapApiClientRepository {
    cache: Arc<Mutex<HashMap<(String, String), CachedMailbox>>>,
}

impl JmapApiClientRepository {
    /// Create an empty repository with no cached connections.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve (and cache) the `JmapClient` for an access token.
    async fn connect(&self, token: &AccessToken) -> Result<CachedMailbox, EmailApiError> {
        let conn = JmapConnection::decode(token.expose_secret())?;
        let key = conn.cache_key();
        if let Some(cached) = self
            .cache
            .lock()
            .expect("jmap client cache mutex is not poisoned")
            .get(&key)
            .cloned()
        {
            return Ok(cached);
        }
        let client = match conn.kind {
            JmapAuthKind::Basic => {
                JmapClient::connect_basic_as(
                    &conn.server_url,
                    &conn.auth_principal,
                    &conn.secret,
                    conn.account_id.as_deref(),
                )
                .await
            }
            JmapAuthKind::ApiKey => {
                JmapClient::connect_bearer_as(
                    &conn.server_url,
                    &conn.secret,
                    conn.account_id.as_deref(),
                )
                .await
            }
        }
        .map_err(map_jmap_error)?;
        let mailboxes = client.list_mailboxes().await.map_err(map_jmap_error)?;
        let roles = Arc::new(convert::role_map(&mailboxes));
        let cached = CachedMailbox {
            client,
            mailboxes: Arc::new(mailboxes),
            roles,
        };
        self.cache
            .lock()
            .expect("jmap client cache mutex is not poisoned")
            .insert(key, cached.clone());
        Ok(cached)
    }

    /// Drop the cached client for a token: after a rejected credential, or a
    /// mailbox-set change that invalidates the cached role map.
    fn evict(&self, token: &AccessToken) {
        if let Ok(conn) = JmapConnection::decode(token.expose_secret()) {
            self.cache
                .lock()
                .expect("jmap client cache mutex is not poisoned")
                .remove(&conn.cache_key());
        }
    }

    /// Evict the cached client when an error means the credential was rejected,
    /// so the next call rebuilds it from the (possibly rotated) token.
    fn note_error(&self, token: &AccessToken, error: &EmailApiError) {
        if matches!(error, EmailApiError::AuthRequired) {
            self.evict(token);
        }
    }
}

/// Map a JMAP wire error onto the provider-neutral [`EmailApiError`].
pub(crate) fn map_jmap_error(error: JmapError) -> EmailApiError {
    match error {
        JmapError::Unauthorized => EmailApiError::AuthRequired,
        JmapError::Transport(message) => EmailApiError::Transient {
            message: format!("JMAP transport error: {message}"),
        },
        JmapError::Http { status, body } => match status {
            401 | 403 => EmailApiError::AuthRequired,
            404 => EmailApiError::NotFound,
            409 => EmailApiError::Conflict,
            429 => EmailApiError::RateLimited {
                retry_after: None,
                origin: RateLimitOrigin::Provider { concurrency: false },
            },
            500..=599 => EmailApiError::Transient {
                message: format!("JMAP HTTP {status}: {body}"),
            },
            _ => EmailApiError::Permanent {
                message: format!("JMAP HTTP {status}: {body}"),
            },
        },
        JmapError::Method {
            error_type,
            description,
        } => map_typed_error(&error_type, description.as_deref(), "method"),
        JmapError::Set {
            error_type,
            description,
        } => map_typed_error(&error_type, description.as_deref(), "set"),
        JmapError::Protocol(message) => EmailApiError::Permanent {
            message: format!("JMAP protocol error: {message}"),
        },
    }
}

fn map_typed_error(error_type: &str, description: Option<&str>, kind: &str) -> EmailApiError {
    let detail = description
        .map(|d| format!("{error_type}: {d}"))
        .unwrap_or_else(|| error_type.to_string());
    match error_type {
        "cannotCalculateChanges" => EmailApiError::OutdatedCursor,
        "forbidden" => EmailApiError::Forbidden,
        "notFound" => EmailApiError::NotFound,
        "rateLimit" | "limit" | "serverUnavailable" | "serverPartialFail" => {
            EmailApiError::Transient {
                message: format!("JMAP {kind} error {detail}"),
            }
        }
        _ => EmailApiError::Permanent {
            message: format!("JMAP {kind} error {detail}"),
        },
    }
}
