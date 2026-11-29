//! Pure mappings between JMAP wire shapes (`jmap_client`) and Macro's
//! provider-neutral email models.
//!
//! These functions carry the load-bearing, JMAP-specific decisions and have no
//! IO, so they are unit-tested in isolation. The trait implementations in the
//! (forthcoming) `JmapApiClientRepository` call them after fetching from the
//! wire client.
//!
//! JMAP models a mailbox as both a folder and a label: system folders carry a
//! `role` (`inbox`, `sent`, ...), user labels are role-less mailboxes, and a
//! message is a *set* of mailbox memberships plus a keyword set. Macro's
//! `MailboxMessageClient` speaks Gmail-shaped `label_ids` (the domain checks
//! `provider_label_id == system_labels::SENT` and friends), so a JMAP message's
//! folder roles and keywords are projected onto the same Gmail-style system
//! label strings, exactly as the Outlook adapter synthesizes them.

use std::collections::BTreeMap;

use jmap_client::{Email, Mailbox, keyword};
use models_email::email::service::label::system_labels;

use crate::domain::models::{
    Attention, EmailApiError, FolderRole, MailFolder, MailboxState, ProviderId,
};

/// Map a JMAP mailbox `role` to a Macro [`FolderRole`]. Role-less mailboxes
/// (user labels and unclassified folders) are [`FolderRole::Other`].
pub fn folder_role(role: Option<&str>) -> FolderRole {
    match role {
        Some("inbox") => FolderRole::Inbox,
        Some("sent") => FolderRole::Sent,
        Some("drafts") => FolderRole::Drafts,
        Some("archive") => FolderRole::Archive,
        Some("trash") => FolderRole::Trash,
        Some("junk") => FolderRole::Junk,
        _ => FolderRole::Other,
    }
}

/// An index from mailbox id to its resolved [`FolderRole`], used to classify a
/// message's memberships without re-listing mailboxes per message.
pub fn role_map(mailboxes: &[Mailbox]) -> BTreeMap<String, FolderRole> {
    mailboxes
        .iter()
        .map(|m| (m.id.clone(), folder_role(m.role.as_deref())))
        .collect()
}

/// Project every JMAP mailbox onto a provider-neutral [`MailFolder`]. A folder
/// `has_children` when another mailbox names it as parent, which JMAP does not
/// state on the mailbox itself.
pub fn to_mail_folders(mailboxes: &[Mailbox]) -> Result<Vec<MailFolder>, EmailApiError> {
    let parents: std::collections::BTreeSet<&str> = mailboxes
        .iter()
        .filter_map(|m| m.parent_id.as_deref())
        .collect();

    mailboxes
        .iter()
        .map(|m| {
            Ok(MailFolder {
                id: ProviderId::new(m.id.clone())?,
                parent_id: match &m.parent_id {
                    Some(p) => Some(ProviderId::new(p.clone())?),
                    None => None,
                },
                name: m.name.clone(),
                role: folder_role(m.role.as_deref()),
                has_children: parents.contains(m.id.as_str()),
                total_items: m.total_emails,
            })
        })
        .collect()
}

/// Whether a message is a member of any mailbox with the given role.
fn in_role(email: &Email, roles: &BTreeMap<String, FolderRole>, role: FolderRole) -> bool {
    email
        .mailbox_ids
        .keys()
        .any(|id| roles.get(id).copied() == Some(role))
}

/// Derive provider-neutral [`MailboxState`] from a JMAP message's keywords and
/// mailbox memberships.
///
/// `$draft` is recognised both as a keyword and as membership of the
/// drafts-role mailbox, since senders set one or the other. JMAP exposes no
/// primary/other classification, so [`Attention`] is always `Unknown`.
pub fn mailbox_state(email: &Email, roles: &BTreeMap<String, FolderRole>) -> MailboxState {
    MailboxState {
        is_read: email.keywords.contains_key(keyword::SEEN),
        is_flagged: email.keywords.contains_key(keyword::FLAGGED),
        is_draft: email.keywords.contains_key(keyword::DRAFT)
            || in_role(email, roles, FolderRole::Drafts),
        in_inbox: in_role(email, roles, FolderRole::Inbox),
        in_trash: in_role(email, roles, FolderRole::Trash),
        in_junk: in_role(email, roles, FolderRole::Junk),
        attention: Attention::Unknown,
    }
}

