//! `Email/*` methods (RFC 8621 sections 4-5): query, get, changes, and the
//! `Email/set` keyword/mailbox updates that back Macro's `MessageAction`s.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::sanitize_error_body;
use crate::protocol::{SetError, capability};
use crate::{JmapClient, JmapError};

/// Well-known JMAP keywords.
pub mod keyword {
    /// Read flag.
    pub const SEEN: &str = "$seen";
    /// Star / follow-up flag.
    pub const FLAGGED: &str = "$flagged";
    /// Draft flag.
    pub const DRAFT: &str = "$draft";
    /// Answered flag.
    pub const ANSWERED: &str = "$answered";
}

/// A parsed email address (`{name, email}`).
#[derive(Debug, Clone, Deserialize)]
pub struct EmailAddress {
    /// Display name, when present.
    #[serde(default)]
    pub name: Option<String>,
    /// The address.
    pub email: String,
}

/// A body part (text/html body section or attachment metadata).
#[derive(Debug, Clone, Deserialize)]
pub struct BodyPart {
    /// Transient id used to key into `bodyValues`.
    #[serde(rename = "partId", default)]
    pub part_id: Option<String>,
    /// Blob id for downloading the part's bytes.
    #[serde(rename = "blobId", default)]
    pub blob_id: Option<String>,
    /// Octet size.
    #[serde(default)]
    pub size: Option<u64>,
    /// MIME type.
    #[serde(rename = "type", default)]
    pub content_type: Option<String>,
    /// Filename, for attachments.
    #[serde(default)]
    pub name: Option<String>,
    /// Content-Disposition, when present.
    #[serde(default)]
    pub disposition: Option<String>,
    /// Content-Id, for inline parts.
    #[serde(default)]
    pub cid: Option<String>,
}

/// A decoded body value.
#[derive(Debug, Clone, Deserialize)]
pub struct BodyValue {
    /// The decoded text.
    pub value: String,
    /// Whether the server truncated the value.
    #[serde(rename = "isTruncated", default)]
    pub is_truncated: bool,
}

/// A JMAP email, trimmed to the properties this client requests.
#[derive(Debug, Clone, Deserialize)]
pub struct Email {
    /// Opaque, account-scoped identifier.
    pub id: String,
    /// Blob id of the full RFC 822 source.
    #[serde(rename = "blobId", default)]
    pub blob_id: Option<String>,
    /// Thread this email belongs to.
    #[serde(rename = "threadId", default)]
    pub thread_id: Option<String>,
    /// Mailbox memberships (`{mailboxId: true}`).
    #[serde(rename = "mailboxIds", default)]
    pub mailbox_ids: BTreeMap<String, bool>,
    /// Keyword flags (`{keyword: true}`).
    #[serde(default)]
    pub keywords: BTreeMap<String, bool>,
    /// From addresses.
    #[serde(default)]
    pub from: Option<Vec<EmailAddress>>,
    /// To addresses.
    #[serde(default)]
    pub to: Option<Vec<EmailAddress>>,
    /// Cc addresses.
    #[serde(default)]
    pub cc: Option<Vec<EmailAddress>>,
    /// Subject.
    #[serde(default)]
    pub subject: Option<String>,
    /// Server receipt time.
    #[serde(rename = "receivedAt", default)]
    pub received_at: Option<DateTime<Utc>>,
    /// Origination date.
    #[serde(rename = "sentAt", default)]
    pub sent_at: Option<DateTime<Utc>>,
    /// Short preview text.
    #[serde(default)]
    pub preview: Option<String>,
    /// Whether the message has attachments.
    #[serde(rename = "hasAttachment", default)]
    pub has_attachment: bool,
    /// RFC 5322 Message-ID header values.
    #[serde(rename = "messageId", default)]
    pub message_id: Option<Vec<String>>,
    /// Decoded body values keyed by `partId`.
    #[serde(rename = "bodyValues", default)]
    pub body_values: BTreeMap<String, BodyValue>,
    /// Ordered text body parts.
    #[serde(rename = "textBody", default)]
    pub text_body: Vec<BodyPart>,
    /// Ordered HTML body parts.
    #[serde(rename = "htmlBody", default)]
    pub html_body: Vec<BodyPart>,
    /// Attachment parts.
    #[serde(default)]
    pub attachments: Vec<BodyPart>,
}

