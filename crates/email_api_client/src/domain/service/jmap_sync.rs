//! Account-wide JMAP sync projected onto the folder-paged mailbox contract.
//!
//! These methods resolve a link's credential (with one fresh-token retry on a
//! rejection, exactly as every other provider read does) and then call the
//! JMAP adapter's Outlook-shaped mapping (`crate::outbound::jmap::gateway`), so
//! the provider-neutral `MailboxSyncService` can drive JMAP unchanged. They are
//! defined on the concrete JMAP repository because JMAP's account-wide change
//! model has no corresponding Gmail/Outlook capability port.

use uuid::Uuid;

use super::super::models::{
    EmailApiError, MailFolder, MailFolderCatalog, MailboxChangePage, MailboxMessage,
    MailboxOrganization, MessageAction, MessageWriteReceipt, ProviderId, RoundStart, StreamToken,
};
use super::super::ports::{ProviderRequestGate, ProviderTokenSource};
use super::{ApiOperationKind, EmailApiClientServiceImpl};
use crate::outbound::jmap::JmapApiClientRepository;

impl<T, L> EmailApiClientServiceImpl<JmapApiClientRepository, T, L>
where
    T: ProviderTokenSource,
    L: ProviderRequestGate,
{
    /// Enumerate the account's folders, or report it serves no mailbox.
    #[tracing::instrument(skip(self), fields(retry_count = tracing::field::Empty, gate_in_flight = tracing::field::Empty, gate_cap = tracing::field::Empty))]
    pub async fn jmap_catalog(&self, link_id: Uuid) -> Result<MailFolderCatalog, EmailApiError> {
        self.read_with_token(link_id, ApiOperationKind::ListLabels, |token| async move {
            self.repository.catalog(&token).await
        })
        .await
    }

    /// One page of the account's change stream (backfill or delta).
    #[tracing::instrument(skip(self, position), fields(retry_count = tracing::field::Empty, gate_in_flight = tracing::field::Empty, gate_cap = tracing::field::Empty))]
    pub async fn jmap_change_page(
        &self,
        link_id: Uuid,
        position: Option<&StreamToken>,
        start: RoundStart,
    ) -> Result<MailboxChangePage, EmailApiError> {
        self.read_with_token(link_id, ApiOperationKind::ListChanges, |token| async move {
            self.repository.change_page(&token, position, start).await
        })
        .await
    }

    /// Fetch one normalized message snapshot.
    #[tracing::instrument(skip(self, folders), fields(retry_count = tracing::field::Empty, gate_in_flight = tracing::field::Empty, gate_cap = tracing::field::Empty))]
    pub async fn jmap_mailbox_message(
        &self,
        link_id: Uuid,
        id: &ProviderId,
        folders: &[MailFolder],
    ) -> Result<Option<MailboxMessage>, EmailApiError> {
        self.read_with_token(link_id, ApiOperationKind::GetMessage, |token| async move {
            self.repository
                .mailbox_message(&token, link_id, id, folders)
                .await
        })
        .await
    }

    /// Lightweight organization facts for a command's read-before-write.
    #[tracing::instrument(skip(self, folders), fields(retry_count = tracing::field::Empty, gate_in_flight = tracing::field::Empty, gate_cap = tracing::field::Empty))]
    pub async fn jmap_organization(
        &self,
        link_id: Uuid,
        id: &ProviderId,
        folders: &[MailFolder],
    ) -> Result<Option<MailboxOrganization>, EmailApiError> {
        self.read_with_token(link_id, ApiOperationKind::GetMessage, |token| async move {
            self.repository.organization(&token, id, folders).await
        })
        .await
    }

    /// Execute one desired-state command. A write is attempted once (no
    /// token-retry): the command coordinator owns re-execution.
    #[tracing::instrument(skip(self), fields(gate_in_flight = tracing::field::Empty, gate_cap = tracing::field::Empty))]
    pub async fn jmap_apply(
        &self,
        link_id: Uuid,
        id: &ProviderId,
        action: &MessageAction,
        expected_version: Option<&str>,
    ) -> Result<MessageWriteReceipt, EmailApiError> {
        self.call_with_token(
            link_id,
            ApiOperationKind::ModifyMessageLabels,
            |token| async move {
                self.repository
                    .apply_action(&token, id, action, expected_version)
                    .await
            },
        )
        .await
    }
}
