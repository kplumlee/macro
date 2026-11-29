//! JMAP attachment capability implementation.
//!
//! JMAP blobs are account-scoped, so the attachment id (the blob id) alone is
//! enough to download; the containing message id is not needed.

use crate::domain::models::{AccessToken, EmailApiError};
use crate::domain::ports::MailboxAttachmentClient;

use super::{JmapApiClientRepository, map_jmap_error};

impl MailboxAttachmentClient for JmapApiClientRepository {
    async fn get_attachment(
        &self,
        access_token: &AccessToken,
        _provider_message_id: &str,
        provider_attachment_id: &str,
    ) -> Result<Vec<u8>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let result = conn
            .client
            .download_blob(
                provider_attachment_id,
                "application/octet-stream",
                "attachment",
            )
            .await
            .map_err(map_jmap_error);
        if let Err(error) = &result {
            self.note_error(access_token, error);
        }
        result
    }
}