impl Email {
    /// Whether the read flag (`$seen`) is set.
    pub fn is_seen(&self) -> bool {
        self.keywords.contains_key(keyword::SEEN)
    }
    /// Whether the star flag (`$flagged`) is set.
    pub fn is_flagged(&self) -> bool {
        self.keywords.contains_key(keyword::FLAGGED)
    }
}

/// Metadata-only email properties (no body fetch).
pub const EMAIL_METADATA_PROPERTIES: &[&str] = &[
    "id",
    "blobId",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "subject",
    "receivedAt",
    "sentAt",
    "preview",
    "hasAttachment",
    "messageId",
];

/// Body-inclusive email properties.
pub const EMAIL_FULL_PROPERTIES: &[&str] = &[
    "id",
    "blobId",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "subject",
    "receivedAt",
    "sentAt",
    "preview",
    "hasAttachment",
    "messageId",
    "bodyValues",
    "textBody",
    "htmlBody",
    "attachments",
];

/// One page of `Email/query` results.
#[derive(Debug, Clone, Deserialize)]
pub struct EmailQueryPage {
    /// Matching email ids, in the requested sort order.
    #[serde(default)]
    pub ids: Vec<String>,
    /// The query state, usable to detect changes to the query.
    #[serde(rename = "queryState", default)]
    pub query_state: Option<String>,
    /// The offset of the first id.
    #[serde(default)]
    pub position: u64,
    /// Total matches, when the server computed it.
    #[serde(default)]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct EmailGetResponse {
    state: Option<String>,
    list: Vec<Email>,
}

/// The result of an `Email/changes` round.
#[derive(Debug, Clone, Deserialize)]
pub struct EmailChanges {
    /// The state the changes were computed from.
    #[serde(rename = "oldState", default)]
    pub old_state: Option<String>,
    /// The state after applying this page; the next cursor.
    #[serde(rename = "newState")]
    pub new_state: String,
    /// Whether more pages remain before `new_state` is caught up.
    #[serde(rename = "hasMoreChanges", default)]
    pub has_more_changes: bool,
    /// Ids created since `old_state`.
    #[serde(default)]
    pub created: Vec<String>,
    /// Ids updated since `old_state`.
    #[serde(default)]
    pub updated: Vec<String>,
    /// Ids destroyed since `old_state`.
    #[serde(default)]
    pub destroyed: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub(crate) struct EmailSetResponse {
    #[serde(rename = "newState", default)]
    pub new_state: Option<String>,
    #[serde(default)]
    pub created: BTreeMap<String, Value>,
    #[serde(default)]
    pub updated: BTreeMap<String, Value>,
    #[serde(rename = "notCreated", default)]
    pub not_created: BTreeMap<String, SetError>,
    #[serde(rename = "notUpdated", default)]
    pub not_updated: BTreeMap<String, SetError>,
    #[serde(rename = "notDestroyed", default)]
    pub not_destroyed: BTreeMap<String, SetError>,
}

/// A message to create as a draft.
#[derive(Debug, Clone)]
pub struct DraftMessage<'a> {
    /// From address.
    pub from: &'a str,
    /// To addresses.
    pub to: &'a [&'a str],
    /// Subject.
    pub subject: &'a str,
    /// Plain-text body.
    pub text_body: &'a str,
    /// In-Reply-To / References thread continuation, if any.
    pub in_reply_to: Option<&'a str>,
}

