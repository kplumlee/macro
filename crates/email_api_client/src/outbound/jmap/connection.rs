//! The per-link JMAP connection carried inside the opaque `AccessToken`.
//!
//! A JMAP link is not an OAuth grant: there is no refresh token, and the whole
//! connection (server, login principal, secret) is per-link, so the provider
//! repository cannot bind one server at construction time the way the Gmail and
//! Outlook adapters do. Instead the token source serializes the connection into
//! the opaque `AccessToken` string, and the shared repository decodes it and
//! resolves a cached `JmapClient`. The secret travels inside the token; the
//! `AccessToken` `Debug` is redacted, and [`JmapConnection`]'s is too, so the
//! secret never reaches a log.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

use crate::domain::models::EmailApiError;

/// How a JMAP link authenticates to its Stalwart server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JmapAuthKind {
    /// HTTP Basic (`principal:secret`). The principal may be a master-user
    /// impersonation login (`target%master`).
    Basic,
    /// HTTP Bearer: a Stalwart API key.
    ApiKey,
}

/// A JMAP link's complete connection, encoded into the opaque access token.
#[derive(Clone, Serialize, Deserialize)]
pub struct JmapConnection {
    /// The JMAP server base origin (e.g. `https://mail.example.test`).
    #[serde(rename = "s")]
    pub server_url: String,
    /// The login principal: the mailbox address, or `target%master` for an
    /// admin/delegated link. Non-secret link-row data.
    #[serde(rename = "p")]
    pub auth_principal: String,
    /// Which HTTP authentication scheme to use.
    #[serde(rename = "k")]
    pub kind: JmapAuthKind,
    /// The app password or API key. Secret.
    #[serde(rename = "secret")]
    pub secret: String,
    /// For an admin/service link, the Stalwart account id to operate on (the
    /// credential's session exposes many accounts). `None` uses the session
    /// primary. Non-secret.
    #[serde(rename = "a", default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// Version tag so the token format can evolve without ambiguity.
const TOKEN_PREFIX: &str = "jmap1:";

impl JmapConnection {
    /// Encode the connection into the opaque `AccessToken` string value.
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("JmapConnection serializes to JSON");
        format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(json))
    }

    /// Decode a connection previously produced by [`JmapConnection::encode`].
    pub fn decode(token: &str) -> Result<Self, EmailApiError> {
        let body = token
            .strip_prefix(TOKEN_PREFIX)
            .ok_or_else(|| EmailApiError::Permanent {
                message: "JMAP access token has an unrecognized format".to_string(),
            })?;
        let bytes = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| EmailApiError::Permanent {
                message: "JMAP access token is not valid base64".to_string(),
            })?;
        serde_json::from_slice(&bytes).map_err(|_| EmailApiError::Permanent {
            message: "JMAP access token payload is malformed".to_string(),
        })
    }

    /// The non-secret cache key for the client pool. The impersonated account
    /// id (when present) is folded in so two admin links on one credential but
    /// different target accounts never share a cached client.
    pub fn cache_key(&self) -> (String, String) {
        let principal = match &self.account_id {
            Some(account) => format!("{}#{account}", self.auth_principal),
            None => self.auth_principal.clone(),
        };
        (self.server_url.clone(), principal)
    }

    /// The target mailbox address, stripping any `%master` impersonation suffix.
    pub fn target_address(&self) -> &str {
        self.auth_principal
            .split('%')
            .next()
            .unwrap_or(&self.auth_principal)
    }
}

impl std::fmt::Debug for JmapConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JmapConnection")
            .field("server_url", &self.server_url)
            .field("auth_principal", &self.auth_principal)
            .field("kind", &self.kind)
            .field("account_id", &self.account_id)
            .field("secret", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn token_round_trips() {
        let conn = JmapConnection {
            server_url: "https://mail.example.test".to_string(),
            auth_principal: "user@example.test".to_string(),
            kind: JmapAuthKind::Basic,
            secret: "app-password".to_string(),
            account_id: None,
        };
        let decoded = JmapConnection::decode(&conn.encode()).expect("decode");
        assert_eq!(decoded.server_url, conn.server_url);
        assert_eq!(decoded.auth_principal, conn.auth_principal);
        assert_eq!(decoded.kind, JmapAuthKind::Basic);
        assert_eq!(decoded.secret, conn.secret);
    }

    #[test]
    fn debug_hides_secret() {
        let conn = JmapConnection {
            server_url: "https://mail.example.test".to_string(),
            auth_principal: "user@example.test".to_string(),
            kind: JmapAuthKind::ApiKey,
            secret: "super-secret-key".to_string(),
            account_id: None,
        };
        let rendered = format!("{conn:?}");
        assert!(!rendered.contains("super-secret-key"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn target_address_strips_master() {
        let conn = JmapConnection {
            server_url: "s".to_string(),
            auth_principal: "target@example.test%admin".to_string(),
            kind: JmapAuthKind::Basic,
            secret: "x".to_string(),
            account_id: None,
        };
        assert_eq!(conn.target_address(), "target@example.test");
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(JmapConnection::decode("not-a-jmap-token").is_err());
        assert!(JmapConnection::decode("jmap1:@@@@").is_err());
    }
}
