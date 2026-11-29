//! `Mailbox/*` methods (RFC 8621 section 2). In JMAP a Mailbox is both a folder
//! and a label: system folders carry a `role`, user labels are role-less.

use serde::Deserialize;
use serde_json::json;

use crate::error::sanitize_error_body;
use crate::protocol::{SetError, capability};
use crate::{JmapClient, JmapError};

/// A JMAP mailbox.
#[derive(Debug, Clone, Deserialize)]
pub struct Mailbox {
    /// Opaque, account-scoped identifier.
    pub id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Well-known role (`inbox`, `sent`, `drafts`, `trash`, `junk`, `archive`),
    /// or `None` for a user label / unclassified folder.
    #[serde(default)]
    pub role: Option<String>,
    /// Parent mailbox id, when nested.
    #[serde(rename = "parentId", default)]
    pub parent_id: Option<String>,
    /// Count of emails the server last reported in the mailbox.
    #[serde(rename = "totalEmails", default)]
    pub total_emails: Option<u32>,
    /// Count of unread emails, when requested.
    #[serde(rename = "unreadEmails", default)]
    pub unread_emails: Option<u32>,
}

/// The default `Mailbox` properties this client requests.
pub const MAILBOX_PROPERTIES: &[&str] = &[
    "id",
    "name",
    "role",
    "parentId",
    "totalEmails",
    "unreadEmails",
];

#[derive(Debug, Clone, Deserialize)]
struct MailboxGetResponse {
    state: Option<String>,
    list: Vec<Mailbox>,
}

#[derive(Debug, Clone, Deserialize)]
struct MailboxSetResponse {
    #[serde(default)]
    created: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(rename = "notCreated", default)]
    not_created: std::collections::BTreeMap<String, SetError>,
    #[serde(rename = "notDestroyed", default)]
    not_destroyed: std::collections::BTreeMap<String, SetError>,
}

impl JmapClient {
    /// List every mailbox in the bound account.
    pub async fn list_mailboxes(&self) -> Result<Vec<Mailbox>, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": serde_json::Value::Null,
            "properties": MAILBOX_PROPERTIES,
        });
        let result: MailboxGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Mailbox/get", args)
            .await?;
        Ok(result.list)
    }

    /// Fetch specific mailboxes by id.
    pub async fn get_mailboxes(&self, ids: &[&str]) -> Result<Vec<Mailbox>, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": ids,
            "properties": MAILBOX_PROPERTIES,
        });
        let result: MailboxGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Mailbox/get", args)
            .await?;
        Ok(result.list)
    }

    /// Current `Mailbox` type state, used as a change token for folders/labels.
    pub async fn mailbox_state(&self) -> Result<Option<String>, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": [],
            "properties": ["id"],
        });
        let result: MailboxGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Mailbox/get", args)
            .await?;
        Ok(result.state)
    }

    /// Create a user label (a role-less mailbox) and return its id.
    pub async fn create_label(&self, name: &str) -> Result<String, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "create": { "new": { "name": name } },
        });
        let result: MailboxSetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Mailbox/set", args)
            .await?;
        if let Some(err) = result.not_created.get("new") {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        result
            .created
            .get("new")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| JmapError::Protocol("Mailbox/set created no id".into()))
    }

    /// Destroy a mailbox (used to delete a user label).
    pub async fn destroy_mailbox(&self, id: &str) -> Result<(), JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "destroy": [id],
            "onDestroyRemoveEmails": true,
        });
        let result: MailboxSetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Mailbox/set", args)
            .await?;
        if let Some(err) = result.not_destroyed.get(id) {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        Ok(())
    }

    /// The id of the mailbox carrying a given role, if present.
    pub async fn mailbox_id_for_role(&self, role: &str) -> Result<Option<String>, JmapError> {
        Ok(self
            .list_mailboxes()
            .await?
            .into_iter()
            .find(|m| m.role.as_deref() == Some(role))
            .map(|m| m.id))
    }
}
