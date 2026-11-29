//! Outlook-shaped mailbox-gateway capabilities for the JMAP adapter.
//!
//! The provider-neutral [`crate::domain::service::mailbox::MailboxApiService`]
//! sync pipeline (used by Outlook) is folder-paged: a folder's delta stream
//! yields a [`MailboxChangePage`] whose opaque [`StreamToken`] carries the
//! round forward. JMAP's change model is **account-wide** (one `Email/changes`
//! cursor, like Gmail history), so the JMAP sync worker drives exactly **one**
//! stream, scoped to the account's Inbox mailbox. These methods map that
//! account-wide model onto the folder-paged contract so the same robust
//! claim/lease/ingest machinery can run JMAP unchanged.
//!
//! The one stream's [`StreamToken`] encodes the sync mode:
//! - `b|<offset>|<snapshot_state>` - a query-based backfill in progress, paging
//!   from `offset`, which checkpoints at the account `state` captured **before**
//!   the first page (so mail that arrives during a long backfill is caught by
//!   the first delta round).
//! - `s|<state>` - an account-wide delta cursor (`Email/changes(sinceState)`).

use uuid::Uuid;

use crate::domain::models::{
    AccessToken, EmailApiError, FolderRole, MailFolder, MailFolderCatalog, MailboxChangePage,
    MailboxMessage, MailboxOrganization, MessageAction, MessageWithCalendarParts,
    MessageWriteReceipt, ProviderId, RoundStart, StreamPosition, StreamToken,
};

use super::{JmapApiClientRepository, PAGE_LIMIT_CAP, convert, map_jmap_error};

/// Reader revision stamped on every JMAP change page. A change to how JMAP
/// pages are read (a new backfill order, a different field set) bumps this to
/// force a fresh import round; it must never decrease.
pub const JMAP_READER_REVISION: i16 = 0;

/// The parsed JMAP stream position (see the module docs for the encoding).
enum Mode {
    /// First round: no stored position. Capture the snapshot, then backfill.
    FreshBackfill,
    /// Continue a query-based backfill from `offset`, checkpointing at `snapshot`.
    Backfill { offset: u64, snapshot: String },
    /// Account-wide delta since `state`.
    Delta { state: String },
}

fn malformed(detail: &str) -> EmailApiError {
    EmailApiError::Permanent {
        message: format!("malformed JMAP stream token: {detail}"),
    }
}

fn parse_position(position: Option<&StreamToken>) -> Result<Mode, EmailApiError> {
    let Some(token) = position else {
        return Ok(Mode::FreshBackfill);
    };
    let raw = token.expose();
    if let Some(rest) = raw.strip_prefix("b|") {
        let (offset, snapshot) = rest.split_once('|').ok_or_else(|| malformed("backfill"))?;
        let offset = offset.parse().map_err(|_| malformed("offset"))?;
        Ok(Mode::Backfill {
            offset,
            snapshot: snapshot.to_string(),
        })
    } else if let Some(state) = raw.strip_prefix("s|") {
        Ok(Mode::Delta {
            state: state.to_string(),
        })
    } else {
        Err(malformed("prefix"))
    }
}

fn backfill_token(offset: u64, snapshot: &str) -> StreamToken {
    StreamToken::new(format!("b|{offset}|{snapshot}"))
}

fn delta_token(state: &str) -> StreamToken {
    StreamToken::new(format!("s|{state}"))
}

fn ids_to_providers(
    ids: impl IntoIterator<Item = String>,
) -> Result<Vec<ProviderId>, EmailApiError> {
    ids.into_iter().map(ProviderId::new).collect()
}

impl JmapApiClientRepository {
    /// Enumerate the account's mailboxes as provider-neutral folders, or report
    /// no mailbox when the account exposes no Inbox-role mailbox (a JMAP account
    /// always has one, so its absence means the credential reaches no mailbox).
    pub async fn catalog(&self, token: &AccessToken) -> Result<MailFolderCatalog, EmailApiError> {
        let conn = self.connect(token).await.inspect_err(|error| {
            self.note_error(token, error);
        })?;
        let folders = convert::to_mail_folders(&conn.mailboxes)?;
        if !folders.iter().any(|f| f.role == FolderRole::Inbox) {
            return Ok(MailFolderCatalog::NoMailbox { error_code: None });
        }
        Ok(MailFolderCatalog::Folders(folders))
    }

