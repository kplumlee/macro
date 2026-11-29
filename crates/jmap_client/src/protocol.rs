//! JMAP request/response envelope (RFC 8620 section 3.3).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Well-known capability URIs used by this client.
pub mod capability {
    /// RFC 8620 core.
    pub const CORE: &str = "urn:ietf:params:jmap:core";
    /// RFC 8621 mail.
    pub const MAIL: &str = "urn:ietf:params:jmap:mail";
    /// RFC 8621 submission.
    pub const SUBMISSION: &str = "urn:ietf:params:jmap:submission";
}

/// One method call in a request: `[name, arguments, callId]`.
#[derive(Debug, Clone, Serialize)]
pub struct Invocation(pub &'static str, pub Value, pub String);

/// A batched JMAP request.
#[derive(Debug, Clone, Serialize)]
pub struct JmapRequest<'a> {
    /// Capability URIs the request relies on.
    pub using: Vec<&'a str>,
    /// The ordered method calls.
    #[serde(rename = "methodCalls")]
    pub method_calls: Vec<Invocation>,
}

/// One method response: `[name, result, callId]`. `name` is `"error"` when the
/// method failed.
#[derive(Debug, Clone, Deserialize)]
pub struct ResponseInvocation(pub String, pub Value, pub String);

/// A batched JMAP response.
#[derive(Debug, Clone, Deserialize)]
pub struct JmapResponse {
    /// The ordered method responses, paired to the request by call id.
    #[serde(rename = "methodResponses")]
    pub method_responses: Vec<ResponseInvocation>,
    /// The session state at the time the request was served.
    #[serde(rename = "sessionState", default)]
    pub session_state: Option<String>,
}

/// The `{type, description}` body of a JMAP method `"error"` invocation.
#[derive(Debug, Clone, Deserialize)]
pub struct MethodError {
    /// The error type token (e.g. `invalidArguments`, `cannotCalculateChanges`).
    #[serde(rename = "type")]
    pub error_type: String,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
}

/// A per-object failure inside a `/set` response.
#[derive(Debug, Clone, Deserialize)]
pub struct SetError {
    /// The SetError type (e.g. `notFound`, `invalidProperties`, `overQuota`).
    #[serde(rename = "type")]
    pub error_type: String,
    /// Optional human-readable description.
    #[serde(default)]
    pub description: Option<String>,
}
