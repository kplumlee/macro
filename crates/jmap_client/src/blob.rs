//! Blob download (RFC 8620 section 6.2). Attachments and raw RFC 822 source are
//! fetched from the session `downloadUrl` template, origin-rewritten to the base.

use reqwest::header::AUTHORIZATION;
use serde::Deserialize;

use crate::error::sanitize_error_body;
use crate::{JmapClient, JmapError};

/// The subset of a blob-upload response this client reads.
#[derive(Debug, Clone, Deserialize)]
struct BlobUploadResponse {
    #[serde(rename = "blobId")]
    blob_id: String,
}

impl JmapClient {
    /// Upload bytes to the account's blob store and return the new blob id.
    ///
    /// The uploaded blob is transient until referenced by a `/set` or
    /// `Email/import`; the caller must import it promptly.
    pub async fn upload_blob(
        &self,
        content_type: &str,
        bytes: Vec<u8>,
    ) -> Result<String, JmapError> {
        let template = self
            .upload_url
            .as_deref()
            .ok_or_else(|| JmapError::Protocol("session advertised no upload url".into()))?;
        let url = template.replace("{accountId}", &urlencode(self.account_id()));
        let response = self
            .http
            .post(&url)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(bytes)
            .send()
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(JmapError::Unauthorized);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(JmapError::Http {
                status: status.as_u16(),
                body: sanitize_error_body(&body),
            });
        }
        let upload: BlobUploadResponse = response
            .json()
            .await
            .map_err(|e| JmapError::Protocol(format!("malformed upload response: {e}")))?;
        Ok(upload.blob_id)
    }

    /// Download a blob's bytes by id. `content_type` and `name` fill the
    /// download URL template and shape the `Content-Type`/filename the server
    /// returns; they do not affect the bytes.
    pub async fn download_blob(
        &self,
        blob_id: &str,
        content_type: &str,
        name: &str,
    ) -> Result<Vec<u8>, JmapError> {
        let url = self.download_url_for(blob_id, content_type, name);
        let response = self
            .http
            .get(&url)
            .header(AUTHORIZATION, self.authorization.clone())
            .send()
            .await?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(JmapError::Unauthorized);
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(JmapError::Http {
                status: status.as_u16(),
                body: sanitize_error_body(&body),
            });
        }
        Ok(response.bytes().await?.to_vec())
    }

    fn download_url_for(&self, blob_id: &str, content_type: &str, name: &str) -> String {
        self.download_url
            .replace("{accountId}", &urlencode(self.account_id()))
            .replace("{blobId}", &urlencode(blob_id))
            .replace("{type}", &urlencode(content_type))
            .replace("{name}", &urlencode(name))
    }
}

/// Percent-encode a path/query segment conservatively.
fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}
