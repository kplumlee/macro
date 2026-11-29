//! JMAP EventSource push supervisor.
//!
//! Keeps one long-lived Server-Sent-Events listener per active JMAP link
//! (RFC 8620 section 7.3). Macro opens the connection *to* Stalwart, so it works
//! through WireGuard with no inbound path to Macro. On an `Email` `StateChange`
//! the listener makes the link's sync stream due at once (`PgMailboxSync::notify`),
//! lowering new-mail latency from the 2-minute poll floor to seconds.
//!
//! Push is strictly a latency optimization: `Email/changes` polling remains the
//! correctness floor, so a dropped connection, a missed event, or an
//! unconfigured secret store only delays a message to the next poll, never loses
//! it. The supervisor reconciles its listeners against the active-link set every
//! [`RECONCILE_INTERVAL`] and reconnects a single link with capped backoff.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use email::outbound::mailbox_pg::PgMailboxSync;
use email_api_client::outbound::jmap::connection::{JmapAuthKind, JmapConnection};
use jmap_client::{JmapClient, JmapError};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::outbound::email_link_secrets::EmailLinkSecretStore;

/// How often the supervisor reconciles listeners against the active links.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(30);
/// Server keep-alive ping interval (seconds) requested on each EventSource.
const PING_SECONDS: u32 = 30;
/// Reconnect backoff for one link's listener.
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(120);

struct Listener {
    handle: JoinHandle<()>,
    cancel: CancellationToken,
}

/// Run the supervisor until cancelled.
pub async fn run_jmap_eventsource(
    db: PgPool,
    secrets: Arc<dyn EmailLinkSecretStore>,
    cancellation: CancellationToken,
) {
    let mut listeners: HashMap<Uuid, Listener> = HashMap::new();
    let mut interval = tokio::time::interval(RECONCILE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => break,
            _ = interval.tick() => {}
        }
        let active = match active_jmap_links(&db).await {
            Ok(active) => active,
            Err(error) => {
                tracing::warn!(error = ?error, "failed to list active JMAP links for EventSource");
                continue;
            }
        };
        let active_ids: HashSet<Uuid> = active.iter().copied().collect();
        // Drop listeners whose link left the active set or whose task ended.
        listeners.retain(|id, listener| {
            let keep = active_ids.contains(id) && !listener.handle.is_finished();
            if !keep {
                listener.cancel.cancel();
            }
            keep
        });
        // Start a listener for each newly active link.
        for link_id in active {
            if listeners.contains_key(&link_id) {
                continue;
            }
            let cancel = cancellation.child_token();
            let handle = tokio::spawn(listen_link(
                db.clone(),
                secrets.clone(),
                link_id,
                cancel.clone(),
            ));
            listeners.insert(link_id, Listener { handle, cancel });
        }
    }
    for (_, listener) in listeners {
        listener.cancel.cancel();
    }
}

/// Active, sync-eligible JMAP links.
async fn active_jmap_links(db: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT id FROM email_links WHERE provider = 'JMAP' AND is_sync_active AND NOT needs_reauth"
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|row| row.id).collect())
}

/// One link's listener: reconnect with capped backoff until cancelled, or stop
/// permanently when the credential is rejected (the sync path's token source
/// marks `needs_reauth`, and this link then leaves the active set).
async fn listen_link(
    db: PgPool,
    secrets: Arc<dyn EmailLinkSecretStore>,
    link_id: Uuid,
    cancel: CancellationToken,
) {
    let notifier = PgMailboxSync::new_jmap(db);
    let mut backoff = BACKOFF_MIN;
    loop {
        if cancel.is_cancelled() {
            return;
        }
        // `grow` is true only for a transient failure, where the backoff rises;
        // a clean run that delivered events resets it. Both still pause before
        // reconnecting, so a server that flaps (accept, one event, drop) cannot
        // become a hot reconnect loop.
        let grow = match listen_once(&secrets, link_id, &notifier, &cancel).await {
            Outcome::Cancelled => return,
            Outcome::Reauth => {
                tracing::info!(%link_id, "JMAP EventSource stopping: credential rejected");
                return;
            }
            Outcome::Progress => {
                backoff = BACKOFF_MIN;
                false
            }
            Outcome::Retry => true,
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        if grow {
            backoff = (backoff * 2).min(BACKOFF_MAX);
        }
    }
}

enum Outcome {
    /// The supervisor cancelled this listener.
    Cancelled,
    /// The credential was rejected; stop retrying.
    Reauth,
    /// The stream opened and delivered at least one event before ending.
    Progress,
    /// A transient failure; retry after backoff.
    Retry,
}

async fn listen_once(
    secrets: &Arc<dyn EmailLinkSecretStore>,
    link_id: Uuid,
    notifier: &PgMailboxSync,
    cancel: &CancellationToken,
) -> Outcome {
    let connection = match secrets.get(link_id).await {
        Ok(connection) => connection,
        // A missing secret means the link needs reconnecting; an unavailable or
        // failing store is transient. Either way the poll floor still syncs.
        Err(_) => return Outcome::Retry,
    };
    let conn = match JmapConnection::decode(&connection) {
        Ok(conn) => conn,
        Err(_) => return Outcome::Reauth,
    };
    let client = match connect(&conn).await {
        Ok(client) => client,
        Err(JmapError::Unauthorized) => return Outcome::Reauth,
        Err(_) => return Outcome::Retry,
    };
    let mut stream = match client.open_event_source(&["Email"], PING_SECONDS).await {
        Ok(stream) => stream,
        Err(JmapError::Unauthorized) => return Outcome::Reauth,
        Err(_) => return Outcome::Retry,
    };
    let mut progressed = false;
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Outcome::Cancelled,
            next = stream.next_change() => next,
        };
        match next {
            Ok(Some(change)) => {
                progressed = true;
                if change.touches_email()
                    && let Err(error) = notifier.notify(link_id).await
                {
                    tracing::warn!(error = %error, %link_id, "JMAP EventSource notify failed");
                }
            }
            // Server closed the stream, or a read failed: reconnect. Treat a
            // clean close after progress as healthy (reset backoff).
            Ok(None) | Err(_) if progressed => return Outcome::Progress,
            Ok(None) => return Outcome::Retry,
            Err(JmapError::Unauthorized) => return Outcome::Reauth,
            Err(_) => return Outcome::Retry,
        }
    }
}

async fn connect(conn: &JmapConnection) -> Result<JmapClient, JmapError> {
    // Honor the admin/service account override so an impersonated link listens
    // on the target mailbox rather than the credential's primary account.
    let account = conn.account_id.as_deref();
    match conn.kind {
        JmapAuthKind::Basic => {
            JmapClient::connect_basic_as(
                &conn.server_url,
                &conn.auth_principal,
                &conn.secret,
                account,
            )
            .await
        }
        JmapAuthKind::ApiKey => {
            JmapClient::connect_bearer_as(&conn.server_url, &conn.secret, account).await
        }
    }
}
