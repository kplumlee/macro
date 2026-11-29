//! `Identity/get` and `EmailSubmission/set` (RFC 8621 sections 6-7). Sending a
//! message submits an already-created email for delivery under an identity.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::sanitize_error_body;
use crate::protocol::{SetError, capability};
use crate::{JmapClient, JmapError};

/// A JMAP submission identity (a send-as address).
#[derive(Debug, Clone, Deserialize)]
pub struct Identity {
    /// Opaque identity id, referenced by `EmailSubmission`.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: Option<String>,
    /// The address mail is sent from.
    pub email: String,
}

#[derive(Debug, Clone, Deserialize)]
struct IdentityGetResponse {
    list: Vec<Identity>,
}

#[derive(Debug, Clone, Deserialize)]
struct SubmissionSetResponse {
    #[serde(default)]
    created: std::collections::BTreeMap<String, Value>,
    #[serde(rename = "notCreated", default)]
    not_created: std::collections::BTreeMap<String, SetError>,
}

impl JmapClient {
    /// List submission identities for the bound account.
    pub async fn get_identities(&self) -> Result<Vec<Identity>, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": Value::Null,
        });
        let result: IdentityGetResponse = self
            .call_single(
                &[capability::CORE, capability::SUBMISSION],
                "Identity/get",
                args,
            )
            .await?;
        Ok(result.list)
    }

    /// The identity whose address matches `address` (case-insensitive), if any.
    pub async fn identity_for_address(&self, address: &str) -> Result<Option<Identity>, JmapError> {
        let wanted = address.to_ascii_lowercase();
        Ok(self
            .get_identities()
            .await?
            .into_iter()
            .find(|identity| identity.email.to_ascii_lowercase() == wanted))
    }

    /// Submit an existing email for delivery and, on success, clear its `$draft`
    /// flag and move it from Drafts to Sent in the same request. Returns the
    /// submission id.
    pub async fn submit_email(
        &self,
        email_id: &str,
        identity_id: &str,
        drafts_mailbox_id: &str,
        sent_mailbox_id: &str,
    ) -> Result<String, JmapError> {
        let mut patch = serde_json::Map::new();
        patch.insert("keywords/$draft".to_string(), Value::Null);
        patch.insert(format!("mailboxIds/{drafts_mailbox_id}"), Value::Null);
        patch.insert(format!("mailboxIds/{sent_mailbox_id}"), Value::Bool(true));
        let mut on_success_map = serde_json::Map::new();
        on_success_map.insert("#sub".to_string(), Value::Object(patch));
        let on_success = Value::Object(on_success_map);
        let args = json!({
            "accountId": self.account_id(),
            "create": {
                "sub": { "emailId": email_id, "identityId": identity_id }
            },
            "onSuccessUpdateEmail": on_success,
        });
        let result: SubmissionSetResponse = self
            .call_single(
                &[capability::CORE, capability::MAIL, capability::SUBMISSION],
                "EmailSubmission/set",
                args,
            )
            .await?;
        if let Some(err) = result.not_created.get("sub") {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        result
            .created
            .get("sub")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| JmapError::Protocol("EmailSubmission/set created no id".into()))
    }
}
