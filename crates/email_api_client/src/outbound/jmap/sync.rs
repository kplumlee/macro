//! JMAP mailbox-sync capability implementation.
//!
//! JMAP `Email/changes` is account-wide and driven by the account `state`
//! string (like Gmail's history, unlike Outlook's per-folder delta). There is
//! no separate page token: each round advances `state`, so the page token and
//! the cursor are the same value. `created` are upserts, `updated` are label
//! refreshes (JMAP emails are immutable except keywords/mailboxIds), and
//! `destroyed` are deletions. A `cannotCalculateChanges` method error maps to
//! [`EmailApiError::OutdatedCursor`], the resync-from-scratch signal.

use crate::domain::models::{AccessToken, ChangePage, EmailApiError, InboxChanges, SyncCursor};
use crate::domain::ports::MailboxSyncClient;

use super::{JmapApiClientRepository, PAGE_LIMIT_CAP, map_jmap_error};
use crate::domain::models::FolderRole;

impl MailboxSyncClient for JmapApiClientRepository {
    async fn get_thread_count(&self, access_token: &AccessToken) -> Result<u64, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let Some(inbox) = conn.mailbox_for_role(FolderRole::Inbox) else {
            return Ok(0);
        };
        let filter = serde_json::json!({ "inMailbox": inbox });
        let result = conn
            .client
            .query_emails_filtered(Some(filter), 0, 1, true)
            .await;
        match result {
            Ok(page) => Ok(page.total.unwrap_or(0)),
            Err(error) => {
                let mapped = map_jmap_error(error);
                self.note_error(access_token, &mapped);
                Err(mapped)
            }
        }
    }

    async fn list_changes_page(
        &self,
        access_token: &AccessToken,
        cursor: &SyncCursor,
        page_token: Option<&str>,
    ) -> Result<ChangePage, EmailApiError> {
        let conn = self.connect(access_token).await?;
        // No separate JMAP page token: continue from the page token if the
        // previous page reported more, else from the persisted cursor.
        let since = page_token
            .map(str::to_string)
            .unwrap_or_else(|| cursor.as_str().to_string());
        let changes = match conn.client.email_changes(&since, PAGE_LIMIT_CAP).await {
            Ok(changes) => changes,
            Err(error) => {
                let mapped = map_jmap_error(error);
                self.note_error(access_token, &mapped);
                return Err(mapped);
            }
        };

        let inbox_changes = InboxChanges {
            message_ids_to_upsert: changes.created.into_iter().collect(),
            labels_to_update: changes.updated.into_iter().collect(),
            message_ids_to_delete: changes.destroyed.into_iter().collect(),
        };
        let new_state = changes.new_state;
        Ok(ChangePage {
            changes: inbox_changes,
            cursor: Some(SyncCursor::Jmap(new_state.clone())),
            next_page_token: changes.has_more_changes.then_some(new_state),
        })
    }
}
