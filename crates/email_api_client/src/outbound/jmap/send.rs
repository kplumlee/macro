//! JMAP send capability implementation.
//!
//! Sending is blob upload -> `Email/import` into Drafts -> `EmailSubmission/set`
//! under the account identity (which, under master-user impersonation, is the
//! target's identity). JMAP threads server-side from References/Subject, so the
//! thread id comes from the import result, not from the caller's hint.

use jmap_client::{JmapError, keyword};

use crate::domain::models::{AccessToken, EmailApiError, FolderRole, SendRequest, SentIds};
use crate::domain::ports::{MailboxSendClient, MailboxSendRecoveryClient};

use super::{CachedMailbox, JmapApiClientRepository, map_jmap_error};

impl JmapApiClientRepository {
    /// Upload, import as a draft, and submit an RFC 822 message, returning the
    /// created message and thread ids.
    async fn upload_import_submit(
        &self,
        conn: &CachedMailbox,
        from_address: &str,
        mime: &[u8],
    ) -> Result<SentIds, EmailApiError> {
        let drafts =
            conn.mailbox_for_role(FolderRole::Drafts)
                .ok_or_else(|| EmailApiError::Permanent {
                    message: "JMAP account has no drafts mailbox to stage a send".to_string(),
                })?;
        let sent =
            conn.mailbox_for_role(FolderRole::Sent)
                .ok_or_else(|| EmailApiError::Permanent {
                    message: "JMAP account has no sent mailbox to file a send".to_string(),
                })?;

        let blob_id = conn
            .client
            .upload_blob("message/rfc822", mime.to_vec())
            .await
            .map_err(map_send_error)?;
        let imported = conn
            .client
            .import_email(&blob_id, &[&drafts], &[keyword::DRAFT])
            .await
            .map_err(map_send_error)?;

        let identity_id = match conn
            .client
            .identity_for_address(from_address)
            .await
            .map_err(map_jmap_error)?
        {
            Some(identity) => identity.id,
            None => {
                conn.client
                    .get_identities()
                    .await
                    .map_err(map_jmap_error)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| EmailApiError::Permanent {
                        message: "JMAP account has no submission identity".to_string(),
                    })?
                    .id
            }
        };

        conn.client
            .submit_email(&imported.id, &identity_id, &drafts, &sent)
            .await
            .map_err(map_send_error)?;

        Ok(SentIds {
            provider_message_id: imported.id,
            provider_thread_id: imported.thread_id.unwrap_or_default(),
        })
    }
}

impl MailboxSendClient for JmapApiClientRepository {
    async fn send_message(
        &self,
        access_token: &AccessToken,
        request: &SendRequest,
        _provider_thread_id: Option<&str>,
    ) -> Result<SentIds, EmailApiError> {
        let conn = self.connect(access_token).await?;
        let mime = request.build_mime()?;
        let result = self
            .upload_import_submit(&conn, &request.from.email, &mime)
            .await;
        if let Err(error) = &result {
            self.note_error(access_token, error);
        }
        result
    }
}

impl MailboxSendRecoveryClient for JmapApiClientRepository {
    async fn send_prepared(
        &self,
        access_token: &AccessToken,
        mime: &[u8],
        _provider_thread_id: Option<&str>,
    ) -> Result<SentIds, EmailApiError> {
        let conn = self.connect(access_token).await?;
        // The prepared bytes carry their own From; resolve the identity from
        // the connection's target address, falling back to the first identity.
        let from = super::JmapConnection::decode(access_token.expose_secret())?
            .target_address()
            .to_string();
        let result = self.upload_import_submit(&conn, &from, mime).await;
        if let Err(error) = &result {
            self.note_error(access_token, error);
        }
        result
    }

    async fn find_sent_message(
        &self,
        access_token: &AccessToken,
        message_id: &str,
    ) -> Result<Option<SentIds>, EmailApiError> {
        let conn = self.connect(access_token).await?;
        // Match the RFC 5322 Message-ID header (stored with angle brackets).
        let filter = serde_json::json!({ "header": ["Message-Id", format!("<{message_id}>")] });
        let page = conn
            .client
            .query_emails_filtered(Some(filter), 0, 1, false)
            .await
            .map_err(map_jmap_error)?;
        let Some(id) = page.ids.into_iter().next() else {
            return Ok(None);
        };
        let emails = conn
            .client
            .get_emails(&[&id], false)
            .await
            .map_err(map_jmap_error)?;
        Ok(emails.into_iter().next().map(|email| SentIds {
            provider_message_id: email.id,
            provider_thread_id: email.thread_id.unwrap_or_default(),
        }))
    }
}

/// A `/set` or `/import` rejection is a definitive send refusal, distinct from a
/// malformed success: it permits cancelling and editing the message.
fn map_send_error(error: JmapError) -> EmailApiError {
    let rejected = matches!(error, JmapError::Set { .. });
    match map_jmap_error(error) {
        EmailApiError::Permanent { message } if rejected => EmailApiError::SendRejected { message },
        other => other,
    }
}
