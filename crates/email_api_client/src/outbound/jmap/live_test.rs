//! Live adapter tests: drive the `JmapApiClientRepository` capability-port
//! methods against the dedicated `macro-test` mailbox. Gated on env vars and
//! skipped (not failed) when unset, exactly like the `jmap_client` live tests.
//!
//!   STALWART_TEST_URL / STALWART_TEST_USER / STALWART_TEST_PASSWORD
//!
//! These exercise the adapter end to end (encode a connection token, send,
//! sync, read, label) using only the macro-test mailbox, and clean up after
//! themselves.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use jmap_client::JmapClient;
use models_email::email::service::address::ContactInfo;
use models_email::email::service::label::system_labels;
use models_email::email::service::message::MessageToSend;
use uuid::Uuid;

use super::JmapApiClientRepository;
use super::connection::{JmapAuthKind, JmapConnection};
use crate::domain::models::{AccessToken, SendRequest, SyncCursor};
use crate::domain::ports::{
    MailboxLabelClient, MailboxMessageClient, MailboxSendClient, MailboxSubscriptionClient,
    MailboxSyncClient,
};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn creds() -> Option<(String, String, String)> {
    Some((
        env("STALWART_TEST_URL")?,
        env("STALWART_TEST_USER")?,
        env("STALWART_TEST_PASSWORD")?,
    ))
}

fn token(server: &str, user: &str, pass: &str) -> AccessToken {
    AccessToken::new(
        JmapConnection {
            server_url: server.to_string(),
            auth_principal: user.to_string(),
            kind: JmapAuthKind::Basic,
            secret: pass.to_string(),
            account_id: None,
        }
        .encode(),
    )
}

fn unique_subject() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("macro-adapter-selftest-{nanos}")
}

#[tokio::test]
async fn adapter_send_sync_read_and_label() {
    let Some((url, user, pass)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let repo = JmapApiClientRepository::new();
    let token = token(&url, &user, &pass);
    let link_id = Uuid::now_v7();

    // Discovery: labels list and a thread count both succeed.
    let _labels = repo
        .list_labels(&token, link_id)
        .await
        .expect("list labels");
    let _count = repo.get_thread_count(&token).await.expect("thread count");

    // A subscription hands back a JMAP cursor at the current account state.
    let subscription = repo.subscribe(&token).await.expect("subscribe");
    let start_cursor = subscription.cursor.clone();
    assert!(matches!(start_cursor, SyncCursor::Jmap(_)));

    // Send a message to ourselves through the adapter.
    let subject = unique_subject();
    let request = SendRequest {
        message_id: None,
        from: ContactInfo {
            email: user.clone(),
            name: None,
            photo_url: None,
        },
        parent_message_id: None,
        references: None,
        message: MessageToSend {
            db_id: None,
            provider_id: None,
            replying_to_id: None,
            provider_thread_id: None,
            thread_db_id: None,
            link_id,
            subject: subject.clone(),
            to: Some(vec![ContactInfo {
                email: user.clone(),
                name: None,
                photo_url: None,
            }]),
            cc: None,
            bcc: None,
            body_text: Some("Macro JMAP adapter self-test. Safe to delete.".to_string()),
            body_html: Some("<p>Macro JMAP adapter self-test. Safe to delete.</p>".to_string()),
            body_macro: None,
            attachments: None,
            headers_json: None,
            send_time: None,
        },
    };
    let sent = repo
        .send_message(&token, &request, None)
        .await
        .expect("send message");
    assert!(!sent.provider_message_id.is_empty());

    // Sync from the pre-send cursor until the delivered copy appears, then read
    // it back through the adapter and confirm the HTML body survived.
    let received_id = find_received_via_sync(&repo, &token, &start_cursor, link_id, &subject)
        .await
        .expect("delivered copy did not surface through list_changes_page");
    let message = repo
        .get_message(&token, link_id, &received_id)
        .await
        .expect("get message")
        .expect("message present");
    assert_eq!(message.message.subject.as_deref(), Some(subject.as_str()));
    assert!(
        message
            .message
            .body_html_sanitized
            .as_deref()
            .is_some_and(|html| html.contains("adapter self-test")),
        "HTML body did not round-trip through the adapter"
    );

    // Label the message with a fresh user label, then confirm via label ids.
    let label = repo
        .create_label(&token, link_id, &format!("macro-adapter-{subject}"))
        .await
        .expect("create label");
    repo.modify_message_labels(
        &token,
        &received_id,
        std::slice::from_ref(&label.provider_label_id),
        &[],
    )
    .await
    .expect("apply label");
    let label_ids = repo
        .get_message_label_ids(&token, &received_id)
        .await
        .expect("label ids")
        .expect("message present");
    assert!(
        label_ids.contains(&label.provider_label_id),
        "applied label not reported on the message"
    );

    // Move to trash through the label vocabulary (add TRASH, remove INBOX).
    repo.modify_message_labels(
        &token,
        &received_id,
        &[system_labels::TRASH.to_string()],
        &[system_labels::INBOX.to_string()],
    )
    .await
    .expect("move to trash");

    // Cleanup with a raw client: destroy every copy of the subject + the label.
    let client = JmapClient::connect_basic(&url, &user, &pass)
        .await
        .expect("cleanup connect");
    cleanup_subject(&client, &subject).await;
    let _ = client.destroy_mailbox(&label.provider_label_id).await;
}

async fn find_received_via_sync(
    repo: &JmapApiClientRepository,
    token: &AccessToken,
    start: &SyncCursor,
    link_id: Uuid,
    subject: &str,
) -> Option<String> {
    for _ in 0..40 {
        // Drain all pages from the starting cursor each poll (the cursor does
        // not advance here; we re-read from the same start).
        let mut cursor = start.clone();
        let mut page_token: Option<String> = None;
        loop {
            let page = repo
                .list_changes_page(token, &cursor, page_token.as_deref())
                .await
                .ok()?;
            for id in page.changes.message_ids_to_upsert.iter() {
                if let Ok(Some(message)) = repo.get_message(token, link_id, id).await
                    && message.message.subject.as_deref() == Some(subject)
                    && message
                        .message
                        .labels
                        .iter()
                        .all(|l| l.provider_label_id != system_labels::SENT)
                {
                    return Some(id.clone());
                }
            }
            match page.next_page_token {
                Some(next) => {
                    if let Some(c) = page.cursor {
                        cursor = c;
                    }
                    page_token = Some(next);
                }
                None => break,
            }
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
    None
}

async fn cleanup_subject(client: &JmapClient, subject: &str) {
    if let Ok(page) = client.query_emails(None, 0, 50).await {
        let refs: Vec<&str> = page.ids.iter().map(String::as_str).collect();
        if let Ok(emails) = client.get_emails(&refs, false).await {
            for email in emails
                .into_iter()
                .filter(|e| e.subject.as_deref() == Some(subject))
            {
                let _ = client.destroy_email(&email.id).await;
            }
        }
    }
}
