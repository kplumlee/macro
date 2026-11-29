# JMAP / Stalwart email provider

Status: design + in-progress implementation on branch `stalwart-jmap`.
Scope: add a third email provider (`Jmap`, backed by Stalwart) alongside Gmail
and Outlook, with credential-based linking (no OAuth), optional admin/master
linking, per-link server selection, and an optional SMTP relay for Macro's own
system mail.

This document describes how the provider plugs into the existing email
abstractions, the JMAP <-> Macro data mapping, the sync/push model, the
credential link model, and admin linking. It is written against the code as it
exists on `origin/main` (worktree HEAD at authoring time).

## 1. Where it plugs in

Macro's email stack is already provider-neutral. Two providers (Gmail via the
Google API, Outlook via Microsoft Graph) are implemented against a common set of
capability ports. A JMAP provider is a third implementation of those same ports;
it does **not** need new domain abstractions.

The seams, bottom to top:

| Seam | Location | What JMAP adds |
| --- | --- | --- |
| Wire client | new crate `crates/jmap_client` | A thin JMAP/RFC 8620+8621 client: session, `Mailbox/get`, `Email/query`, `Email/get`, `Email/changes`, `Thread/get`, `Email/set`, blob download, `Identity/get`, `EmailSubmission/set`, EventSource. Mirrors `crates/gmail_client`. |
| Capability adapter | new `crates/email_api_client/src/outbound/jmap/` behind feature `outbound-jmap` | Today provides `convert.rs` (pure JMAP->Macro mappings, unit-tested). The capability-port trait impls (`JmapApiClientRepository`) that call the wire client and these mappings are the next layer. Mirrors `outbound/gmail/` and `outbound/outlook/`. |
| Service composition | `services/email_service/src/outbound/email_api/` + `composition*.rs` | A `JmapApi` type alias (`EmailApiClientServiceImpl<JmapApiClientRepository, _, _>`), a `JmapCredentialsClient` implementing `MailboxCredentialGateway`, and a dispatch arm wherever the service branches on `UserProvider`. |
| Provider enum + DB | `crates/email/src/domain/models/link.rs`, `crates/email_db_client/src/links/types.rs`, a Postgres enum migration | `UserProvider::Jmap` / `DbUserProvider::Jmap` and the `"JMAP"` wire string; per-link `server_url` + auth-principal columns. |
| Link flow + API | `crates/email/src/domain/mailbox/link_manager`, `services/email_service/src/api/...` | A credential-based link path (server URL + username + secret) parallel to the Google OAuth connect flow. |

### The capability ports (the adapter contract)

`crates/email_api_client/src/domain/ports.rs` and `ports/mailbox.rs` define the
provider contract as a set of traits, composed into `EmailApiClientRepository`:

- `MailboxSyncClient` - `get_thread_count`, `list_changes_page(cursor, page_token)`
- `MailboxMessageClient` - `get_message`, `get_thread`, `list_threads`,
  `list_messages[_since]`, `get_message_ids_for_thread`, `get_message_label_ids`,
  `modify_message_labels`, `batch_modify_message_labels`
- `MailboxSendClient` / `MailboxSendRecoveryClient` - `send_message`,
  `send_prepared`, `find_sent_message`
- `MailboxLabelClient` - `list_labels`, `create_label`, `delete_label`
- `MailboxAttachmentClient` - `get_attachment`
- `MailboxRawMessageClient` - `get_raw_message`
- `MailboxContactsClient` - `get_self_contact`, `list_contacts_page`, ...
- `MailboxBlocklistClient` - `block_sender`, `unblock_sender`, `list_blocked_senders`
- `MailboxSubscriptionClient` - `subscribe`, `unsubscribe`

Every method takes `&AccessToken` (a `String` newtype, `expose_secret()`), which
is the credential, and provider-neutral arguments. The orchestrator
`EmailApiClientServiceImpl<R, T, L>` is generic over the repository `R`, so each
provider is a distinct instantiation chosen at composition time; there is no
`dyn` dispatch. This is why adding a provider means "implement the traits + add a
composition/dispatch arm," and the compiler enumerates the remaining touchpoints.

### Credential seam (the key enabler for no-OAuth)

`crates/email/src/domain/mailbox/credentials.rs` defines
`MailboxCredentialGateway::acquire(MailboxAccess, TokenFreshness) ->
MailboxCredentialToken { token: AccessToken, scopes }`. Gmail and Microsoft
implementations fetch an **OAuth access token** from the authentication service.

