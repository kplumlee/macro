//! JMAP contact capability implementation.
//!
//! Standard JMAP mail carries no contacts (`urn:ietf:params:jmap:contacts` is a
//! separate capability Stalwart does not expose here). The self-contact is
//! derived from the link's own target address; the contact-page readers return
//! an empty, terminal page so a mailbox sync completes without a contacts
//! backfill rather than failing the link.

use models_email::service::contact::Contact;
use uuid::Uuid;

use crate::domain::models::{AccessToken, ContactPage, EmailApiError};
use crate::domain::ports::MailboxContactsClient;

use super::{JmapApiClientRepository, JmapConnection};

impl MailboxContactsClient for JmapApiClientRepository {
    async fn get_self_contact(
        &self,
        access_token: &AccessToken,
        link_id: Uuid,
    ) -> Result<Contact, EmailApiError> {
        let conn = JmapConnection::decode(access_token.expose_secret())?;
        Ok(Contact {
            id: Uuid::now_v7(),
            link_id,
            name: None,
            email_address: Some(conn.target_address().to_string()),
            original_photo_url: None,
            sfs_photo_url: None,
        })
    }

    async fn list_contacts_page(
        &self,
        _access_token: &AccessToken,
        _link_id: Uuid,
        _sync_token: Option<&str>,
        _page_token: Option<&str>,
    ) -> Result<ContactPage, EmailApiError> {
        Ok(ContactPage {
            contacts: Vec::new(),
            next_sync_token: None,
            next_page_token: None,
        })
    }

    async fn list_other_contacts_page(
        &self,
        _access_token: &AccessToken,
        _link_id: Uuid,
        _sync_token: Option<&str>,
        _page_token: Option<&str>,
    ) -> Result<ContactPage, EmailApiError> {
        Ok(ContactPage {
            contacts: Vec::new(),
            next_sync_token: None,
            next_page_token: None,
        })
    }
}
