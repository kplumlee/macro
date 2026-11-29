//! RFC 8620 (section 7.3) EventSource push listener.
//!
//! Macro opens a long-lived Server-Sent-Events connection **to** the Stalwart
//! server and receives `StateChange` events. Because the connection is
//! client-initiated it works through WireGuard and needs no inbound path to
//! Macro (unlike RFC 8620 PushSubscription, which would POST to a Macro
//! callback). A `StateChange` touching the `Email` type is the low-latency
//! trigger for the same incremental sync a poll would run; `Email/changes`
//! polling remains the correctness floor.

use std::collections::BTreeMap;

use reqwest::header::{ACCEPT, AUTHORIZATION};
use serde::Deserialize;

use crate::{JmapClient, JmapError, error::sanitize_error_body};

/// A JMAP `StateChange` (RFC 8620 section 7.1): for each changed account, the
/// new `state` string of each changed data type.
#[derive(Debug, Clone, Deserialize)]
pub struct StateChange {
    /// `accountId -> { typeName -> newState }`.
    #[serde(default)]
    pub changed: BTreeMap<String, BTreeMap<String, String>>,
}

impl StateChange {
    /// The new state for `type_name` in `account_id`, when this change touched it.
    pub fn state_for(&self, account_id: &str, type_name: &str) -> Option<&str> {
        self.changed
            .get(account_id)
            .and_then(|types| types.get(type_name))
            .map(String::as_str)
    }

    /// Whether any account in this change advanced its `Email` state.
    pub fn touches_email(&self) -> bool {
        self.changed
            .values()
            .any(|types| types.contains_key("Email"))
    }
}

/// A live EventSource connection. Poll [`EventSourceStream::next_change`] to
/// receive each `StateChange`; keep-alive pings are consumed transparently.
pub struct EventSourceStream {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl JmapClient {
    /// Open an EventSource push stream (RFC 8620 section 7.3) for the given JMAP
    /// data `types` (e.g. `["Email"]`). `ping` is the server keep-alive interval
    /// in seconds. The advertised URL is an RFC 6570 template; its `{types}`,
    /// `{closeafter}` and `{ping}` placeholders are filled here.
    pub async fn open_event_source(
        &self,
        types: &[&str],
        ping: u32,
    ) -> Result<EventSourceStream, JmapError> {
        let template = self.event_source_url().ok_or_else(|| {
            JmapError::Protocol("server does not advertise an EventSource URL".into())
        })?;
        let url = template
            .replace("{types}", &types.join(","))
            .replace("{closeafter}", "no")
            .replace("{ping}", &ping.to_string());

        let response = self
            .http
            .get(&url)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(ACCEPT, "text/event-stream")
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

        Ok(EventSourceStream {
            response,
            buffer: Vec::new(),
        })
    }
}

impl EventSourceStream {
    /// Await the next `StateChange`, consuming keep-alive pings and comments.
    /// `Ok(None)` when the server closes the stream.
    pub async fn next_change(&mut self) -> Result<Option<StateChange>, JmapError> {
        loop {
            while let Some(frame) = take_event(&mut self.buffer) {
                if let Some(change) = parse_state_change(&frame) {
                    return Ok(Some(change));
                }
                // A ping, comment, or non-StateChange event: keep reading.
            }
            match self.response.chunk().await? {
                Some(bytes) => self.buffer.extend_from_slice(&bytes),
                None => return Ok(None),
            }
        }
    }
}

/// Split off the bytes of the next complete SSE event (everything up to the
/// first blank line), leaving the remainder in `buffer`. SSE events end with
/// `\n\n` (or `\r\n\r\n`); returns `None` until a full event is buffered.
fn take_event(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let (end, skip) = find_blank_line(buffer)?;
    let frame: Vec<u8> = buffer[..end].to_vec();
    buffer.drain(..end + skip);
    Some(frame)
}

/// The byte offset where the event body ends and the length of the blank-line
/// separator (2 for `\n\n`, 4 for `\r\n\r\n`).
fn find_blank_line(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buffer.len() {
        if buffer[i] == b'\n' && buffer[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buffer.len()
            && buffer[i] == b'\r'
            && buffer[i + 1] == b'\n'
            && buffer[i + 2] == b'\r'
            && buffer[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

/// Parse an SSE event frame into a `StateChange`, or `None` for a ping,
/// comment, or an event without a parseable `changed` payload. The `data:`
/// field values are concatenated with newlines per the SSE spec.
fn parse_state_change(frame: &[u8]) -> Option<StateChange> {
    let text = std::str::from_utf8(frame).ok()?;
    let mut data = String::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        // A leading colon is an SSE comment (Stalwart's keep-alive ping).
        if line.starts_with(':') {
            continue;
        }
        if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if data.trim().is_empty() {
        return None;
    }
    let change: StateChange = serde_json::from_str(&data).ok()?;
    // A StateChange with no changed accounts carries no work.
    if change.changed.is_empty() {
        return None;
    }
    Some(change)
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn parses_a_state_change_frame() {
        let frame = b"event: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"acct1\":{\"Email\":\"s2\",\"Mailbox\":\"m5\"}}}";
        let change = parse_state_change(frame).expect("a StateChange");
        assert_eq!(change.state_for("acct1", "Email"), Some("s2"));
        assert!(change.touches_email());
    }

    #[test]
    fn skips_a_ping_comment() {
        assert!(parse_state_change(b": ping").is_none());
        assert!(parse_state_change(b"data: {\"changed\":{}}").is_none());
    }

    #[test]
    fn concatenates_multiline_data() {
        let frame = b"data: {\"changed\":\ndata: {\"a\":{\"Email\":\"1\"}}}";
        let change = parse_state_change(frame).expect("joined data");
        assert_eq!(change.state_for("a", "Email"), Some("1"));
    }

    #[test]
    fn takes_events_on_blank_lines() {
        let mut buf = b"data: a\n\ndata: b\n\n".to_vec();
        assert_eq!(take_event(&mut buf).unwrap(), b"data: a");
        assert_eq!(take_event(&mut buf).unwrap(), b"data: b");
        assert!(take_event(&mut buf).is_none());
    }
}
