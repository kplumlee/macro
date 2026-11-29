//! JMAP label capability implementation.
//!
//! JMAP has no separate label concept: a label is a role-less mailbox. Listing
//! labels is listing role-less mailboxes; creating one is `Mailbox/set create`
//! with a name and no role; deleting one is `Mailbox/set destroy`. A create or
//! delete changes the mailbox set, so the cached client (which holds the role
//! map) is evicted and rebuilt on the next call.

use models_email::email::service::label::Label;
use uuid::Uuid;

use crate::domain::models::{AccessToken, EmailApiError, FolderRole};
use crate::domain::ports::MailboxLabelClient;

use super::{JmapApiClientRepository, map_jmap_error};

impl MailboxLabelClient for JmapApiClientRepository {
    async fn list_labels(
        &self,
        access_token: &AccessToken,
        link_id: Uuid,
    ) -> Result<Vec<Label>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        // User labels are the role-less mailboxes.
        Ok(conn
            .mailboxes
            .iter()
            .filter(|mailbox| conn.roles.get(&mailbox.id).copied() == Some(FolderRole::Other))
            .map(|mailbox| Label {
                id: None,
                link_id,
                provider_label_id: mailbox.id.clone(),
                name: Some(mailbox.name.clone()),
                created_at: Default::default(),
                message_list_visibility: None,
                label_list_visibility: None,
                type_: None,
            })
            .collect())
    }

    async fn create_label(
        &self,
        access_token: &AccessToken,
        link_id: Uuid,
        name: &str,
    ) -> Result<Label, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let result = conn.client.create_label(name).await.map_err(map_jmap_error);
        // Either way the mailbox set may have changed; rebuild on next use.
        self.evict(access_token);
        let id = match result {
            Ok(id) => id,
            Err(error) => {
                self.note_error(access_token, &error);
                return Err(error);
            }
        };
        Ok(Label {
            id: None,
            link_id,
            provider_label_id: id,
            name: Some(name.to_string()),
            created_at: Default::default(),
            message_list_visibility: None,
            label_list_visibility: None,
            type_: None,
        })
    }

    async fn delete_label(
        &self,
        access_token: &AccessToken,
        provider_label_id: &str,
    ) -> Result<(), EmailApiError> {
        let conn = self.connect(access_token).await?;
        let result = conn
            .client
            .destroy_mailbox(provider_label_id)
            .await
            .map_err(map_jmap_error);
        self.evict(access_token);
        match result {
            Ok(()) => Ok(()),
            // A label that is already gone is a success.
            Err(EmailApiError::NotFound) => Ok(()),
            Err(error) => {
                self.note_error(access_token, &error);
                Err(error)
            }
        }
    }
}