/// Project a JMAP message onto the Gmail-shaped `label_ids` the domain reasons
/// about: system labels synthesized from folder roles and keywords, plus the
/// ids of any role-less (user-label) mailboxes it belongs to.
///
/// The system label strings are the `system_labels` constants so existing
/// checks (`== system_labels::SENT`, `== system_labels::SPAM`, ...) work
/// unchanged across providers.
pub fn synthetic_label_ids(email: &Email, roles: &BTreeMap<String, FolderRole>) -> Vec<String> {
    let mut labels = Vec::new();
    if in_role(email, roles, FolderRole::Inbox) {
        labels.push(system_labels::INBOX.to_string());
    }
    if in_role(email, roles, FolderRole::Sent) {
        labels.push(system_labels::SENT.to_string());
    }
    if email.keywords.contains_key(keyword::DRAFT) || in_role(email, roles, FolderRole::Drafts) {
        labels.push(system_labels::DRAFT.to_string());
    }
    if in_role(email, roles, FolderRole::Trash) {
        labels.push(system_labels::TRASH.to_string());
    }
    if in_role(email, roles, FolderRole::Junk) {
        labels.push(system_labels::SPAM.to_string());
    }
    if !email.keywords.contains_key(keyword::SEEN) {
        labels.push(system_labels::UNREAD.to_string());
    }
    if email.keywords.contains_key(keyword::FLAGGED) {
        labels.push(system_labels::STARRED.to_string());
    }
    // Role-less mailbox memberships are user labels; surface their ids.
    for id in email.mailbox_ids.keys() {
        if roles.get(id).copied() == Some(FolderRole::Other) {
            labels.push(id.clone());
        }
    }
    labels
}

use chrono::Utc;
use jmap_client::{BodyPart, BodyValue, EmailAddress};
use models_email::email::service::address::ContactInfo;
use models_email::email::service::attachment::Attachment;
use models_email::email::service::label::Label;
use models_email::email::service::message::Message;
use uuid::Uuid;

use crate::domain::models::CalendarPart;

/// Build a provider-neutral [`ContactInfo`] from a JMAP address.
fn to_contact(address: &EmailAddress) -> ContactInfo {
    ContactInfo {
        email: address.email.clone(),
        name: address.name.clone(),
        photo_url: None,
    }
}

