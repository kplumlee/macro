//! Provider-dispatching attachment download for the sync-worker projection
//! path.
//!
//! The provider-neutral projection worker (`MailboxEffects`) claims projection
//! events for every provider from one unscoped outbox, so its attachment
//! downloader has to route by the link's provider. This mirrors
//! `ProviderAttachmentBytes` (the authorized-request path) for the projection
//! path, so a JMAP (or Gmail) message's attachments download through their own
//! provider instead of being handed to the Outlook gateway and abandoned.

use email::domain::mailbox::projection::MailboxAttachmentAccess;
use email::domain::mailbox::{MailboxError, MailboxKey};
use models_email::service::link::UserProvider;

use super::GmailApi;

/// Downloads a projected attachment from Gmail.
///
/// Mirrors [`super::JmapMailboxGateway`]'s attachment arm: the account-wide
/// service already resolves the credential from the link id.
#[derive(Clone)]
pub struct GmailMailboxGateway(pub GmailApi);

impl MailboxAttachmentAccess for GmailMailboxGateway {
    async fn download(
        &self,
        _provider: UserProvider,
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

/// Routes a projection attachment download to the provider that owns the link.
///
/// Each field is the single-provider gateway for that provider; `download`
/// dispatches on the link's provider (threaded in from
/// `ProjectionContext::link`) and forwards to the matching one.
pub struct ProviderMailboxAttachments<G, J, O> {
    pub gmail: G,
    pub jmap: J,
    pub outlook: O,
}

impl<G, J, O> MailboxAttachmentAccess for ProviderMailboxAttachments<G, J, O>
where
    G: MailboxAttachmentAccess,
    J: MailboxAttachmentAccess,
    O: MailboxAttachmentAccess,
{
    async fn download(
        &self,
        provider: UserProvider,
        mailbox: MailboxKey,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<Vec<u8>, MailboxError> {
        match provider {
            UserProvider::Gmail => {
                self.gmail
                    .download(provider, mailbox, message_id, attachment_id)
                    .await
            }
            UserProvider::Jmap => {
                self.jmap
                    .download(provider, mailbox, message_id, attachment_id)
                    .await
            }
            UserProvider::Outlook => {
                self.outlook
                    .download(provider, mailbox, message_id, attachment_id)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Records the provider it was asked to download for.
    #[derive(Clone, Default)]
    struct Spy {
        hits: Arc<AtomicU32>,
    }
    impl MailboxAttachmentAccess for Spy {
        async fn download(
            &self,
            _provider: UserProvider,
            _mailbox: MailboxKey,
            _message_id: &str,
            _attachment_id: &str,
        ) -> Result<Vec<u8>, MailboxError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            Ok(vec![7])
        }
    }

    fn key() -> MailboxKey {
        MailboxKey {
            link_id: macro_uuid::generate_uuid_v7(),
            sync_generation: 0,
            grant_generation: 0,
        }
    }

    async fn route(provider: UserProvider) -> (u32, u32, u32, Vec<u8>) {
        let gmail = Spy::default();
        let jmap = Spy::default();
        let outlook = Spy::default();
        let dispatch = ProviderMailboxAttachments {
            gmail: gmail.clone(),
            jmap: jmap.clone(),
            outlook: outlook.clone(),
        };
        let bytes = dispatch
            .download(provider, key(), "msg", "att")
            .await
            .expect("spy never errors");
        (
            gmail.hits.load(Ordering::SeqCst),
            jmap.hits.load(Ordering::SeqCst),
            outlook.hits.load(Ordering::SeqCst),
            bytes,
        )
    }

    #[tokio::test]
    async fn routes_jmap_to_the_jmap_gateway_only() {
        let (g, j, o, bytes) = route(UserProvider::Jmap).await;
        assert_eq!((g, j, o), (0, 1, 0));
        assert_eq!(bytes, vec![7]);
    }

    #[tokio::test]
    async fn routes_gmail_to_the_gmail_gateway_only() {
        let (g, j, o, _) = route(UserProvider::Gmail).await;
        assert_eq!((g, j, o), (1, 0, 0));
    }

    #[tokio::test]
    async fn routes_outlook_to_the_outlook_gateway_only() {
        let (g, j, o, _) = route(UserProvider::Outlook).await;
        assert_eq!((g, j, o), (0, 0, 1));
    }
}