Because `AccessToken` is just an opaque string, the JMAP gateway returns a
**non-expiring credential** instead of an OAuth token: the app password or
Stalwart API key for the link, formatted as the HTTP `Authorization` header value
the wire client should send (`Basic base64(user:secret)` or `Bearer <api-key>`).
`TokenFreshness::Fresh` is a no-op for JMAP (nothing to refresh); credential
health is `Available` unless the stored secret is missing/rejected, which maps to
`ReauthorizationRequired` exactly like an expired OAuth grant. The secret is read
from the same secret store the OAuth refresh tokens use (OpenBao), keyed by
`link_id` + grant generation.

**Identity model (one shared adapter, many servers).** `EmailApiClientServiceImpl<R, T, L>`
holds a single provider repository `R` for all links and passes a per-link
`&AccessToken` per call (the token source resolves it from `link_id`). A
`JmapClient`, by contrast, binds server URL + account + credential at connect
time, and different links live on different Stalwart servers. The whole per-link
connection therefore travels **inside the opaque `AccessToken`**: the JMAP token
source serializes `{server_url, auth_principal, secret}` into the token string
(the per-link **server URL** and **auth principal** - the mailbox's own address,
or `target%service-principal` for admin links - are link-row data, not secrets;
the secret is read from OpenBao). The shared `JmapApiClientRepository` parses the
token and resolves it to a `JmapClient` through a cache keyed by a **non-secret**
hash of `(server_url, auth_principal)`, so the JMAP session is fetched once per
mailbox rather than per call. No capability-port signatures change.

## 2. Data mapping (JMAP <-> Macro)

The provider-neutral models live in
`crates/email_api_client/src/domain/models/provider.rs`.

### Mailboxes / folders / labels

JMAP has a single `Mailbox` object type with a `role` attribute (RFC 8621), which
is both the folder tree and the label set. Macro splits these into **physical
folders** (`MailFolder` + `FolderRole`) and **tags/labels** (`Label`, nonexclusive
category names). Mapping:

| JMAP `Mailbox.role` | Macro `FolderRole` |
| --- | --- |
| `inbox` | `Inbox` |
| `sent` | `Sent` |
| `drafts` | `Drafts` |
| `archive` | `Archive` |
| `trash` | `Trash` |
| `junk` | `Junk` |
| none / other | `Other` |

- A `MailFolder.id` is the JMAP mailbox id (an opaque `ProviderId`). `parent_id`
  is `Mailbox.parentId`. `total_items` is `Mailbox.totalEmails`.
- JMAP has no separate label concept, so Macro **labels** map to **user mailboxes
  with `role: null`** (same convention Stalwart/JMAP clients use). `list_labels`
  returns role-less, non-system mailboxes; `create_label` is `Mailbox/set create`
  with a name and no role; `delete_label` is `Mailbox/set destroy`.
- `modify_message_labels(add, remove)` and the Macro `MessageAction` set map to
  JMAP `Email/set update` patches on `mailboxIds/<id>` (membership) and `keywords`
  (flags). JMAP messages belong to a **set of mailboxes**, so "move to folder" is
  "add the destination role mailbox id and remove the old one," and "label" is
  "add/remove a role-less mailbox id." This is the same system-label <-> folder/flag
  reconciliation the Outlook adapter already does for Graph; JMAP is a closer fit
  than Graph because membership is a set, like Gmail labels.

### Keywords / flags (`MailboxState`)

| Macro `MailboxState` | JMAP |
| --- | --- |
| `is_read` | keyword `$seen` |
| `is_flagged` | keyword `$flagged` |
| `is_draft` | keyword `$draft` (or membership of the `drafts`-role mailbox) |
| `in_inbox` | member of `inbox`-role mailbox |
| `in_trash` | member of `trash`-role mailbox |
| `in_junk` | member of `junk`-role mailbox |
| `attention` | `Unknown` - Stalwart exposes no primary/other tabs |

`MessageAction::SetRead` / `SetFlagged` -> set/clear the keyword.
`MoveToFolder` / `Archive` -> swap mailbox membership. `SetTags` -> reconcile
role-less mailbox membership against the desired set.

### Messages, threads, versions, blobs

