//! The JMAP provider adapter for the email domain's mailbox-sync pipeline.
//!
//! JMAP reuses the provider-neutral `MailboxSyncService` (and its command and
//! projection services) that Outlook uses. Where Outlook is driven by
//! `ProviderMailboxGateway` over `MailboxApiService`, JMAP is driven by this
//! gateway over the account-wide `jmap_*` methods of [`JmapApi`]. JMAP's change
//! model is account-wide, so the claimed `folder` (the single inbox-scoped sync
//! stream) is ignored in `changes`.

use email::domain::mailbox::commands::MailboxCommandGateway;
use email::domain::mailbox::projection::MailboxAttachmentAccess;
use email::domain::mailbox::{MailboxError, MailboxGateway, MailboxKey};
use email_api_client::domain::models::{
    EmailApiError, MailFolder, MailFolderCatalog, MailboxChangePage, MailboxMessage,
    MailboxOrganization, MessageAction, MessageWriteReceipt, ProviderId, RoundStart, StreamToken,
};

use super::JmapApi;

/// Drives the JMAP account-wide sync through the shared mailbox-sync pipeline.
#[derive(Clone)]
pub struct JmapMailboxGateway(pub JmapApi);

impl MailboxGateway for JmapMailboxGateway {
    async fn folders(&self, mailbox: MailboxKey) -> Result<MailFolderCatalog, EmailApiError> {
        self.0.jmap_catalog(mailbox.link_id).await
    }

    async fn changes(
        &self,
        mailbox: MailboxKey,
        _folder: &ProviderId,
        position: Option<&StreamToken>,
        start: RoundStart,
    ) -> Result<MailboxChangePage, EmailApiError> {
        // JMAP is account-wide: the single inbox-scoped stream reads every
        // mailbox at once, so the claimed folder is not a per-folder cursor.
        self.0
            .jmap_change_page(mailbox.link_id, position, start)
            .await
    }

    async fn message(
        &self,
        mailbox: MailboxKey,
        id: &ProviderId,
        folders: &[MailFolder],
    ) -> Result<Option<MailboxMessage>, EmailApiError> {
        self.0
            .jmap_mailbox_message(mailbox.link_id, id, folders)
            .await
    }

    async fn admitted_requests(&self, _mailbox: MailboxKey) -> Option<u64> {
        // JMAP enforces no Macro-side request budget, so there is no admitted count.
        None
    }
}

impl MailboxCommandGateway for JmapMailboxGateway {
    async fn organization(
        &self,
        mailbox: MailboxKey,
        message: &ProviderId,
        folders: &[MailFolder],
    ) -> Result<Option<MailboxOrganization>, EmailApiError> {
        self.0
            .jmap_organization(mailbox.link_id, message, folders)
            .await
    }

    async fn apply(
        &self,
        mailbox: MailboxKey,
        message: &ProviderId,
        action: &MessageAction,
        expected_version: Option<&str>,
    ) -> Result<MessageWriteReceipt, EmailApiError> {
        self.0
            .jmap_apply(mailbox.link_id, message, action, expected_version)
            .await
    }
}

impl MailboxAttachmentAccess for JmapMailboxGateway {
    async fn download(
        &self,
        _provider: models_email::service::link::UserProvider,
        mailbox: MailboxKey,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<Vec<u8>, MailboxError> {
        Ok(self
            .0
            .get_attachment(mailbox.link_id, message_id, attachment_id)
            .await?)
    }
}
