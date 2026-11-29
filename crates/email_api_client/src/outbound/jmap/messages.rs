//! JMAP message, thread, raw-source and calendar capability implementations.

use chrono::{DateTime, Utc};
use models_email::email::service::label::system_labels as sl;
use models_email::email::service::thread::ThreadSummary;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::domain::models::{
    AccessToken, CalendarPart, EmailApiError, FolderRole, MessageIdPage, MessageWithCalendarParts,
    ThreadListPage,
};
use crate::domain::ports::{MailboxCalendarClient, MailboxMessageClient, MailboxRawMessageClient};

use super::{CachedMailbox, JmapApiClientRepository, convert, map_jmap_error};

/// The JMAP filter condition for one Gmail-shaped label id, resolved against
/// this mailbox's role map. Labels with no JMAP meaning (Gmail categories,
/// `IMPORTANT`) contribute no condition.
fn label_condition(label: &str, cached: &CachedMailbox) -> Option<Value> {
    let in_role = |role| {
        cached
            .mailbox_for_role(role)
            .map(|id| json!({ "inMailbox": id }))
    };
    match label {
        sl::INBOX => in_role(FolderRole::Inbox),
        sl::SENT => in_role(FolderRole::Sent),
        sl::TRASH => in_role(FolderRole::Trash),
        sl::SPAM => in_role(FolderRole::Junk),
        sl::DRAFT => in_role(FolderRole::Drafts),
        sl::UNREAD => Some(json!({ "notKeyword": "$seen" })),
        sl::STARRED => Some(json!({ "hasKeyword": "$flagged" })),
        sl::IMPORTANT => None,
        other if other.starts_with("CATEGORY_") => None,
        other if cached.roles.contains_key(other) => Some(json!({ "inMailbox": other })),
        _ => None,
    }
}

/// Combine label conditions (and an optional extra condition) into one JMAP
/// filter, `AND`-ing when more than one applies.
fn build_filter(label_ids: &[&str], cached: &CachedMailbox, extra: Option<Value>) -> Option<Value> {
    let mut conditions: Vec<Value> = label_ids
        .iter()
        .filter_map(|label| label_condition(label, cached))
        .collect();
    if let Some(extra) = extra {
        conditions.push(extra);
    }
    match conditions.len() {
        0 => None,
        1 => conditions.into_iter().next(),
        _ => Some(json!({ "operator": "AND", "conditions": conditions })),
    }
}

/// Add/remove one label id to the keyword and mailbox-membership change sets.
fn classify_label(
    label: &str,
    adding: bool,
    cached: &CachedMailbox,
    keywords: &mut Vec<(String, bool)>,
    mailbox_add: &mut Vec<String>,
    mailbox_remove: &mut Vec<String>,
) {
    let mut push_role = |role: FolderRole| {
        if let Some(id) = cached.mailbox_for_role(role) {
            if adding {
                mailbox_add.push(id);
            } else {
                mailbox_remove.push(id);
            }
        }
    };
    match label {
        sl::UNREAD => keywords.push(("$seen".to_string(), !adding)),
        sl::STARRED => keywords.push(("$flagged".to_string(), adding)),
        sl::INBOX => push_role(FolderRole::Inbox),
        sl::SENT => push_role(FolderRole::Sent),
        sl::TRASH => push_role(FolderRole::Trash),
        sl::SPAM => push_role(FolderRole::Junk),
        sl::DRAFT => {
            keywords.push(("$draft".to_string(), adding));
            push_role(FolderRole::Drafts);
        }
        sl::IMPORTANT => {}
        other if other.starts_with("CATEGORY_") => {}
        other if cached.roles.contains_key(other) => {
            if adding {
                mailbox_add.push(other.to_string());
            } else {
                mailbox_remove.push(other.to_string());
            }
        }
        _ => {}
    }
}

