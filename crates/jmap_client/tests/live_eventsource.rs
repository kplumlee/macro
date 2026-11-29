//! Live EventSource (RFC 8620 §7.3) push test against the RVNOPS `macro-test`
//! mailbox. Gated on `STALWART_TEST_*`; skipped when unset.
//!
//! Proves the push mechanism works over the WireGuard topology: open the
//! EventSource stream, trigger an `Email` state change by importing a message,
//! and confirm a `StateChange` touching `Email` arrives.

#![allow(clippy::disallowed_methods)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jmap_client::{JmapClient, keyword};

fn creds() -> Option<(String, String, String)> {
    Some((
        std::env::var("STALWART_TEST_URL").ok()?,
        std::env::var("STALWART_TEST_USER").ok()?,
        std::env::var("STALWART_TEST_PASSWORD").ok()?,
    ))
}

fn unique_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("macro-jmap-eventsource-{nanos}")
}

#[tokio::test]
async fn event_source_delivers_an_email_state_change() {
    let Some((url, user, pass)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let client = JmapClient::connect_basic(&url, &user, &pass)
        .await
        .expect("connect");
    let account = client.account_id().to_string();

    // Open the push stream before making a change, so the change is observed live.
    let mut stream = client
        .open_event_source(&["Email"], 30)
        .await
        .expect("open event source");

    // Trigger an Email state change: import a draft into the mailbox.
    let mailboxes = client.list_mailboxes().await.expect("list mailboxes");
    let drafts = mailboxes
        .iter()
        .find(|m| m.role.as_deref() == Some("drafts"))
        .map(|m| m.id.clone())
        .expect("drafts mailbox");
    let token = unique_token();
    let mime = [
        format!("From: {user}"),
        format!("To: {user}"),
        format!("Subject: {token}"),
        format!("Message-ID: <{token}@macro-dev.invalid>"),
        "Date: Mon, 01 Jan 2024 00:00:00 +0000".to_string(),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/plain; charset=utf-8".to_string(),
        String::new(),
        "Macro JMAP EventSource self-test. Safe to delete.".to_string(),
    ]
    .join("\r\n")
    .into_bytes();
    let blob_id = client
        .upload_blob("message/rfc822", mime)
        .await
        .expect("upload blob");
    let imported = client
        .import_email(&blob_id, &[&drafts], &[keyword::DRAFT])
        .await
        .expect("import email");

    // The import must surface as an Email StateChange within a generous window.
    let observed = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match stream.next_change().await.expect("event source stream") {
                Some(change) if change.touches_email() => {
                    assert!(
                        change.state_for(&account, "Email").is_some(),
                        "the change names this account's Email state"
                    );
                    break;
                }
                Some(_) => continue,
                None => panic!("event source closed before an Email change arrived"),
            }
        }
    })
    .await;
    assert!(
        observed.is_ok(),
        "no Email StateChange arrived within the timeout"
    );

    // Cleanup: destroy the imported draft.
    client
        .destroy_email(&imported.id)
        .await
        .expect("destroy imported draft");
}
