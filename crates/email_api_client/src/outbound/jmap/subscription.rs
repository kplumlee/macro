//! JMAP mailbox-subscription capability implementation.
//!
//! JMAP push is EventSource (client-initiated SSE), held by the sync worker,
//! not a provider-registered webhook. `subscribe`/`unsubscribe` therefore do
//! not call a provider subscription API: `subscribe` returns a local handle
//! whose cursor is the current account `Email` state and whose expiry is far in
//! the future (the EventSource listener, with `Email/changes` polling as the
//! correctness floor, is wired separately). See
//! `docs/architecture/email-jmap-provider.md` section 3.

use chrono::{Duration, Utc};

use crate::domain::models::{AccessToken, EmailApiError, ProviderSubscription, SyncCursor};
use crate::domain::ports::MailboxSubscriptionClient;

use super::{JmapApiClientRepository, map_jmap_error};

impl MailboxSubscriptionClient for JmapApiClientRepository {
    async fn subscribe(
        &self,
        access_token: &AccessToken,
    ) -> Result<ProviderSubscription, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let state = match conn.client.email_state().await {
            Ok(state) => state,
            Err(error) => {
                let mapped = map_jmap_error(error);
                self.note_error(access_token, &mapped);
                return Err(mapped);
            }
        };
        // A local handle: EventSource/polling drive sync, not a provider expiry.
        let expires_at = Utc::now() + Duration::days(3650);
        Ok(ProviderSubscription::new(
            SyncCursor::Jmap(state),
            expires_at,
        ))
    }

    async fn unsubscribe(&self, _access_token: &AccessToken) -> Result<(), EmailApiError> {
        Ok(())
    }
}