impl JmapApiClientRepository {
    /// Resolve `(server, principal)` and run a closure that reads/writes via the
    /// cached client, evicting the client on an authentication failure.
    async fn with_label_changes(
        &self,
        access_token: &AccessToken,
        provider_message_id: &str,
        add: &[String],
        remove: &[String],
    ) -> Result<(), EmailApiError> {
        let conn = self.connect(access_token).await?;
        let mut keywords = Vec::new();
        let mut mailbox_add = Vec::new();
        let mut mailbox_remove = Vec::new();
        for label in add {
            classify_label(
                label,
                true,
                &conn,
                &mut keywords,
                &mut mailbox_add,
                &mut mailbox_remove,
            );
        }
        for label in remove {
            classify_label(
                label,
                false,
                &conn,
                &mut keywords,
                &mut mailbox_add,
                &mut mailbox_remove,
            );
        }
        let outcome = async {
            if !keywords.is_empty() {
                let refs: Vec<(&str, bool)> =
                    keywords.iter().map(|(k, v)| (k.as_str(), *v)).collect();
                conn.client
                    .set_keywords(provider_message_id, &refs)
                    .await
                    .map_err(map_jmap_error)?;
            }
            if !mailbox_add.is_empty() || !mailbox_remove.is_empty() {
                let add_refs: Vec<&str> = mailbox_add.iter().map(String::as_str).collect();
                let remove_refs: Vec<&str> = mailbox_remove.iter().map(String::as_str).collect();
                conn.client
                    .set_mailboxes(provider_message_id, &add_refs, &remove_refs)
                    .await
                    .map_err(map_jmap_error)?;
            }
            Ok::<(), EmailApiError>(())
        }
        .await;
        if let Err(error) = &outcome {
            self.note_error(access_token, error);
        }
        outcome
    }
}

impl MailboxCalendarClient for JmapApiClientRepository {
    async fn get_calendar_parts(
        &self,
        access_token: &AccessToken,
        provider_message_id: &str,
    ) -> Result<Vec<CalendarPart>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let emails = conn
            .client
            .get_emails(&[provider_message_id], true)
            .await
            .map_err(map_jmap_error)?;
        Ok(emails
            .first()
            .map(convert::calendar_parts)
            .unwrap_or_default())
    }
}

impl MailboxRawMessageClient for JmapApiClientRepository {
    async fn get_raw_message(
        &self,
        access_token: &AccessToken,
        provider_message_id: &str,
    ) -> Result<Vec<u8>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let emails = conn
            .client
            .get_emails(&[provider_message_id], false)
            .await
            .map_err(map_jmap_error)?;
        let blob_id = emails
            .first()
            .and_then(|email| email.blob_id.clone())
            .ok_or(EmailApiError::NotFound)?;
        conn.client
            .download_blob(&blob_id, "message/rfc822", "message.eml")
            .await
            .map_err(map_jmap_error)
    }
}

