//! A thin async JMAP client (RFC 8620 core, RFC 8621 mail, RFC 8621 submission)
//! targeted at Stalwart.
//!
//! The client is deliberately independent of Macro's domain models: it speaks
//! JMAP and returns JMAP-shaped values. The `email_api_client` `outbound/jmap`
//! adapter maps these onto Macro's provider-neutral models, mirroring the
//! `gmail_client` / Outlook split.
//!
//! ## Origin rewriting
//!
//! A JMAP session advertises absolute `apiUrl`/`downloadUrl`/`eventSourceUrl`
//! values built from the server's public hostname. Macro may reach the server
//! on a different origin (for example a private WireGuard address, or a
//! host-split reverse proxy). The client therefore keeps only the *path and
//! query* of each advertised URL and issues every request against the
//! configured base origin.

mod blob;
mod email;
mod error;
mod event_source;
mod mailbox;
mod protocol;
mod session;
mod submission;
mod thread;

#[cfg(test)]
mod test;

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use serde::de::DeserializeOwned;
use url::Url;

pub use email::*;
pub use error::JmapError;
pub use event_source::{EventSourceStream, StateChange};
pub use mailbox::*;
pub use protocol::{Invocation, JmapRequest, JmapResponse, MethodError, SetError, capability};
pub use session::{Account, Session};
pub use submission::*;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The Stalwart session endpoint, relative to the configured base origin.
const SESSION_PATH: &str = "/jmap/session";

/// An authenticated JMAP client bound to one account on one server.
#[derive(Clone)]
pub struct JmapClient {
    http: reqwest::Client,
    base: Url,
    authorization: HeaderValue,
    api_url: String,
    download_url: String,
    upload_url: Option<String>,
    event_source_url: Option<String>,
    account_id: String,
    session_state: Option<String>,
}

impl std::fmt::Debug for JmapClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render the authorization header.
        f.debug_struct("JmapClient")
            .field("base", &self.base.origin().ascii_serialization())
            .field("account_id", &self.account_id)
            .finish_non_exhaustive()
    }
}

impl JmapClient {
    /// Connect with HTTP Basic credentials (username and app password, or a
    /// master-user impersonation principal `target%master`).
    pub async fn connect_basic(
        base_url: &str,
        username: &str,
        password: &str,
    ) -> Result<Self, JmapError> {
        Self::connect_basic_as(base_url, username, password, None).await
    }

    /// Connect with HTTP Basic credentials and operate on a specific account id
    /// rather than the session's primary. Used for admin/service impersonation,
    /// where one credential's session exposes many accounts.
    pub async fn connect_basic_as(
        base_url: &str,
        username: &str,
        password: &str,
        account_id: Option<&str>,
    ) -> Result<Self, JmapError> {
        use base64::Engine as _;
        let raw = format!("{username}:{password}");
        let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
        Self::connect_as(base_url, &format!("Basic {encoded}"), account_id).await
    }

    /// Connect with a bearer token (a Stalwart API key or OAuth access token).
    pub async fn connect_bearer(base_url: &str, token: &str) -> Result<Self, JmapError> {
        Self::connect_bearer_as(base_url, token, None).await
    }

    /// Connect with a bearer token and operate on a specific account id rather
    /// than the session's primary. A Stalwart service/admin API key sees every
    /// mailbox it is granted; pass the target account id to impersonate it.
    pub async fn connect_bearer_as(
        base_url: &str,
        token: &str,
        account_id: Option<&str>,
    ) -> Result<Self, JmapError> {
        Self::connect_as(base_url, &format!("Bearer {token}"), account_id).await
    }

    /// Connect with a pre-formed `Authorization` header value (session primary
    /// account).
    pub async fn connect(base_url: &str, authorization: &str) -> Result<Self, JmapError> {
        Self::connect_as(base_url, authorization, None).await
    }

    /// Connect with a pre-formed `Authorization` header value, binding to
    /// `account_id` when given (it must appear in the session), else the
    /// session primary mail account.
    pub async fn connect_as(
        base_url: &str,
        authorization: &str,
        account_id: Option<&str>,
    ) -> Result<Self, JmapError> {
        let base = Url::parse(base_url)
            .map_err(|e| JmapError::Protocol(format!("invalid base url: {e}")))?;
        let authorization = HeaderValue::from_str(authorization)
            .map_err(|_| JmapError::Protocol("invalid authorization header".into()))?;

        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()?;

        let session_url = rewrite_origin(SESSION_PATH, &base)?;
        let response = http
            .get(&session_url)
            .header(AUTHORIZATION, authorization.clone())
            .send()
            .await?;
        let session: Session = read_json(response).await?;

        if !session.has_capability(capability::MAIL) {
            return Err(JmapError::Protocol(
                "server does not advertise the JMAP mail capability".into(),
            ));
        }
        let account_id = match account_id {
            // Use the requested account verbatim. A Stalwart service/admin key
            // can address a mailbox it is granted even when the session lists
            // only the service account itself (impersonation is not advertised
            // in `accounts`), so membership is not required; the server rejects
            // an account the key may not touch and that surfaces as an error.
            Some(id) => id.to_string(),
            None => session
                .primary_mail_account()
                .ok_or_else(|| JmapError::Protocol("session has no primary mail account".into()))?
                .to_string(),
        };

        Ok(Self {
            http,
            api_url: swap_origin(&session.api_url, &base)?,
            download_url: swap_origin(&session.download_url, &base)?,
            upload_url: match session.upload_url {
                Some(ref u) => Some(swap_origin(u, &base)?),
                None => None,
            },
            event_source_url: match session.event_source_url {
                Some(ref u) => Some(swap_origin(u, &base)?),
                None => None,
            },
            session_state: session.state,
            account_id,
            base,
            authorization,
        })
    }

