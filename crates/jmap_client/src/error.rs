//! Error type for the JMAP client, with email-address redaction so provider
//! error bodies never carry mailbox identities into logs.

use std::sync::LazyLock;

use regex::Regex;

const MAX_ERROR_BODY_LEN: usize = 1024;

static EMAIL_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}").unwrap());

/// Redact email addresses from a provider error body and cap its length.
pub(crate) fn sanitize_error_body(body: &str) -> String {
    let redacted = EMAIL_REGEX.replace_all(body, "[REDACTED_EMAIL]");
    let trimmed = redacted.trim();
    if trimmed.len() <= MAX_ERROR_BODY_LEN {
        trimmed.to_string()
    } else {
        let mut end = MAX_ERROR_BODY_LEN;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}

/// A failure talking to a JMAP server.
#[derive(Debug, thiserror::Error)]
pub enum JmapError {
    /// The request never completed (DNS, connect, TLS, timeout, read).
    #[error("JMAP transport error: {0}")]
    Transport(String),

    /// The server rejected the credential (HTTP 401/403).
    #[error("JMAP authentication rejected")]
    Unauthorized,

    /// The server returned a non-success HTTP status.
    #[error("JMAP HTTP {status}: {body}")]
    Http {
        /// HTTP status code.
        status: u16,
        /// Sanitized response body.
        body: String,
    },

    /// A JMAP method returned an error invocation (`["error", {type}, id]`).
    #[error("JMAP method error '{error_type}'{}", .description.as_ref().map(|d| format!(": {d}")).unwrap_or_default())]
    Method {
        /// The JMAP error type (e.g. `cannotCalculateChanges`, `invalidArguments`).
        error_type: String,
        /// Optional server-supplied description (sanitized).
        description: Option<String>,
    },

    /// A `/set` call reported a per-object failure (`notCreated`/`notUpdated`/...).
    #[error("JMAP set error '{error_type}'{}", .description.as_ref().map(|d| format!(": {d}")).unwrap_or_default())]
    Set {
        /// The JMAP SetError type (e.g. `notFound`, `invalidProperties`, `overQuota`).
        error_type: String,
        /// Optional server-supplied description (sanitized).
        description: Option<String>,
    },

    /// The response was not shaped the way the protocol requires.
    #[error("JMAP protocol error: {0}")]
    Protocol(String),
}

impl JmapError {
    /// Whether the failure is plausibly transient and worth retrying.
    pub fn is_transient(&self) -> bool {
        match self {
            JmapError::Transport(_) => true,
            JmapError::Http { status, .. } => *status >= 500 || *status == 429,
            JmapError::Method { error_type, .. } => {
                matches!(
                    error_type.as_str(),
                    "serverUnavailable" | "limit" | "rateLimit"
                )
            }
            _ => false,
        }
    }

    /// Whether the credential must be re-supplied before retrying.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, JmapError::Unauthorized)
    }
}

impl From<reqwest::Error> for JmapError {
    fn from(err: reqwest::Error) -> Self {
        JmapError::Transport(sanitize_error_body(&err.to_string()))
    }
}
