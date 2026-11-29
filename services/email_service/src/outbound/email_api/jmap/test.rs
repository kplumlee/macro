//! Unit tests for the JMAP token source's secret resolution and the
//! in-memory secret store, without a database or SQS.

use std::sync::Arc;

use email_api_client::domain::models::TokenError;
use email_api_client::outbound::jmap::connection::{JmapAuthKind, JmapConnection};
use uuid::Uuid;

use super::map_secret_result;
use crate::outbound::email_link_secrets::testing::InMemoryEmailLinkSecrets;
use crate::outbound::email_link_secrets::{EmailLinkSecretError, EmailLinkSecretStore};

#[test]
fn stored_connection_resolves_to_the_access_token_verbatim() {
    let connection = JmapConnection {
        server_url: "https://mail.example.test".to_string(),
        auth_principal: "user@example.test".to_string(),
        kind: JmapAuthKind::Basic,
        secret: "app-password".to_string(),
        account_id: None,
    }
    .encode();

    let token =
        map_secret_result(Ok(connection.clone())).expect("a stored connection yields a token");
    assert_eq!(token.expose_secret(), connection);
    // The decoded connection must round-trip back to the adapter's input.
    let decoded = JmapConnection::decode(token.expose_secret()).expect("decodes");
    assert_eq!(decoded.target_address(), "user@example.test");
}

#[test]
fn missing_secret_is_reauthorization() {
    assert!(matches!(
        map_secret_result(Err(EmailLinkSecretError::NotFound)),
        Err(TokenError::ReauthRequired)
    ));
}

#[test]
fn unconfigured_store_is_permanent() {
    assert!(matches!(
        map_secret_result(Err(EmailLinkSecretError::Unavailable)),
        Err(TokenError::Permanent { .. })
    ));
}

#[test]
fn backend_failure_is_transient() {
    assert!(matches!(
        map_secret_result(Err(EmailLinkSecretError::Backend)),
        Err(TokenError::Transient { .. })
    ));
}

#[tokio::test]
async fn in_memory_store_round_trips_and_deletes() {
    let store: Arc<dyn EmailLinkSecretStore> = Arc::new(InMemoryEmailLinkSecrets::default());
    let link_id = Uuid::new_v4();

    assert!(matches!(
        store.get(link_id).await,
        Err(EmailLinkSecretError::NotFound)
    ));

    store.put(link_id, "jmap1:abc").await.expect("put");
    assert_eq!(store.get(link_id).await.expect("get"), "jmap1:abc");

    // A re-link overwrites the stored secret.
    store.put(link_id, "jmap1:def").await.expect("re-put");
    assert_eq!(store.get(link_id).await.expect("get"), "jmap1:def");

    store.delete(link_id).await.expect("delete");
    assert!(matches!(
        store.get(link_id).await,
        Err(EmailLinkSecretError::NotFound)
    ));
    // Deleting an absent secret is a no-op.
    store.delete(link_id).await.expect("idempotent delete");
}
