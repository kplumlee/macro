//! JMAP blocked-sender capability implementation.
//!
//! Blocking a sender is a server-side rule, which standard JMAP mail does not
//! expose (Stalwart rules live behind its admin API, provisioned separately).
//! Listing returns empty so settings load cleanly; an explicit block/unblock
//! reports that the capability is unavailable rather than silently no-op'ing.

use crate::domain::models::{AccessToken, EmailApiError};
use crate::domain::ports::MailboxBlocklistClient;

use super::JmapApiClientRepository;

fn unsupported() -> EmailApiError {
    EmailApiError::Permanent {
        message: "blocked-sender rules are not supported for JMAP mailboxes".to_string(),
    }
}

impl MailboxBlocklistClient for JmapApiClientRepository {
    async fn block_sender(
        &self,
        _access_token: &AccessToken,
        _email_address: &str,
    ) -> Result<(), EmailApiError> {
        Err(unsupported())
    }

    async fn unblock_sender(
        &self,
        _access_token: &AccessToken,
        _email_address: &str,
    ) -> Result<(), EmailApiError> {
        Err(unsupported())
    }

    async fn list_blocked_senders(
        &self,
        _access_token: &AccessToken,
    ) -> Result<Vec<String>, EmailApiError> {
        Ok(Vec::new())
    }
}
