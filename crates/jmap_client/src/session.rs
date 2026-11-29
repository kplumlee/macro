//! JMAP session object (RFC 8620 section 2).

use std::collections::BTreeMap;

use serde::Deserialize;

/// The JMAP session resource, trimmed to what this client needs.
#[derive(Debug, Clone, Deserialize)]
pub struct Session {
    /// Capability objects advertised by the server, keyed by capability URI.
    #[serde(default)]
    pub capabilities: BTreeMap<String, serde_json::Value>,
    /// Accounts the authenticated principal can access, keyed by account id.
    #[serde(default)]
    pub accounts: BTreeMap<String, Account>,
    /// The default account id per capability URI.
    #[serde(rename = "primaryAccounts", default)]
    pub primary_accounts: BTreeMap<String, String>,
    /// Absolute URL for JMAP API requests (origin is rewritten to the client base).
    #[serde(rename = "apiUrl")]
    pub api_url: String,
    /// Absolute URL template for blob downloads.
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    /// Absolute URL for blob uploads.
    #[serde(rename = "uploadUrl", default)]
    pub upload_url: Option<String>,
    /// Absolute URL for the EventSource push stream, when offered.
    #[serde(rename = "eventSourceUrl", default)]
    pub event_source_url: Option<String>,
    /// Opaque session state; changes when the session object itself changes.
    #[serde(rename = "state", default)]
    pub state: Option<String>,
    /// The authenticated login principal.
    #[serde(default)]
    pub username: Option<String>,
}

/// One accessible account.
#[derive(Debug, Clone, Deserialize)]
pub struct Account {
    /// Display name (usually the primary email address).
    #[serde(default)]
    pub name: Option<String>,
    /// Whether the account is a personal account.
    #[serde(rename = "isPersonal", default)]
    pub is_personal: bool,
}

impl Session {
    /// The primary mail account id, if the server offers the mail capability.
    pub fn primary_mail_account(&self) -> Option<&str> {
        self.primary_accounts
            .get(crate::protocol::capability::MAIL)
            .map(String::as_str)
    }

    /// Whether the server advertises a capability URI.
    pub fn has_capability(&self, uri: &str) -> bool {
        self.capabilities.contains_key(uri)
    }
}