impl MailboxMessageClient for JmapApiClientRepository {
    async fn get_message(
        &self,
        access_token: &AccessToken,
        link_id: Uuid,
        provider_message_id: &str,
    ) -> Result<Option<MessageWithCalendarParts>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let emails = conn
            .client
            .get_emails(&[provider_message_id], true)
            .await
            .map_err(map_jmap_error)?;
        let Some(email) = emails.first() else {
            return Ok(None);
        };
        Ok(Some(MessageWithCalendarParts {
            calendar_parts: convert::calendar_parts(email),
            message: convert::to_message(email, link_id, &conn.roles),
        }))
    }

    async fn get_message_label_ids(
        &self,
        access_token: &AccessToken,
        provider_message_id: &str,
    ) -> Result<Option<Vec<String>>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let emails = conn
            .client
            .get_emails(&[provider_message_id], false)
            .await
            .map_err(map_jmap_error)?;
        Ok(emails
            .first()
            .map(|email| convert::synthetic_label_ids(email, &conn.roles)))
    }

    async fn list_messages(
        &self,
        access_token: &AccessToken,
        limit: u32,
        label_ids: &[&str],
    ) -> Result<Vec<String>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let filter = build_filter(label_ids, &conn, None);
        let page = conn
            .client
            .query_emails_filtered(filter, 0, limit, false)
            .await
            .map_err(map_jmap_error)?;
        Ok(page.ids)
    }

    async fn list_messages_since(
        &self,
        access_token: &AccessToken,
        max_results: u32,
        label_ids: &[&str],
        since: DateTime<Utc>,
        page_token: Option<&str>,
    ) -> Result<MessageIdPage, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let after = since.format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let filter = build_filter(label_ids, &conn, Some(json!({ "after": after })));
        let position: u64 = page_token.and_then(|t| t.parse().ok()).unwrap_or(0);
        let page = conn
            .client
            .query_emails_filtered(filter, position, max_results, false)
            .await
            .map_err(map_jmap_error)?;
        let fetched = page.ids.len() as u64;
        let next_page_token =
            (fetched == u64::from(max_results)).then(|| (position + fetched).to_string());
        Ok(MessageIdPage {
            ids: page.ids,
            next_page_token,
        })
    }

    async fn get_message_ids_for_thread(
        &self,
        access_token: &AccessToken,
        provider_thread_id: &str,
    ) -> Result<Vec<String>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        conn.client
            .get_thread_email_ids(provider_thread_id)
            .await
            .map_err(map_jmap_error)
    }

    async fn get_thread(
        &self,
        access_token: &AccessToken,
        link_id: Uuid,
        provider_thread_id: &str,
    ) -> Result<Vec<MessageWithCalendarParts>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let emails = conn
            .client
            .get_thread_emails(provider_thread_id, true)
            .await
            .map_err(map_jmap_error)?;
        Ok(emails
            .iter()
            .map(|email| MessageWithCalendarParts {
                calendar_parts: convert::calendar_parts(email),
                message: convert::to_message(email, link_id, &conn.roles),
            })
            .collect())
    }

    async fn list_threads(
        &self,
        access_token: &AccessToken,
        limit: u32,
        next_page_token: Option<&str>,
        label_ids: &[&str],
    ) -> Result<ThreadListPage, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let filter = build_filter(label_ids, &conn, None);
        let position: u64 = next_page_token.and_then(|t| t.parse().ok()).unwrap_or(0);
        let page = conn
            .client
            .query_emails_filtered(filter, position, limit, true)
            .await
            .map_err(map_jmap_error)?;
        let fetched = page.ids.len() as u64;
        let refs: Vec<&str> = page.ids.iter().map(String::as_str).collect();
        let emails = conn
            .client
            .get_emails(&refs, false)
            .await
            .map_err(map_jmap_error)?;
        let mut seen = std::collections::BTreeSet::new();
        let threads: Vec<ThreadSummary> = emails
            .into_iter()
            .filter_map(|email| email.thread_id)
            .filter(|thread_id| seen.insert(thread_id.clone()))
            .map(|thread_id| ThreadSummary {
                provider_id: thread_id,
            })
            .collect();
        let next = (fetched == u64::from(limit)).then(|| (position + fetched).to_string());
        Ok(ThreadListPage {
            threads,
            next_page_token: next,
        })
    }

    async fn modify_message_labels(
        &self,
        access_token: &AccessToken,
        provider_message_id: &str,
        label_ids_to_add: &[String],
        label_ids_to_remove: &[String],
    ) -> Result<(), EmailApiError> {
        self.with_label_changes(
            access_token,
            provider_message_id,
            label_ids_to_add,
            label_ids_to_remove,
        )
        .await
    }

    async fn batch_modify_message_labels(
        &self,
        access_token: &AccessToken,
        provider_message_ids: &[String],
        label_ids_to_add: &[String],
        label_ids_to_remove: &[String],
    ) -> Result<(), EmailApiError> {
        // JMAP has no multi-message label mutation in this client, so apply the
        // same change per message; the first failure stops the batch.
        for provider_message_id in provider_message_ids {
            self.with_label_changes(
                access_token,
                provider_message_id,
                label_ids_to_add,
                label_ids_to_remove,
            )
            .await?;
        }
        Ok(())
    }
}
