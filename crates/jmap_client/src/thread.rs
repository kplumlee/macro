//! `Thread/get` (RFC 8621 section 3).

use serde::Deserialize;
use serde_json::json;

use crate::protocol::capability;
use crate::{Email, JmapClient, JmapError};

#[derive(Debug, Clone, Deserialize)]
struct Thread {
    #[allow(dead_code)]
    id: String,
    #[serde(rename = "emailIds", default)]
    email_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ThreadGetResponse {
    list: Vec<Thread>,
}

impl JmapClient {
    /// The email ids belonging to a thread, in JMAP order.
    pub async fn get_thread_email_ids(&self, thread_id: &str) -> Result<Vec<String>, JmapError> {
        let args = json!({
            "accountId": self.account_id(),
            "ids": [thread_id],
        });
        let result: ThreadGetResponse = self
            .call_single(&[capability::CORE, capability::MAIL], "Thread/get", args)
            .await?;
        Ok(result
            .list
            .into_iter()
            .next()
            .map(|t| t.email_ids)
            .unwrap_or_default())
    }

    /// Every email in a thread, fetched in one follow-up `Email/get`.
    pub async fn get_thread_emails(
        &self,
        thread_id: &str,
        with_body: bool,
    ) -> Result<Vec<Email>, JmapError> {
        let ids = self.get_thread_email_ids(thread_id).await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        self.get_emails(&id_refs, with_body).await
    }
}