    /// One page of the account's change stream, mapped onto the folder-paged
    /// contract. The `folder` the caller claimed is ignored: JMAP is
    /// account-wide, so the single stream reads every mailbox at once.
    pub async fn change_page(
        &self,
        token: &AccessToken,
        position: Option<&StreamToken>,
        _start: RoundStart,
    ) -> Result<MailboxChangePage, EmailApiError> {
        let conn = self.connect(token).await.inspect_err(|error| {
            self.note_error(token, error);
        })?;
        match parse_position(position)? {
            Mode::FreshBackfill | Mode::Backfill { .. } => {
                let (offset, snapshot) = match parse_position(position)? {
                    Mode::FreshBackfill => {
                        // Capture the account state BEFORE the first query page so
                        // the post-backfill delta re-lists anything that changed
                        // while the backfill ran.
                        let snapshot = conn.client.email_state().await.map_err(|error| {
                            let mapped = map_jmap_error(error);
                            self.note_error(token, &mapped);
                            mapped
                        })?;
                        (0, snapshot)
                    }
                    Mode::Backfill { offset, snapshot } => (offset, snapshot),
                    Mode::Delta { .. } => unreachable!("delta handled below"),
                };
                let page = conn
                    .client
                    .query_emails_filtered(None, offset, PAGE_LIMIT_CAP, false)
                    .await
                    .map_err(|error| {
                        let mapped = map_jmap_error(error);
                        self.note_error(token, &mapped);
                        mapped
                    })?;
                let fetched = page.ids.len() as u64;
                let changed = ids_to_providers(page.ids)?;
                // A short page is the backfill's last: adopt the pre-backfill
                // snapshot as the delta cursor.
                let position = if fetched < u64::from(PAGE_LIMIT_CAP) {
                    StreamPosition::Checkpoint(delta_token(&snapshot))
                } else {
                    StreamPosition::Continue(backfill_token(offset + fetched, &snapshot))
                };
                Ok(MailboxChangePage {
                    changed,
                    removed: Vec::new(),
                    position,
                    reader_revision: JMAP_READER_REVISION,
                })
            }
            Mode::Delta { state } => {
                let changes = conn
                    .client
                    .email_changes(&state, PAGE_LIMIT_CAP)
                    .await
                    .map_err(|error| {
                        let mapped = map_jmap_error(error);
                        self.note_error(token, &mapped);
                        mapped
                    })?;
                // JMAP emails are immutable except for keywords/mailboxIds, so
                // `created` and `updated` both reconcile to a current snapshot.
                let changed = ids_to_providers(changes.created.into_iter().chain(changes.updated))?;
                let removed = ids_to_providers(changes.destroyed)?;
                let token = delta_token(&changes.new_state);
                let position = if changes.has_more_changes {
                    StreamPosition::Continue(token)
                } else {
                    StreamPosition::Checkpoint(token)
                };
                Ok(MailboxChangePage {
                    changed,
                    removed,
                    position,
                    reader_revision: JMAP_READER_REVISION,
                })
            }
        }
    }

    /// Fetch a normalized message snapshot (content, state, physical folder,
    /// tags, invitation parts). `None` means the message is absent now.
    pub async fn mailbox_message(
        &self,
        token: &AccessToken,
        link_id: Uuid,
        id: &ProviderId,
        _folders: &[MailFolder],
    ) -> Result<Option<MailboxMessage>, EmailApiError> {
        let conn = self.connect(token).await.inspect_err(|error| {
            self.note_error(token, error);
        })?;
        let emails = conn
            .client
            .get_emails(&[id.as_str()], true)
            .await
            .map_err(|error| {
                let mapped = map_jmap_error(error);
                self.note_error(token, &mapped);
                mapped
            })?;
        let Some(email) = emails.first() else {
            return Ok(None);
        };
        let content = MessageWithCalendarParts {
            calendar_parts: convert::calendar_parts(email),
            message: convert::to_message(email, link_id, &conn.roles),
        };
        let state = convert::mailbox_state(email, &conn.roles);
        // Scope the message to a single physical folder: prefer the Inbox so an
        // inbox message is rechecked by the inbox-scoped sync stream, else the
        // first membership mapped to a known role, else the first membership.
        let folder_id = email
            .mailbox_ids
            .keys()
            .find(|id| conn.roles.get(id.as_str()) == Some(&FolderRole::Inbox))
            .or_else(|| {
                email
                    .mailbox_ids
                    .keys()
                    .find(|id| conn.roles.get(id.as_str()).is_some())
            })
            .or_else(|| email.mailbox_ids.keys().next())
            .map(|id| ProviderId::new(id.clone()))
            .transpose()?;
        // Role-less mailbox memberships are user labels/categories.
        let tags = conn
            .mailboxes
            .iter()
            .filter(|m| {
                email.mailbox_ids.contains_key(&m.id)
                    && conn.roles.get(&m.id).copied().unwrap_or(FolderRole::Other)
                        == FolderRole::Other
            })
            .map(|m| m.name.clone())
            .collect();
        Ok(Some(MailboxMessage {
            draft_correlation: None,
            content,
            calendar_parts_unavailable: false,
            state,
            folder_id,
            tags,
            // JMAP exposes no per-email ETag; membership/keyword changes are
            // observed through the account change stream, not a version token.
            version: None,
            draft_content: None,
        }))
    }