impl JmapClient {
    /// Query email ids, newest first, optionally restricted to a mailbox.
    pub async fn query_emails(
        &self,
        in_mailbox: Option<&str>,
        position: u64,
        limit: u32,
    ) -> Result<EmailQueryPage, JmapError> {
        let mut args = json!({
            "accountId": self.account_id(),
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "position": position,
            "limit": limit,
            "calculateTotal": true,
        });
        if let Some(mailbox) = in_mailbox {
            args["filter"] = json!({ "inMailbox": mailbox });
        }
        self.call_single(&[capability::CORE, capability::MAIL], "Email/query", args)
            .await
    }

    /// Fetch emails by id. With `with_body`, decoded text/html body values and
    /// attachment metadata are included.
    pub async fn get_emails(&self, ids: &[&str], with_body: bool) -> Result<Vec<Email>, JmapError> {
        let properties = if with_body {
            EMAIL_FULL_PROPERTIES
        } else {
            EMAIL_METADATA_PROPERTIES
        };
        let args = json!({
            "accountId": self.account_id(),
            "ids": ids,
            "properties": properties,
            "fetchTextBodyValues": with_body,
            "fetchHTMLBodyValues": with_body,
            "maxBodyValueBytes": if with_body { Value::from(1_048_576u64) } else { Value::Null },
        });
        let result: EmailGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/get", args)
            .await?;
        Ok(result.list)
    }

