//! Live integration tests against a real Stalwart server, using ONLY the
//! dedicated `macro-test` mailbox. Gated on env vars; skipped (not failed) when
//! unset so the suite stays green in CI without a server.
//!
//!   STALWART_TEST_URL       e.g. http://10.99.0.1:8095
//!   STALWART_TEST_USER      the macro-test mailbox address
//!   STALWART_TEST_PASSWORD  its app password
//!   STALWART_ADMIN_USER     (optional) master user for the impersonation test
//!   STALWART_ADMIN_PASSWORD (optional) master password
//!
//! These tests create, label, move, read and then destroy only messages they
//! themselves send to the macro-test mailbox. They never touch another mailbox.

// These are test-harness configuration toggles, not application secrets, so the
// repo-wide ban on `std::env::var` (which steers app code to macro_env_var /
// APP_SECRETS_JSON) does not apply to this integration test.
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
    format!("macro-jmap-selftest-{nanos}")
}

#[tokio::test]
async fn session_and_mailbox_discovery() {
    let Some((url, user, pass)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let client = JmapClient::connect_basic(&url, &user, &pass)
        .await
        .expect("connect");
    assert!(!client.account_id().is_empty());

    let mailboxes = client.list_mailboxes().await.expect("list mailboxes");
    let roles: Vec<_> = mailboxes.iter().filter_map(|m| m.role.as_deref()).collect();
    assert!(roles.contains(&"inbox"), "expected an inbox-role mailbox");
    // EventSource push URL should be advertised and origin-rewritten to our base.
    if let Some(es) = client.event_source_url() {
        assert!(
            es.starts_with(&url),
            "eventSourceUrl must use our base origin"
        );
    }
}

#[tokio::test]
async fn send_read_flag_label_move_and_cleanup() {
    let Some((url, user, pass)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let client = JmapClient::connect_basic(&url, &user, &pass)
        .await
        .expect("connect");

    let mailboxes = client.list_mailboxes().await.expect("list mailboxes");
    let role_id = |role: &str| {
        mailboxes
            .iter()
            .find(|m| m.role.as_deref() == Some(role))
            .map(|m| m.id.clone())
    };
    let drafts = role_id("drafts").expect("drafts mailbox");
    let sent = role_id("sent").expect("sent mailbox");
    let trash = role_id("trash").expect("trash mailbox");

    let identity = client
        .identity_for_address(&user)
        .await
        .expect("identities")
        .expect("an identity for the mailbox address");

    let token = unique_token();
    let draft_id = client
        .create_draft(
            &drafts,
            &jmap_client::DraftMessage {
                from: &user,
                to: &[&user],
                subject: &token,
                text_body: "Macro JMAP adapter self-test. Safe to delete.",
                in_reply_to: None,
            },
        )
        .await
        .expect("create draft");

    client
        .submit_email(&draft_id, &identity.id, &drafts, &sent)
        .await
        .expect("submit email");

    // Poll for the delivered (received) copy, wherever delivery filed it.
    let received = poll_for_received(&client, &token, &sent)
        .await
        .expect("delivered copy did not arrive within timeout");

    // It is a real received copy: it carries the subject and is not the sent copy.
    assert_eq!(received.subject.as_deref(), Some(token.as_str()));
    assert!(!received.mailbox_ids.contains_key(&sent));

    // Read body back.
    let full = client
        .get_emails(&[&received.id], true)
        .await
        .expect("get with body");
    let full = full.into_iter().next().expect("one email");
    let body_text: String = full
        .text_body
        .iter()
        .filter_map(|p| p.part_id.as_ref())
        .filter_map(|pid| full.body_values.get(pid))
        .map(|v| v.value.clone())
        .collect();
    assert!(body_text.contains("self-test"), "body did not round-trip");

    // Flags: set read + flagged, verify.
    client
        .set_keywords(
            &received.id,
            &[(keyword::SEEN, true), (keyword::FLAGGED, true)],
        )
        .await
        .expect("set keywords");
    let after = one(&client, &received.id).await;
    assert!(
        after.is_seen() && after.is_flagged(),
        "flags did not persist"
    );

    // Label: create a role-less mailbox and add the message to it.
    let label_id = client
        .create_label(&format!("macro-dev-{token}"))
        .await
        .expect("create label");
    client
        .set_mailboxes(&received.id, &[&label_id], &[])
        .await
        .expect("apply label");
    let labeled = one(&client, &received.id).await;
    assert!(
        labeled.mailbox_ids.contains_key(&label_id),
        "label not applied"
    );

    // Thread read.
    if let Some(thread_id) = &received.thread_id {
        let thread = client
            .get_thread_emails(thread_id, false)
            .await
            .expect("thread");
        assert!(!thread.is_empty(), "thread had no emails");
    }

    // Raw source download via blob.
    if let Some(blob_id) = &received.blob_id {
        let bytes = client
            .download_blob(blob_id, "message/rfc822", "message.eml")
            .await
            .expect("download raw");
        assert!(!bytes.is_empty(), "raw source was empty");
    }

    // Move to trash (remove every current membership, add trash).
    let current: Vec<String> = labeled.mailbox_ids.keys().cloned().collect();
    let remove: Vec<&str> = current.iter().map(String::as_str).collect();
    client
        .set_mailboxes(&received.id, &[&trash], &remove)
        .await
        .expect("move to trash");
    let trashed = one(&client, &received.id).await;
    assert!(trashed.mailbox_ids.contains_key(&trash), "not in trash");

    // Cleanup: destroy every copy with our subject, then the label. Best-effort.
    cleanup_subject(&client, &token).await;
    let _ = client.destroy_mailbox(&label_id).await;
}

#[tokio::test]
async fn master_user_impersonation_is_read_only() {
    let Some((url, target, _)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let (Ok(admin), Ok(admin_pw)) = (
        std::env::var("STALWART_ADMIN_USER"),
        std::env::var("STALWART_ADMIN_PASSWORD"),
    ) else {
        eprintln!("skipping impersonation: STALWART_ADMIN_* not set");
        return;
    };

    // Log in AS the target via master-user impersonation: `target%master`.
    let principal = format!("{target}%{admin}");
    let client = JmapClient::connect_basic(&url, &principal, &admin_pw)
        .await
        .expect("impersonated connect");

    // Read-only: list mailboxes and read recent metadata. No writes whatsoever.
    let mailboxes = client.list_mailboxes().await.expect("list as impersonated");
    assert!(
        mailboxes.iter().any(|m| m.role.as_deref() == Some("inbox")),
        "impersonated session should see the target inbox"
    );
    let page = client.query_emails(None, 0, 1).await.expect("query");
    if let Some(id) = page.ids.first() {
        let _ = client
            .get_emails(&[id], false)
            .await
            .expect("read metadata");
    }
}

// --- helpers ---

async fn one(client: &JmapClient, id: &str) -> jmap_client::Email {
    client
        .get_emails(&[id], false)
        .await
        .expect("get email")
        .into_iter()
        .next()
        .expect("email exists")
}

async fn poll_for_received(
    client: &JmapClient,
    subject: &str,
    sent_mailbox: &str,
) -> Option<jmap_client::Email> {
    for _ in 0..40 {
        let page = client.query_emails(None, 0, 50).await.ok()?;
        if !page.ids.is_empty() {
            let refs: Vec<&str> = page.ids.iter().map(String::as_str).collect();
            if let Ok(emails) = client.get_emails(&refs, false).await
                && let Some(found) = emails.into_iter().find(|e| {
                    e.subject.as_deref() == Some(subject)
                        && !e.mailbox_ids.contains_key(sent_mailbox)
                })
            {
                return Some(found);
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

#[tokio::test]
async fn import_blob_submit_and_filtered_query() {
    let Some((url, user, pass)) = creds() else {
        eprintln!("skipping: STALWART_TEST_* not set");
        return;
    };
    let client = JmapClient::connect_basic(&url, &user, &pass)
        .await
        .expect("connect");

    let mailboxes = client.list_mailboxes().await.expect("list mailboxes");
    let role_id = |role: &str| {
        mailboxes
            .iter()
            .find(|m| m.role.as_deref() == Some(role))
            .map(|m| m.id.clone())
    };
    let drafts = role_id("drafts").expect("drafts mailbox");
    let sent = role_id("sent").expect("sent mailbox");

    let identity = client
        .identity_for_address(&user)
        .await
        .expect("identities")
        .expect("an identity for the mailbox address");

    // A real RFC 822 message with an HTML body, the shape the adapter's
    // SendRequest::build_mime produces. CRLF line endings per RFC 5322.
    let token = unique_token();
    let mime = [
        format!("From: {user}"),
        format!("To: {user}"),
        format!("Subject: {token}"),
        format!("Message-ID: <{token}@macro-dev.invalid>"),
        "Date: Mon, 01 Jan 2024 00:00:00 +0000".to_string(),
        "MIME-Version: 1.0".to_string(),
        "Content-Type: text/html; charset=utf-8".to_string(),
        String::new(),
        "<p>Macro JMAP import self-test. Safe to delete.</p>".to_string(),
    ]
    .join("\r\n")
    .into_bytes();

    // Upload the blob, import it as a draft, then submit it.
    let blob_id = client
        .upload_blob("message/rfc822", mime)
        .await
        .expect("upload blob");
    assert!(!blob_id.is_empty(), "upload returned no blob id");

    let imported = client
        .import_email(&blob_id, &[&drafts], &[keyword::DRAFT])
        .await
        .expect("import email");
    assert!(!imported.id.is_empty(), "import returned no id");

    client
        .submit_email(&imported.id, &identity.id, &drafts, &sent)
        .await
        .expect("submit email");

    // The delivered copy arrives with the HTML body intact.
    let received = poll_for_received(&client, &token, &sent)
        .await
        .expect("delivered copy did not arrive within timeout");
    let full = client
        .get_emails(&[&received.id], true)
        .await
        .expect("get with body")
        .into_iter()
        .next()
        .expect("one email");
    let html: String = full
        .html_body
        .iter()
        .filter_map(|p| p.part_id.as_ref())
        .filter_map(|pid| full.body_values.get(pid))
        .map(|v| v.value.clone())
        .collect();
    assert!(
        html.contains("import self-test"),
        "HTML body did not round-trip through import"
    );

    // The generalized filtered query finds the sent copy in the Sent mailbox.
    let in_sent = client
        .query_emails_filtered(Some(serde_json::json!({ "inMailbox": sent })), 0, 50, false)
        .await
        .expect("filtered query");
    let sent_refs: Vec<&str> = in_sent.ids.iter().map(String::as_str).collect();
    let sent_emails = client
        .get_emails(&sent_refs, false)
        .await
        .expect("get sent");
    assert!(
        sent_emails
            .iter()
            .any(|e| e.subject.as_deref() == Some(token.as_str())),
        "sent copy not found via filtered query"
    );

    // Cleanup every copy we created.
    cleanup_subject(&client, &token).await;
}