    /// Lightweight organization facts for a command's read-before-write.
    pub async fn organization(
        &self,
        token: &AccessToken,
        id: &ProviderId,
        folders: &[MailFolder],
    ) -> Result<Option<MailboxOrganization>, EmailApiError> {
        Ok(self
            .mailbox_message(token, Uuid::nil(), id, folders)
            .await?
            .map(MailboxOrganization::from))
    }

    /// Execute one desired-state command by translating it to JMAP keyword and
    /// mailbox-membership patches. JMAP message ids are stable across moves, so
    /// the receipt carries the same id.
    pub async fn apply_action(
        &self,
        token: &AccessToken,
        id: &ProviderId,
        action: &MessageAction,
        _expected_version: Option<&str>,
    ) -> Result<MessageWriteReceipt, EmailApiError> {
        let conn = self.connect(token).await.inspect_err(|error| {
            self.note_error(token, error);
        })?;
        let outcome = async {
            match action {
                MessageAction::SetRead(read) => {
                    conn.client
                        .set_keywords(id.as_str(), &[("$seen", *read)])
                        .await
                        .map_err(map_jmap_error)?;
                }
                MessageAction::SetFlagged(flagged) => {
                    conn.client
                        .set_keywords(id.as_str(), &[("$flagged", *flagged)])
                        .await
                        .map_err(map_jmap_error)?;
                }
                MessageAction::MoveToFolder(target) => {
                    self.move_to(&conn, id, target.as_str()).await?;
                }
                MessageAction::Archive => {
                    let archive = conn.mailbox_for_role(FolderRole::Archive).ok_or(
                        EmailApiError::Permanent {
                            message: "the JMAP account has no archive mailbox".into(),
                        },
                    )?;
                    self.move_to(&conn, id, &archive).await?;
                }
                MessageAction::SetTags(tags) => {
                    self.set_tags(&conn, id, tags).await?;
                }
            }
            Ok::<(), EmailApiError>(())
        }
        .await;
        if let Err(error) = &outcome {
            self.note_error(token, error);
        }
        outcome?;
        Ok(MessageWriteReceipt {
            id: id.clone(),
            version: None,
        })
    }
}

impl JmapApiClientRepository {
    /// Move a message to one physical folder: add the target and remove every
    /// other system-role membership, leaving user-label memberships intact.
    async fn move_to(
        &self,
        conn: &super::CachedMailbox,
        id: &ProviderId,
        target: &str,
    ) -> Result<(), EmailApiError> {
        let email = conn
            .client
            .get_emails(&[id.as_str()], false)
            .await
            .map_err(map_jmap_error)?;
        let current = email.first().map(|e| &e.mailbox_ids);
        let remove: Vec<&str> = current
            .into_iter()
            .flat_map(|ids| ids.keys())
            .filter(|mb| mb.as_str() != target && conn.roles.get(mb.as_str()).is_some())
            .map(String::as_str)
            .collect();
        conn.client
            .set_mailboxes(id.as_str(), &[target], &remove)
            .await
            .map_err(map_jmap_error)
    }

    /// Reconcile a message's user-label (role-less) memberships against the
    /// desired tag-name set, among the labels that already exist on the server.
    async fn set_tags(
        &self,
        conn: &super::CachedMailbox,
        id: &ProviderId,
        desired: &[String],
    ) -> Result<(), EmailApiError> {
        let email = conn
            .client
            .get_emails(&[id.as_str()], false)
            .await
            .map_err(map_jmap_error)?;
        let current = email
            .first()
            .map(|e| e.mailbox_ids.clone())
            .unwrap_or_default();
        let label_name = |mb: &str| -> Option<String> {
            conn.mailboxes
                .iter()
                .find(|m| m.id == mb)
                .map(|m| m.name.clone())
        };
        let desired_ids: Vec<String> = conn
            .mailboxes
            .iter()
            .filter(|m| {
                conn.roles.get(&m.id).copied().unwrap_or(FolderRole::Other) == FolderRole::Other
                    && desired.iter().any(|t| t == &m.name)
            })
            .map(|m| m.id.clone())
            .collect();
        let add: Vec<&str> = desired_ids
            .iter()
            .filter(|mb| !current.contains_key(mb.as_str()))
            .map(String::as_str)
            .collect();
        let remove: Vec<&str> = current
            .keys()
            .filter(|mb| {
                conn.roles
                    .get(mb.as_str())
                    .copied()
                    .unwrap_or(FolderRole::Other)
                    == FolderRole::Other
                    && label_name(mb).is_some_and(|name| !desired.iter().any(|t| t == &name))
            })
            .map(String::as_str)
            .collect();
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        conn.client
            .set_mailboxes(id.as_str(), &add, &remove)
            .await
            .map_err(map_jmap_error)
    }
}