/// Whether a JMAP body part is a calendar invitation (`text/calendar` or `.ics`).
fn is_calendar_part(part: &BodyPart) -> bool {
    let mime = part
        .content_type
        .as_deref()
        .map(|t| {
            t.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    mime == "text/calendar"
        || mime == "application/ics"
        || part
            .name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().ends_with(".ics"))
}

/// Concatenate the decoded text of the given body parts, in order.
fn concat_body(parts: &[BodyPart], values: &BTreeMap<String, BodyValue>) -> Option<String> {
    let text: String = parts
        .iter()
        .filter_map(|p| p.part_id.as_ref())
        .filter_map(|pid| values.get(pid))
        .map(|v| v.value.as_str())
        .collect();
    (!text.is_empty()).then_some(text)
}

/// Map a JMAP attachment part onto a provider-neutral [`Attachment`]. The JMAP
/// `blobId` is the stable id used for download (`get_attachment`).
fn to_attachment(part: &BodyPart) -> Attachment {
    Attachment {
        reference_url: None,
        db_id: Uuid::now_v7(),
        provider_id: part.blob_id.clone(),
        data_url: None,
        filename: part.name.clone(),
        mime_type: part.content_type.clone(),
        size_bytes: part.size.map(|s| s as i64),
        content_id: part.cid.clone(),
        sfs_id: None,
    }
}

/// The calendar invitation parts in a JMAP message, for calendar re-extraction.
pub fn calendar_parts(email: &Email) -> Vec<CalendarPart> {
    email
        .attachments
        .iter()
        .filter(|p| is_calendar_part(p))
        .map(|p| CalendarPart {
            part_id: p.part_id.clone(),
            filename: p.name.clone(),
            mime_type: p
                .content_type
                .clone()
                .unwrap_or_else(|| "text/calendar".to_string()),
            inline_data: None,
            provider_attachment_id: p.blob_id.clone(),
        })
        .collect()
}

/// Build a provider-neutral [`Message`] from a JMAP `Email` and the account
/// role map. The database ids are placeholders the service layer reconciles;
/// `is_sent`/`is_draft` come from the role map, and the HTML body is sanitized
/// exactly as the Gmail adapter sanitizes it.
pub fn to_message(email: &Email, link_id: Uuid, roles: &BTreeMap<String, FolderRole>) -> Message {
    let from = email.from.as_ref().and_then(|a| a.first()).map(to_contact);
    let to = email
        .to
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(to_contact)
        .collect();
    let cc = email
        .cc
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(to_contact)
        .collect();
    let labels = synthetic_label_ids(email, roles)
        .into_iter()
        .map(|id| Label {
            id: None,
            link_id,
            provider_label_id: id,
            name: None,
            created_at: Default::default(),
            message_list_visibility: None,
            label_list_visibility: None,
            type_: None,
        })
        .collect();
    let attachments = email
        .attachments
        .iter()
        .filter(|p| !is_calendar_part(p))
        .map(to_attachment)
        .collect();
    let state = mailbox_state(email, roles);

    Message {
        db_id: Uuid::now_v7(),
        provider_id: Some(email.id.clone()),
        thread_db_id: Uuid::now_v7(),
        provider_thread_id: email.thread_id.clone(),
        replying_to_id: None,
        global_id: email
            .message_id
            .as_ref()
            .and_then(|ids| ids.first())
            .cloned(),
        link_id,
        subject: email.subject.clone(),
        snippet: email.preview.clone(),
        provider_history_id: None,
        internal_date_ts: email.received_at,
        sent_at: email.sent_at.or(email.received_at),
        size_estimate: None,
        is_read: state.is_read,
        is_starred: state.is_flagged,
        is_sent: in_role(email, roles, FolderRole::Sent),
        is_draft: state.is_draft,
        scheduled_send_time: None,
        has_attachments: email.has_attachment,
        from,
        to,
        cc,
        bcc: Vec::new(),
        labels,
        body_text: concat_body(&email.text_body, &email.body_values),
        body_html_sanitized: concat_body(&email.html_body, &email.body_values)
            .map(|html| email_utils::sanitize_email_html(&html)),
        body_macro: None,
        attachments,
        attachments_draft: Vec::new(),
        attachments_forwarded: Vec::new(),
        headers_json: None,
        created_at: Utc::now(),
        updated_at: Utc::now(),
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;

    fn mailboxes() -> Vec<Mailbox> {
        serde_json::from_value(json!([
            { "id": "a", "name": "Inbox", "role": "inbox", "totalEmails": 3 },
            { "id": "e", "name": "Sent", "role": "sent" },
            { "id": "d", "name": "Drafts", "role": "drafts" },
            { "id": "b", "name": "Trash", "role": "trash" },
            { "id": "c", "name": "Junk", "role": "junk" },
            { "id": "x", "name": "Work", "role": null },
            { "id": "x1", "name": "Sub", "role": null, "parentId": "x" }
        ]))
        .unwrap()
    }

    fn email(mailbox_ids: &[&str], keywords: &[&str]) -> Email {
        let mb: serde_json::Map<String, serde_json::Value> = mailbox_ids
            .iter()
            .map(|id| (id.to_string(), json!(true)))
            .collect();
        let kw: serde_json::Map<String, serde_json::Value> = keywords
            .iter()
            .map(|k| (k.to_string(), json!(true)))
            .collect();
        serde_json::from_value(json!({
            "id": "e1", "mailboxIds": mb, "keywords": kw
        }))
        .unwrap()
    }

    #[test]
    fn folder_roles_map_known_and_unknown() {
        assert_eq!(folder_role(Some("inbox")), FolderRole::Inbox);
        assert_eq!(folder_role(Some("junk")), FolderRole::Junk);
        assert_eq!(folder_role(None), FolderRole::Other);
        assert_eq!(folder_role(Some("something-else")), FolderRole::Other);
    }

    #[test]
    fn mail_folders_compute_has_children_and_roles() {
        let folders = to_mail_folders(&mailboxes()).unwrap();
        let work = folders.iter().find(|f| f.id.as_str() == "x").unwrap();
        assert_eq!(work.role, FolderRole::Other);
        assert!(work.has_children, "Work has a sub-mailbox");
        let inbox = folders.iter().find(|f| f.id.as_str() == "a").unwrap();
        assert_eq!(inbox.role, FolderRole::Inbox);
        assert!(!inbox.has_children);
        assert_eq!(inbox.total_items, Some(3));
    }

    #[test]
    fn mailbox_state_reads_flags_and_membership() {
        let roles = role_map(&mailboxes());
        // Unread inbox message.
        let s = mailbox_state(&email(&["a"], &[]), &roles);
        assert!(s.in_inbox && !s.is_read && !s.is_flagged && !s.is_draft);
        // Read + flagged draft in the drafts folder.
        let s = mailbox_state(&email(&["d"], &["$seen", "$flagged"]), &roles);
        assert!(s.is_read && s.is_flagged && s.is_draft && !s.in_inbox);
        // Junk + trash membership.
        let s = mailbox_state(&email(&["c", "b"], &[]), &roles);
        assert!(s.in_junk && s.in_trash);
    }

    #[test]
    fn synthetic_labels_follow_gmail_vocabulary() {
        let roles = role_map(&mailboxes());
        let labels = synthetic_label_ids(&email(&["a"], &[]), &roles);
        assert!(labels.contains(&system_labels::INBOX.to_string()));
        assert!(labels.contains(&system_labels::UNREAD.to_string()));
        assert!(!labels.contains(&system_labels::STARRED.to_string()));

        // A read, starred message in a user label "x" and the inbox.
        let labels = synthetic_label_ids(&email(&["a", "x"], &["$seen", "$flagged"]), &roles);
        assert!(labels.contains(&system_labels::INBOX.to_string()));
        assert!(labels.contains(&system_labels::STARRED.to_string()));
        assert!(!labels.contains(&system_labels::UNREAD.to_string()));
        assert!(labels.contains(&"x".to_string()), "user label id surfaced");
        assert!(
            !labels.contains(&"a".to_string()),
            "role mailbox id is not a label"
        );
    }
}