    /// The current `Email` type state, used as the sync cursor.
    pub async fn email_state(&self) -> Result<String, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": [],
            "properties": ["id"],
        });
        let result: EmailGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/get", args)
            .await?;
        result
            .state
            .ok_or_else(|| JmapError::Protocol("Email/get returned no state".into()))
    }

    /// One page of changes since `since_state`.
    ///
    /// A `cannotCalculateChanges` method error means the cursor is too old and
    /// the caller must re-run a full query-based backfill.
    pub async fn email_changes(
        &self,
        since_state: &str,
        max_changes: u32,
    ) -> Result<EmailChanges, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "sinceState": since_state,
            "maxChanges": max_changes,
        });
        self.call_single(&[capability::CORE, capability::MAIL], "Email/changes", args)
            .await
    }

    /// Apply keyword additions/removals to one email.
    pub async fn set_keywords(
        &self,
        email_id: &str,
        set: &[(&str, bool)],
    ) -> Result<(), JmapError> {
        let mut patch = serde_json::Map::new();
        for (kw, on) in set {
            patch.insert(
                format!("keywords/{kw}"),
                if *on { Value::Bool(true) } else { Value::Null },
            );
        }
        self.update_email(email_id, Value::Object(patch)).await
    }

    /// Add and remove mailbox memberships for one email (move / label).
    pub async fn set_mailboxes(
        &self,
        email_id: &str,
        add: &[&str],
        remove: &[&str],
    ) -> Result<(), JmapError> {
        let mut patch = serde_json::Map::new();
        for id in add {
            patch.insert(format!("mailboxIds/{id}"), Value::Bool(true));
        }
        for id in remove {
            patch.insert(format!("mailboxIds/{id}"), Value::Null);
        }
        self.update_email(email_id, Value::Object(patch)).await
    }

    async fn update_email(&self, email_id: &str, patch: Value) -> Result<(), JmapError> {
        let update: serde_json::Map<String, Value> =
            std::iter::once((email_id.to_string(), patch)).collect();
        let args = json!({
            "accountId": self.account_id(),
            "update": Value::Object(update),
        });
        let result: EmailSetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/set", args)
            .await?;
        if let Some(err) = result.not_updated.get(email_id) {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        Ok(())
    }

    /// Create a draft email in the drafts-role mailbox and return its id.
    pub async fn create_draft(
        &self,
        drafts_mailbox_id: &str,
        draft: &DraftMessage<'_>,
    ) -> Result<String, JmapError> {
        let to: Vec<Value> = draft
            .to
            .iter()
            .map(|addr| json!({ "email": addr }))
            .collect();
        let mailbox_ids: serde_json::Map<String, Value> =
            std::iter::once((drafts_mailbox_id.to_string(), Value::Bool(true))).collect();
        let keywords: serde_json::Map<String, Value> =
            std::iter::once((keyword::DRAFT.to_string(), Value::Bool(true))).collect();
        let mut email = json!({
            "mailboxIds": Value::Object(mailbox_ids),
            "keywords": Value::Object(keywords),
            "from": [{ "email": draft.from }],
            "to": to,
            "subject": draft.subject,
            "bodyStructure": { "type": "text/plain", "partId": "body" },
            "bodyValues": { "body": { "value": draft.text_body } },
        });
        if let Some(in_reply_to) = draft.in_reply_to {
            email["inReplyTo"] = json!([in_reply_to]);
            email["references"] = json!([in_reply_to]);
        }
        let args = json!({
            "accountId": self.account_id(),
            "create": { "draft": email },
        });
        let result: EmailSetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/set", args)
            .await?;
        if let Some(err) = result.not_created.get("draft") {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        result
            .created
            .get("draft")
            .and_then(|v| v.get("id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| JmapError::Protocol("Email/set created no draft id".into()))
    }

    /// Destroy an email (hard delete; used by tests to clean up).
    pub async fn destroy_email(&self, email_id: &str) -> Result<(), JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "destroy": [email_id],
        });
        let result: EmailSetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/set", args)
            .await?;
        if let Some(err) = result.not_destroyed.get(email_id) {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        Ok(())
    }
}

/// Identifiers returned by a successful `Email/import`.
#[derive(Debug, Clone)]
pub struct ImportedEmail {
    /// The new email's account-scoped id.
    pub id: String,
    /// The thread the server assigned (JMAP threads by References/Subject).
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct EmailImportResponse {
    #[serde(default)]
    created: BTreeMap<String, Value>,
    #[serde(rename = "notCreated", default)]
    not_created: BTreeMap<String, SetError>,
}

impl JmapClient {
    /// Query email ids, newest first, with an arbitrary JMAP filter and
    /// optional thread collapsing. `query_emails` is the single-mailbox case.
    pub async fn query_emails_filtered(
        &self,
        filter: Option<Value>,
        position: u64,
        limit: u32,
        collapse_threads: bool,
    ) -> Result<EmailQueryPage, JmapError> {
        let mut args = json!({
            "accountId": self.account_id(),
            "sort": [{ "property": "receivedAt", "isAscending": false }],
            "position": position,
            "limit": limit,
            "calculateTotal": true,
            "collapseThreads": collapse_threads,
        });
        if let Some(filter) = filter {
            args["filter"] = filter;
        }
        self.call_single(&[capability::CORE, capability::MAIL], "Email/query", args)
            .await
    }

    /// Import an already-uploaded RFC 822 blob as an email into the given
    /// mailboxes with the given keywords, returning its id and thread id.
    pub async fn import_email(
        &self,
        blob_id: &str,
        mailbox_ids: &[&str],
        keywords: &[&str],
    ) -> Result<ImportedEmail, JmapError> {
        let mailboxes: serde_json::Map<String, Value> = mailbox_ids
            .iter()
            .map(|id| ((*id).to_string(), Value::Bool(true)))
            .collect();
        let kw: serde_json::Map<String, Value> = keywords
            .iter()
            .map(|k| ((*k).to_string(), Value::Bool(true)))
            .collect();
        let args = json!({
            "accountId": self.account_id(),
            "emails": {
                "import": {
                    "blobId": blob_id,
                    "mailboxIds": Value::Object(mailboxes),
                    "keywords": Value::Object(kw),
                }
            }
        });
        let result: EmailImportResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Email/import", args)
            .await?;
        if let Some(err) = result.not_created.get("import") {
            return Err(JmapError::Set {
                error_type: err.error_type.clone(),
                description: err.description.as_deref().map(sanitize_error_body),
            });
        }
        let created = result
            .created
            .get("import")
            .ok_or_else(|| JmapError::Protocol("Email/import created no email".into()))?;
        let id = created
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| JmapError::Protocol("Email/import returned no id".into()))?
            .to_string();
        let thread_id = created
            .get("threadId")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        Ok(ImportedEmail { id, thread_id })
    }
}