- `provider_message_id` = JMAP `Email.id`. `provider_thread_id` = `Email.threadId`.
  `get_thread` = `Thread/get` -> `Email/get` on the member ids in one request.
- `MailboxMessage.version` (opaque change token) = the JMAP account `state`
  returned with the `Email/get` response, or per-email there is no native ETag, so
  the adapter uses the mailbox/email `state` snapshot for optimistic checks.
- Attachments: `Email.attachments[].blobId` -> `get_attachment` downloads from the
  JMAP blob endpoint (`downloadUrl` template from the session, substituting
  `accountId`, `blobId`, `type`, `name`). `get_raw_message` downloads the full RFC
  822 source via the same blob mechanism using `Email.blobId`.
- Message content (`service::message::Message`) is built by mapping JMAP's
  already-structured `Email` (parsed `from`/`to`/`cc`, decoded `bodyValues`,
  `attachments` with `blobId`/`type`/`name`/`cid`) onto the model fields - the
  same field-filling shape Gmail uses from its payload JSON, but without MIME
  tree-walking since JMAP pre-decomposes the message. The HTML body is passed
  through the shared `email_utils::sanitize_email_html` (as Gmail does), and
  `is_sent`/`is_draft` come from the cached mailbox role map. `CalendarPart`s are
  the `attachments` whose `type` is `text/calendar` (blob id as
  `provider_attachment_id`). The adapter requests `bodyValues`, `htmlBody`,
  `textBody`, `attachments` in `Email/get` (see `EMAIL_FULL_PROPERTIES`).

### Sync cursor and change stream

JMAP `Email/changes` is **account-wide** (like Gmail's history, unlike Outlook's
per-folder delta), driven by the account `state` string:

- The cursor is the JMAP account `state` string. Today `SyncCursor` has only a
  `Gmail(String)` variant and `ChangePage` wraps an `InboxChanges`, not raw id
  lists, so step 3 **adds a `SyncCursor::Jmap(String)` variant** (an exhaustive-match
  touchpoint across the workspace). `list_changes_page(cursor, page_token)` then
  calls `Email/changes(sinceState)` and builds an `InboxChanges` from
  `created ∪ updated` (changed) and `destroyed` (removed), carrying the new
  `newState` forward as the cursor; `hasMoreChanges: true` means another page is
  due before the cursor is caught up. (Confirm the exact `InboxChanges` shape in
  `email_api_client/src/domain/models/changes.rs` when wiring this.)
- `get_thread_count` = `Email/query` with a `inMailbox` filter on the inbox role
  (or `Mailbox.totalThreads` when exposed), used for progress.
- Initial backfill: `list_messages_since` / `list_threads` use `Email/query`
  sorted by `receivedAt desc` with `position`/`limit` paging; the `page_token`
  carries the next `position`.

A first `Email/changes` against a very old `sinceState` can return
`cannotCalculateChanges`; the adapter surfaces this as the "resync from scratch"
signal (re-run the query-based backfill and adopt the current `state`), the same
contract Gmail's history-id-too-old path uses.

## 3. Push / new-mail notification

`MailboxSubscriptionClient::subscribe` returns a `ProviderSubscription` shaped for
**Gmail Pub/Sub** (a provider -> Macro webhook with a subscription id and expiry).
JMAP offers two push mechanisms, and the shapes differ:

- **PushSubscription** (RFC 8620 sect. 7.2): Stalwart POSTs a `StateChange` to a
  Macro-hosted callback URL. This matches the webhook shape, **but** it requires
  the Stalwart server to reach Macro. In the dev/rvnops topology Stalwart is on the
  Hostinger VPS reaching rvnops only over WireGuard, and in a real deployment the
  callback would need a public, authenticated Macro ingress that does not exist
  today. **Not used initially.**
- **EventSource** (RFC 8620 sect. 7.3): Macro opens a long-lived SSE connection
  **to** Stalwart (`eventSourceUrl` from the session) and receives `StateChange`
  events. This is client-initiated, so it works through WireGuard and needs no
  inbound path to Macro.

Design: the JMAP provider implements push as an **in-worker EventSource listener**
task per active link (held by the pubsub/sync worker), which on a `StateChange`
for the `Email` type triggers the same incremental-sync path that a Pub/Sub
notification triggers today. `subscribe`/`unsubscribe` register/deregister the
link with that listener rather than calling a provider subscription API; the
returned `ProviderSubscription` is a local handle with a far-future expiry.
**`Email/changes` polling on an interval is the fallback** and the correctness
floor: EventSource only lowers latency; a missed event is caught by the next poll.
This is a deliberate shape mismatch with the Gmail subscription model, documented
here so reviewers do not read it as a missing capability.

