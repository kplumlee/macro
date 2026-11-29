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