    /// The primary mail account id this client is bound to.
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// The EventSource push URL, origin-rewritten to the base, if offered.
    pub fn event_source_url(&self) -> Option<&str> {
        self.event_source_url.as_deref()
    }

    /// The session state string observed at connect time.
    pub fn session_state(&self) -> Option<&str> {
        self.session_state.as_deref()
    }

    /// Issue a batched JMAP request and return the raw response envelope.
    pub(crate) async fn call(
        &self,
        using: &[&str],
        method_calls: Vec<Invocation>,
    ) -> Result<JmapResponse, JmapError> {
        let body = JmapRequest {
            using: using.to_vec(),
            method_calls,
        };
        let response = self
            .http
            .post(&self.api_url)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .json(&body)
            .send()
            .await?;
        read_json(response).await
    }

    /// Issue a single method call and deserialize its result, mapping a method
    /// `"error"` invocation into [`JmapError::Method`].
    pub(crate) async fn call_single<T: DeserializeOwned>(
        &self,
        using: &[&str],
        name: &'static str,
        args: serde_json::Value,
    ) -> Result<T, JmapError> {
        let call_id = "0".to_string();
        let response = self
            .call(using, vec![Invocation(name, args, call_id.clone())])
            .await?;
        single_result(&response, &call_id)
    }
}

/// Extract one method result by call id, surfacing method errors.
pub(crate) fn single_result<T: DeserializeOwned>(
    response: &JmapResponse,
    call_id: &str,
) -> Result<T, JmapError> {
    let invocation = response
        .method_responses
        .iter()
        .find(|inv| inv.2 == call_id)
        .ok_or_else(|| JmapError::Protocol(format!("no response for call id {call_id}")))?;

    if invocation.0 == "error" {
        let err: MethodError = serde_json::from_value(invocation.1.clone())
            .map_err(|e| JmapError::Protocol(format!("malformed error invocation: {e}")))?;
        return Err(JmapError::Method {
            error_type: err.error_type,
            description: err.description.map(|d| error::sanitize_error_body(&d)),
        });
    }

    serde_json::from_value(invocation.1.clone())
        .map_err(|e| JmapError::Protocol(format!("malformed {} result: {e}", invocation.0)))
}

/// Read a reqwest response as JSON, mapping transport/HTTP failures.
async fn read_json<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, JmapError> {
    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(JmapError::Unauthorized);
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(JmapError::Http {
            status: status.as_u16(),
            body: error::sanitize_error_body(&body),
        });
    }
    let text = response.text().await?;
    serde_json::from_str(&text)
        .map_err(|e| JmapError::Protocol(format!("malformed JMAP response: {e}")))
}

/// Rebuild an advertised absolute URL against the base origin, keeping the rest
/// of the string byte-for-byte.
///
/// The session's `downloadUrl`/`eventSourceUrl` are RFC 6570-style templates
/// (`.../{accountId}/{blobId}/{name}?accept={type}`). Parsing them with
/// [`Url`] would percent-encode the `{}` placeholders and break later
/// substitution, so the swap is done on the raw string: only the
/// `scheme://authority` prefix is replaced.
fn swap_origin(advertised: &str, base: &Url) -> Result<String, JmapError> {
    let base_origin = base.origin();
    if !base_origin.is_tuple() {
        return Err(JmapError::Protocol("base url has no network origin".into()));
    }
    let base_origin = base_origin.ascii_serialization();

    let rest = match advertised.find("://") {
        Some(scheme_end) => {
            let after_scheme = &advertised[scheme_end + 3..];
            match after_scheme.find('/') {
                Some(path_start) => &after_scheme[path_start..],
                None => "/",
            }
        }
        // Already origin-relative.
        None if advertised.starts_with('/') => advertised,
        None => {
            return Err(JmapError::Protocol(
                "advertised url is neither absolute nor origin-relative".into(),
            ));
        }
    };
    Ok(format!("{base_origin}{rest}"))
}

/// Join a path (and optional query) onto the base origin.
fn rewrite_origin(path_and_query: &str, base: &Url) -> Result<String, JmapError> {
    let mut out = base.clone();
    out.set_path("");
    out.set_query(None);
    let joined = out
        .join(path_and_query)
        .map_err(|e| JmapError::Protocol(format!("cannot build request url: {e}")))?;
    Ok(joined.to_string())
}