## 4. Credential link model (no OAuth)

A Gmail/Outlook link is created by an OAuth consent flow that stores a refresh
token. A JMAP link is created from three caller-supplied values:

1. **Server URL** - the Stalwart JMAP base (e.g. `https://mail.rvnops.io` in prod,
   `http://10.99.0.1:8095` over WG in dev). Per link, never global (see sect. 6).
2. **Username** - the mailbox address (the login principal).
3. **Secret** - an app password **or** a Stalwart API key.

Flow:

- A new API route (parallel to the Google connect route) accepts `{server_url,
  username, secret, auth_kind}`. It verifies the credential by fetching the JMAP
  **session** (`GET /.well-known/jmap`), confirming the `urn:ietf:params:jmap:mail`
  capability and resolving the primary `accountId`.
- On success it writes a `Link` row with `provider = Jmap`, `email_address =
  username`, `server_url`, and the non-secret auth principal; the **secret goes to
  OpenBao** under the same key scheme the OAuth refresh tokens use. No FusionAuth
  OAuth identity is created; the "grant" is the stored secret.
- From there the inbox uses the ordinary sync/backfill/push machinery; the only
  provider-specific pieces are the adapter and the credential gateway.

Persisted schema additions (per link): `server_url TEXT`, `auth_principal TEXT`
(the JMAP login, which differs from `email_address` for admin links), `auth_kind`
(`basic` | `api_key`). The provider Postgres enum gains `'JMAP'`.

## 5. Admin / master linking (delegated inboxes)

Stalwart supports **master-user impersonation**: authenticating as
`"<target>%<master>"` with the master's secret logs in as `<target>` (verified;
the separator is `%`, enabled by the master holding the `impersonate`
permission - a Stalwart extension, not standard JMAP). This lets an admin link any
mailbox on a server without that mailbox's own password.

Macro's privacy model (see `docs/CRM_EMAIL_PRIVACY.md`) keeps mailbox contribution
owned by the contributing member; there is no "admin reads any member's mailbox"
back door, and this design does **not** add one. Admin linking is modeled as a
**delegated inbox owned by the admin's own Macro user**:

- The admin creates a `Link` whose `macro_id` = the admin's Macro user,
  `email_address` = the target mailbox, `auth_principal` = `target%service-principal`,
  `server_url` = that mailbox's server. The secret is the **service principal's**
  API key, not the human admin password.
- The inbox then presents to the admin exactly like any inbox they own; no other
  member gains visibility, and the general CRM/member privacy rules are unchanged.
  Kevin-as-admin links each inbox he wants to see; each is a normal owned link row.
