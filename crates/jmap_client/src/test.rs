//! Offline unit tests: redaction, origin rewriting, response parsing, and a
//! wiremock-backed connect + list happy path. Live server tests live in
//! `tests/live_roundtrip.rs` and are gated on `STALWART_TEST_*` env vars.

use serde_json::json;
use url::Url;

use crate::error::sanitize_error_body;
use crate::protocol::{JmapResponse, capability};
use crate::session::Session;
use crate::{single_result, swap_origin};

#[test]
fn sanitize_redacts_email_and_caps_length() {
    let body = "user bob@example.com failed";
    let out = sanitize_error_body(body);
    assert!(!out.contains("bob@example.com"));
    assert!(out.contains("[REDACTED_EMAIL]"));

    let long = "x".repeat(5000);
    assert!(sanitize_error_body(&long).len() <= 1024 + 3);
}

#[test]
fn origin_rewrite_swaps_host_keeps_path_and_query() {
    let base = Url::parse("http://10.99.0.1:8095").unwrap();
    let api = swap_origin("https://mailadmin.rvnops.io/jmap/", &base).unwrap();
    assert_eq!(api, "http://10.99.0.1:8095/jmap/");

    let es = swap_origin(
        "https://mailadmin.rvnops.io/jmap/eventsource/?types=Email&ping=30",
        &base,
    )
    .unwrap();
    assert_eq!(
        es,
        "http://10.99.0.1:8095/jmap/eventsource/?types=Email&ping=30"
    );
}

#[test]
fn origin_rewrite_preserves_template_placeholders() {
    // Regression: a Url-based rewrite would percent-encode `{}` and 404 blob
    // downloads. The swap must keep RFC 6570 placeholders byte-for-byte.
    let base = Url::parse("http://10.99.0.1:8095").unwrap();
    let download = swap_origin(
        "https://mailadmin.rvnops.io/jmap/download/{accountId}/{blobId}/{name}?accept={type}",
        &base,
    )
    .unwrap();
    assert_eq!(
        download,
        "http://10.99.0.1:8095/jmap/download/{accountId}/{blobId}/{name}?accept={type}"
    );
}

#[test]
fn session_resolves_primary_mail_account() {
    let session: Session = serde_json::from_value(json!({
        "capabilities": { "urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {} },
        "accounts": { "w": { "name": "macro-test@dentistnavigator.test", "isPersonal": true } },
        "primaryAccounts": { "urn:ietf:params:jmap:mail": "w" },
        "apiUrl": "https://host.test/jmap/",
        "downloadUrl": "https://host.test/jmap/download/{accountId}/{blobId}/{name}?accept={type}",
        "eventSourceUrl": "https://host.test/jmap/eventsource/",
        "state": "abc"
    }))
    .unwrap();
    assert!(session.has_capability(capability::MAIL));
    assert_eq!(session.primary_mail_account(), Some("w"));
}

#[test]
fn single_result_maps_method_error() {
    let response: JmapResponse = serde_json::from_value(json!({
        "methodResponses": [
            ["error", { "type": "cannotCalculateChanges", "description": "state too old" }, "0"]
        ],
        "sessionState": "s1"
    }))
    .unwrap();
    let err = single_result::<serde_json::Value>(&response, "0").unwrap_err();
    match err {
        crate::JmapError::Method { error_type, .. } => {
            assert_eq!(error_type, "cannotCalculateChanges")
        }
        other => panic!("expected method error, got {other:?}"),
    }
}

#[test]
fn email_changes_and_query_parse() {
    use crate::{EmailChanges, EmailQueryPage};
    let changes: EmailChanges = serde_json::from_value(json!({
        "oldState": "a", "newState": "b", "hasMoreChanges": false,
        "created": ["e1"], "updated": [], "destroyed": ["e2"]
    }))
    .unwrap();
    assert_eq!(changes.new_state, "b");
    assert_eq!(changes.created, vec!["e1"]);
    assert_eq!(changes.destroyed, vec!["e2"]);

    let page: EmailQueryPage = serde_json::from_value(json!({
        "ids": ["e1", "e2"], "queryState": "q", "position": 0, "total": 2
    }))
    .unwrap();
    assert_eq!(page.ids.len(), 2);
    assert_eq!(page.total, Some(2));
}

#[tokio::test]
async fn connect_and_list_mailboxes_over_wiremock() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let base = server.uri();

    let session = json!({
        "capabilities": { "urn:ietf:params:jmap:core": {}, "urn:ietf:params:jmap:mail": {} },
        "accounts": { "w": { "name": "macro-test@dentistnavigator.test", "isPersonal": true } },
        "primaryAccounts": { "urn:ietf:params:jmap:mail": "w" },
        // Advertised with a different origin on purpose; the client must rewrite it.
        "apiUrl": "https://public.test/jmap/",
        "downloadUrl": "https://public.test/jmap/download/{accountId}/{blobId}/{name}?accept={type}",
        "state": "s0"
    });
    Mock::given(method("GET"))
        .and(path("/jmap/session"))
        .respond_with(ResponseTemplate::new(200).set_body_json(session))
        .mount(&server)
        .await;

    let mailbox_response = json!({
        "methodResponses": [[
            "Mailbox/get",
            { "accountId": "w", "state": "m1", "list": [
                { "id": "a", "name": "Inbox", "role": "inbox", "totalEmails": 3 },
                { "id": "x", "name": "Work", "role": null }
            ], "notFound": [] },
            "0"
        ]],
        "sessionState": "s0"
    });
    Mock::given(method("POST"))
        .and(path("/jmap/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(mailbox_response))
        .mount(&server)
        .await;

    let client = crate::JmapClient::connect_basic(&base, "macro-test@dentistnavigator.test", "pw")
        .await
        .expect("connect");
    assert_eq!(client.account_id(), "w");

    let mailboxes = client.list_mailboxes().await.expect("list");
    assert_eq!(mailboxes.len(), 2);
    let inbox = mailboxes
        .iter()
        .find(|m| m.role.as_deref() == Some("inbox"));
    assert_eq!(inbox.map(|m| m.id.as_str()), Some("a"));
    let label = mailboxes.iter().find(|m| m.role.is_none());
    assert_eq!(label.map(|m| m.name.as_str()), Some("Work"));
}