- A dedicated service principal (e.g. `macro-svc` at the server domain) with a custom role
  granting only `impersonate` + JMAP mail scope, authenticated by an API key, is
  the production form. See sect. 8 for provisioning (requires Kevin's separate OK).

`Identity/get` and `EmailSubmission/set` operate on the **target** account, so
sending from a delegated inbox works unchanged under impersonation.

## 6. Multiple servers + the dentistnavigator.com split

Server URL is **per link** (sect. 4), so one Macro instance can host teams whose
mail lives on different Stalwart servers (DPC + Dentist Navigator + Chiropractor
Navigator across two instances). There is no global server setting.

**One mailbox = one server.** The adapter never spans servers for a single inbox.

Caveat to record on affected links: `dentistnavigator.com` mailboxes are currently
**split across two Stalwart instances** - inbound (port 25) lands on the RVNOPS
instance (`:8095`), but mail submitted on 587 is stored in `Sent` on the DPC
instance (`:8085`). Until Kevin consolidates onto one instance, a
dentistnavigator link pointed at `:8095` will see received mail but its
Stalwart-stored **sent copies may live on the other instance** ("sent copies
elsewhere"). Macro records its own sent copy at send time regardless, so threads
still show sent messages; the caveat is only about the provider-side Sent folder.
Do **not** build cross-instance merge logic for this; it is a server-config issue
to be fixed upstream, not in the adapter.

## 7. Optional SMTP relay for Macro system mail

Macro's own transactional mail (user invites, email links, merge requests,
welcome mail) goes through `crates/ses_client`, which already has a `Transport`
enum with two arms:

- `Transport::Ses(aws_sdk_sesv2::Client)` - production/dev default.
- `Transport::Smtp { host, port }` - selected when `SMTP_HOST` is set; used for
  local Mailpit. It is **plaintext, no-auth** (`builder_dangerous`), so it cannot
  talk to a real submission server.

The option: add a `Transport::SmtpAuth { host, port, username, password, starttls
}` arm (or extend `Smtp`) that builds `AsyncSmtpTransport::relay(host)` with
STARTTLS + credentials, selected behind new env config (e.g. `SMTP_AUTH=1` +
`SMTP_USERNAME`/`SMTP_PASSWORD`), pointed at Stalwart submission
(`:5587` STARTTLS). This is small, isolated, and does not touch the mailbox
provider. Secrets come from the environment / OpenBao, never from config files.
Reported finding: **Macro system mail is SES (`aws-sdk-sesv2`), not SMTP**, with
an existing lettre SMTP path only for local Mailpit.

## 8. Enum name and touchpoints

Enum variant: **`UserProvider::Jmap`** (named for the protocol, parallel to Gmail
and Outlook being named for their APIs). Wire/DB string `"JMAP"`. The `%`
impersonation is documented as a Stalwart extension, not standard JMAP.

Adding `UserProvider::Jmap` makes the compiler enumerate every exhaustive match;
the known touchpoints (from `grep`): `crates/email/src/domain/models/link.rs`
(enum + `as_str`), `crates/email_db_client/src/links/types.rs` + `get.rs`
(`DbUserProvider` + row mapping + the Postgres enum migration),
`services/email_service/src/api/middleware/link.rs`,
`.../outbound/{inbox_health,recent_inbox,inbox_source,message_labels,
attachment_access,inbox_lifecycle,token_source}.rs`,
`crates/contacts/.../InboxProvider`, and the `email_e2e` provider catalog. Each is
a small arm; most delegate to the new `JmapApi` service the same way the Gmail arm
delegates to `GmailApi`.

## 9. Delivery sequence and deferred scope

This branch delivers, in order, each step verified before the next:

1. **DONE** - `crates/jmap_client`, the wire client, with integration tests run
   live against the RVNOPS Stalwart `macro-test` dev mailbox (env-gated, skipped
   when unset): session + origin rewrite, mailbox discovery, send-to-self
   round-trip, flags, labels, move, blob download, and master-user impersonation
   (read-only). Retires the real technical risk.
2. **PARTIAL** - `outbound/jmap/convert.rs`: the pure provider-neutral mapping
   layer (role -> `FolderRole`, mailboxes -> `MailFolder`, keywords/membership ->
   `MailboxState`, Gmail-style synthetic `label_ids`), feature-gated behind
   `outbound-jmap` and unit-tested against the real models. **Remaining:** the
   capability-port trait impls (the `JmapApiClientRepository`): `Email` ->
   `Message` (reusing `email_utils::sanitize_email_html` for the HTML body,
   `is_sent`/`is_draft` from the cached role map), `Thread/get`, `Email/changes`
   -> `ChangePage`, contacts, and send via blob upload + `Email/import` +
   `EmailSubmission/set`; plus the `AccessToken`-encoded connection + `JmapClient`
   cache (sect. 1). An adapter-level live test drives the trait methods against
   macro-test.
3. `UserProvider::Jmap` + `DbUserProvider` + the Postgres enum/columns migration
   + a `SyncCursor::Jmap(String)` variant + composition/dispatch arms + the JMAP
   token source/`JmapCredentialsClient`. Adding the enum variant makes
   `cargo check --workspace` print the full touchpoint list as exhaustive-match
   errors to resolve.
4. The credential-based link API route + minimal link path.
5. The `Transport::SmtpAuth` option in `ses_client` (independent, can land anytime).

Deferred / explicitly out of this branch if it grows too large (reported, not
hidden): the full frontend link UI, the EventSource worker wiring into the live
pubsub topology, calendar/contacts parity depth, and the production `macro-svc`
service-principal provisioning (needs Kevin's OK). Integration/e2e on a separate
`stal` dev instance is done only once the backend link + sync path is real.

### What is needed to go to production

- **`macro-svc` service principal** (Kevin's separate OK): on each Stalwart server,
  create a principal with a custom role granting only `impersonate` + JMAP mail
  scope, authenticated by an **API key** (not the human admin password); store the
  key in 1Password/OpenBao; record a teardown line. Admin links then use
  `target%macro-svc` + that key.
- **Public push ingress** if PushSubscription is ever preferred over EventSource;
  otherwise ensure the sync worker can hold EventSource connections to each server
  (network path from the Macro host to each Stalwart JMAP endpoint).
- **DB migration** applied to the production email database for the provider enum
  and the per-link `server_url`/`auth_principal`/`auth_kind` columns.
- **Resolve the dentistnavigator.com instance split** (sect. 6) before pointing a
  production link at it.
- Secrets (link app-passwords/API keys, SMTP relay credentials) provisioned in
  OpenBao; never in config or the repo.

## 10b. Implementation status (2026-11-29, 4th pass)

The pieces section 10 (3rd pass) listed as "not yet built" are now built, compile
offline (CI mode), and are clippy-clean on `email`, `email_api_client`,
`email_service`, and `jmap_client`. On branch `stalwart-jmap` (fork
`kplumlee/macro`), commits `ffb8bd22`, `aaef335f`, `d72ba375`.

- **Sync worker + commands (step 3) - DONE.** `pubsub_workers` now builds a
  second `MailboxSyncService` + `MailboxCommandService` over a JMAP-scoped
  `PgMailboxSync::new_jmap`, driven by `JmapMailboxGateway` (a Gmail-shaped
  adapter mapping the account-wide `jmap_*` methods onto the folder-paged
  pipeline), and spawns `run` + `run_commands`. No live-import pass (one
  account-wide stream). Backfill (`list_threads` -> `MailboxIngest`), incremental
  (`list_changes_page` -> `SyncCursor::Jmap`), and send/reply/flag/label/move all
  run through JMAP. The connect path seeds a `folder_catalog` sync stream so
  discovery claims the link; `POST /email/links/jmap` now returns
  `sync_started: true`.
- **Provider scoping without a pg-enum bind.** `PgMailboxSync` is provider-scoped
  by a `&'static str` (`"OUTLOOK"`/`"JMAP"`); the claim predicates compare
  `l.provider::text = $N`. sqlx cannot bind a custom pg enum as a `query!` input
  param ("no built in mapping for email_user_provider_enum"); the text cast
  avoids it and keeps Outlook behavior byte-identical. `.sqlx` offline cache
  regenerated.
- **EventSource push (step 3) - DONE.** `services/email_service/src/jmap_eventsource.rs`:
  a supervisor keeps one SSE listener per active JMAP link, reconciled every
  30 s, and calls `PgMailboxSync::notify(link_id)` on an `Email` `StateChange`,
  lowering new-mail latency from the 2-minute poll floor to seconds. Capped
  backoff, no hot reconnect loop. Polling stays the correctness floor.
- **Admin-sees-all (admin option B) - enabler DONE + real-key verified.**
  `JmapConnection` carries an optional non-secret `account_id`; `JmapClient::connect_bearer_as`
  / `connect_basic_as` / `connect_as` bind a specific account instead of the
  session primary; the repository connect and the EventSource supervisor thread
  it through; the cache key folds it in. An admin link is then an ordinary link
  whose stored connection is the service Bearer key plus the target account id,
  reusing the whole pipeline. Verified against the real `macro-svc` Bearer key
  (1P `Work - RVNOPS / Stalwart - macro-svc (RVNOPS)`, read via `op`, never
  printed): session HTTP 200, mail capability present, full `Mailbox/get` read
  HTTP 200 (5 mailboxes), EventSource URL advertised (`/jmap/eventsource/`),
  admin `/api/principal` 404/forbidden.
  **Design constraint found:** the service Bearer session lists only its **own**
  account (the macro-svc service account, id `y`); it does not enumerate the mailboxes it
  can impersonate, and admin principal-listing is forbidden for this key. So
  "admin sees all inboxes" by bulk-linking needs each target mailbox's account id
  **out-of-band** (Kevin supplies the id-to-mailbox map, or a higher-privilege
  admin credential enumerates principals). `connect_as` therefore uses a
  requested account id verbatim and lets the server enforce access (impersonated
  accounts are not advertised in `accounts`).

Still remaining (next pass):

- **Minimal UI (step 4).** The "Connect other mail (Stalwart / JMAP)" form in
  `apps/web` connected-accounts settings. Backend (`POST /email/links/jmap`) is
  ready and returns `sync_started: true`.
- **Full mail-flow e2e on a `stal` dev instance (step 5/10).** Code is in place
  and compiles; the live round-trip (link -> secret in OpenBao -> backfill
  ingests -> external message appears via push in seconds -> reply from Macro ->
  flag/move round-trip -> unlink removes secret, with push-latency timings) still
  needs: the `stal` stack running the pubsub workers, OpenBao provisioned
  (namespace `email-links`, `passwords` KV mount, least-privilege static token in
  `EMAIL_LINKS_OPENBAO_TOKEN`), and a test mailbox credential. The underlying
  mailbox ops are already proven live against `macro-test`; this exercises the
  worker + token-source + OpenBao path end to end.

## 10. Implementation status (2026-11-29, 3rd pass)

Delivered and verified:

- **Wire client (`crates/jmap_client`)** - session/mailbox/email/thread/flags/
  labels/move/blob up+download, `Email/import`, filtered `Email/query`,
  master-user impersonation. 7 unit + 4 live tests pass against the RVNOPS
  `macro-test` mailbox (re-run 2026-11-29: `session_and_mailbox_discovery`,
  `import_blob_submit_and_filtered_query`, `send_read_flag_label_move_and_cleanup`,
  `master_user_impersonation_is_read_only` all green).
- **Adapter (`crates/email_api_client/outbound/jmap`, feature `outbound-jmap`)** -
  the full `JmapApiClientRepository` capability ports, per-link `AccessToken`
  (`jmap1:`) encoding, `JmapClient` cache, `SyncCursor::Jmap`. 8 unit + 1 live
  adapter test; clippy clean.
- **Provider enum + DB** - `UserProvider::Jmap` across every enum/match;
  migration `20261129000000_email_provider_jmap.sql`.
- **Service composition (step 1, DONE this pass).** `JmapApi =
  EmailApiClientServiceImpl<JmapApiClientRepository, JmapTokenSource,
  AlwaysAllowRateLimiter>`, composed once in the HTTP server and once in the
  pubsub workers and routed from all five provider-dispatch structs
  (`ProviderRecentInbox`, `ProviderAttachmentBytes`, `ProviderMessageSource`,
  `ProviderMailboxSettings`, `ProviderInboxHealth`). The nine
  `Permanent("not yet composed")` stubs are gone. `cargo check -p email_service`
  and `clippy --lib --bins -D warnings` are clean.
- **Secret store (step 1, DONE this pass).** `email_service::outbound::
  email_link_secrets` - an `EmailLinkSecretStore` trait with an OpenBao-backed
  impl, an `Unavailable` fallback, and an in-memory test store. The stored value
  is the encoded `jmap1:` string; the key is `link_id`. OpenBao is reached with
  a **static, namespace-scoped service token** (not the per-team JWT login
  `crates/passwords` uses): `openbao_client::Session::from_static_token` was
  added so a pre-issued token addresses the KV mount. Email-link secrets live in
  a dedicated OpenBao **namespace** `email-links` whose KV v2 mount is named
  `passwords` (the generated client hard-codes that mount path), so the existing
  read/write/metadata/destroy calls reach it with `X-Vault-Namespace: email-links`.
  Config: `OPENBAO_ADDRESS` + `EMAIL_LINKS_OPENBAO_TOKEN` (both optional; absent,
  JMAP links compose against the `Unavailable` store rather than failing
  startup). `JmapTokenSource` reads the string and returns it verbatim as the
  `AccessToken`, with the same edge-triggered `needs_reauth` health transitions
  the Gmail token source uses.
- **Credential link API (step 2, DONE this pass).** `JmapLinkService`
  (`outbound/jmap_links.rs`) validates caller credentials by opening a real JMAP
  session, upserts the `email_links` row, writes the secret under the row id,
  and supports reauth (overwrite) and secret removal. Routes:
  `POST /email/links/jmap` (201 + link id; `sync_started: false` - no sync is
  enqueued yet, see below), `POST /email/links/jmap/{link_id}/reauth` (204);
  `DELETE /email/links/{id}` drops the JMAP secret only for an owned link (a
  delegated-access unlink leaves the owner secret intact). Admin/delegated mode builds a
  `target%service-principal` login for the session and stored connection while
  the stored `email_address` stays the target mailbox (privacy model unchanged;
  `docs/CRM_EMAIL_PRIVACY.md`). Pure unit tests cover principal construction,
  connection round-trip, and the connect-error mapping.

Not yet built (reported, not hidden) - remaining for the next pass:

- **Sync worker (step 3) - the largest remaining piece.** A JMAP mailbox is
  synced through the capability ports `MailboxSyncClient::{get_thread_count,
  list_changes_page}` + `list_threads`/`list_messages[_since]`, which the
  adapter implements and the live test exercises. There is, however, **no worker
  that drives them for a non-Gmail provider**: Gmail's `backfill`/`inbox_sync`
  pubsub workers are Gmail-typed (`BackfillGmail`, `GmailHistoryService`), and
  the provider-neutral `MailboxSyncService` (used by Outlook) is built around a
  **per-folder paged** model (`claim_stream`/`FolderPass`/`commit_page`), whereas
  JMAP `list_changes_page` is **account-wide** and `ChangePage`-shaped (like
  Gmail history, not Outlook's folder delta). JMAP therefore needs a **dedicated
  account-wide sync worker** that: (a) on first run backfills via `list_threads`
  and projects each message through the reusable provider-neutral ingest
  (`email::domain::mailbox::MailboxIngest`); (b) incrementally applies
  `list_changes_page(cursor)` (`created`=upsert, `updated`=keyword refresh,
  `destroyed`=delete) and persists `SyncCursor::Jmap(account_state)`; (c) handles
  the `cannotCalculateChanges`/`OutdatedCursor` resync signal. Seam already in
  place: the Outlook stream-claim query (`crates/email/src/outbound/mailbox_pg.rs`)
  is hard-coded `l.provider = 'OUTLOOK'`, so JMAP links are cleanly excluded and
  a JMAP worker can claim on `provider = 'JMAP'` without racing the Outlook one.
- **EventSource push listener - DONE (wire mechanism), worker wiring remains.**
  `JmapClient::open_event_source` + `EventSourceStream`/`StateChange` are built
  and live-tested against `macro-test` over WireGuard (a StateChange touching
  `Email` is observed after an import). What remains is driving it from the sync
  worker: on each `Email` StateChange, run the same incremental `list_changes_page`
  path a poll runs. `Email/changes` polling stays the correctness floor; the
  listener only lowers latency.
- **Minimal UI (step 4).** A "Connect other mail (JMAP / Stalwart)" form in the
  connected-accounts settings (server URL, email, password/API key, admin toggle
  for team admins) calling `POST /email/links/jmap`. Backend is ready.
- **E2E on a `stal` dev instance (step 5).** Requires: a Macro dev stack with the
  migration applied and OpenBao provisioned with the `email-links` namespace +
  KV mount + a least-privilege static token in `EMAIL_LINKS_OPENBAO_TOKEN` (the
  prod deployment is provisioning the same mount). The underlying mailbox
  operations (send/sync/read/label/trash/impersonation) are already proven live
  against `macro-test`; the e2e adds the link API + token source + OpenBao +
  sync-worker path once the worker (step 3) exists.

### What is needed to go to production (updated)

- **`macro-svc` service principal** (unchanged; Kevin's separate OK): per server,
  a principal with `impersonate` + JMAP mail scope, API-key auth; admin links use
  `target%macro-svc` + that key.
- **OpenBao provisioning** (the prod deployment agent is doing this): namespace
  `email-links`, a KV v2 mount named `passwords` (`cas_required`), a
  least-privilege policy over `passwords/*`, and a **static service token** for
  email_service placed in `EMAIL_LINKS_OPENBAO_TOKEN`; `OPENBAO_ADDRESS` set
  (`http://openbao:8200` in the compose topology). Include OpenBao in backups.
  *(Reconciliation note: the coordinator's brief said "KV v2 mount
  `macro/email-links/`". The generated `openbao_client` hard-codes the mount name
  `passwords`, so the equivalent reachable shape is the namespace `email-links`
  with a `passwords` mount. Either the provisioner uses that shape, or the
  `openbao_client` generated spec gains an `email-links` mount; the adapter code
  is a one-line namespace constant either way.)*
- **DB migration**, **dentistnavigator.com instance split** (section 6), and
  secrets in OpenBao - unchanged from the list above.
