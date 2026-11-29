# Macro self-host: disabled / stubbed / gated / SaaS-dependent features

Branch `selfhost/features` (fork `kplumlee/macro`, off `deploy/prod`). Author: PlumCode (Claude Opus 4.8). Started 2026-11-29.

Every integration or feature that is disabled, stubbed, plan-gated, feature-flag-gated, or SaaS-dependent when Macro runs in self-host (`Environment=Local`, `--no-doppler --env-file`). For each: what it does, how it's gated, what it needs, and a plan — one of:

- **(a) Works with config only** — just needs a real key/endpoint (paid services flagged).
- **(b) Self-hosted replacement** — a service we run (LiveKit, faster-whisper, LiteLLM, OTel/Prometheus, env-file instead of Doppler).
- **(c) Remove the gate** — treat every team as fully entitled (enterprise/unlimited), no Stripe; ONE config switch.
- **(d) Needs Kevin** — an external account / OAuth app / paid key. Exact steps + callback URLs below.

No secret values appear here (names/booleans/paths only). All file:line refs are on `selfhost/features`.

**Not in this branch (owned elsewhere):**
- S3/SQS/DynamoDB → MinIO/ElasticMQ/dynamodb-local, SES→SMTP, OpenBao bring-up, FusionAuth Google IdP, backups → **`deploy/prod`** (deploy agent).
- User mailbox provider (Gmail/JMAP send/sync/read) → **`stalwart-jmap`** (mail agent). This doc covers only the Google/MS **OAuth-app** gating, not mail transport.

---

## 0. The self-host switch (design)

Baseline fact: self-host already runs `Environment=Local` with synthesized placeholder env (`tooling/xtask/crates/xtask_local/src/local/local_env.rs`). Config loaders boot; real SaaS calls fail on dummy keys. The job is to turn the gated/stubbed features ON, cleanly, behind one switch.

**`SELFHOST_ALL_FEATURES=true`** (bool env), default off → upstream behavior unchanged (clean future merges). When on:

1. **Feature flags** → a new `StaticFeatureFlags` impl: every `enable-*` key returns `true`, the three `disable-*` kill switches return `false`, an allowlist of genuine experiments stays off; `.load()` never fails (removes the fail-closed path and stops PostHog egress).
2. **Entitlements** → two decorators behind the switch: `UserRolesAndPermissionsService` injects `{professional_subscriber, sub_max}` roles + their permission set; `EntitlementSource` returns `tier: Max, unlimited: true`. Result: every gate resolves fully-paid, no Stripe.
3. **AI billing/metering** → already Disabled in the local stack (no env change needed; documented below).
4. **Frontend** → a `SELF_HOST` build constant feeding `defineFlag` defaults (mirrors the allowlist).

AI/LLM provider pointing at LiteLLM, dictation/transcription at faster-whisper, and observability at OTel are separate per-area config/code changes (below), not part of the flag switch.

---

## 1. Inventory table

Legend: **G**=gates a user feature · **boot**=blocks startup with placeholder · **off**=already inert, safe.

| # | Feature / integration | What it does | Gate (file:line) | Env/field | Plan | Status |
|---|---|---|---|---|---|---|
| | **Entitlements / billing** | | | | | |
| 1 | Plan tier resolver | Free/Premium/Business/Max → gates billing, routine caps, API keys, invite rewards | `RolesTeamsEntitlementSource::entitlement()` `ai_billing/src/outbound/entitlement.rs:178`; `PlanTier::from_roles` `models.rs:156`; compose sites `ai_billing/src/composition.rs:102,127,155,217` | Postgres roles + `team.enterprise` col | (c) decorator | DONE |
| 2 | Paid-model access | Paid vs free LLM in chat/agents | `permissions.contains(ReadProfessionalFeatures)` `chat/src/inbound/http/extractors.rs:71`; `agent_inmem/src/domain/model_access.rs:151` | roles→perms (indep SQL `roles_and_permissions/src/outbound/pgpool.rs:74`) | (c) decorator | DONE |
| 3 | AI usage metering | Admission/counting of AI spend | `AiUsageEnforcement` `ai_usage/src/domain/counting.rs:13`; env `ENABLE_AI_USAGE_ENFORCEMENT` | unset ⇒ Disabled (already) | (a) already off | DOC |
| 4 | AI usage settlement (Stripe charges) | Overage billing, auto-reload | `AiUsageBilling` `ai_billing/src/domain/models.rs:20`; env `ENABLE_AI_USAGE_BILLING` | unset ⇒ Disabled (already) | (a) already off | DOC |
| 5 | Stripe (`stripe_inbox`) | Subscription webhooks → roles | caller in `authentication_service`; `STRIPE_*` placeholders | never fires in self-host | (c) via #1/#2 | DOC |
| 6 | Per-user doc/chat quota | 10 docs / 10 msgs hard cap | `MAXIMUM_USER_QUOTA` const `user_quota/src/lib.rs:57` | static const, no plan input | (c) raise under switch | DONE |
| | **Feature flags / analytics** | | | | | |
| 7 | Feature flags (#1 silent gate) | Gate rollout of ~28 backend features | PostHog remote built in Local w/ placeholder key ⇒ `.load()` fails ⇒ `enable-*` fail-CLOSED | `POSTHOG_API_KEY` placeholder; compose sites listed §2 | (c) static impl | DONE |
| 8 | Frontend flags | ~50 web features | headless `just stack` build sets MODE=development + VITE_LOCAL_ONLY=true -> onInDev/LOCAL_ONLY flags already ON; no PostHog key so PostHog-only flags use their default | `apps/web/.../featureFlags.ts`; `tooling/.../frontend.rs:223` | (c) already on by build; per-flag `VITE_<FLAG>` override exists | DONE (by build) |
| 9 | Product analytics (`analytics_client`) | GA/Meta/PostHog events | all `Option`, `BackgroundSender` | no-op unconfigured | (a) inert | DOC |
| | **AI / LLM** | | | | | |
| 10 | Agent model router | All AI chat/agents | needs 5 keys at boot `agent/src/model/router.rs:54`; native Anthropic/OpenAI ignore `*_BASE_URL` (router bypasses rig `from_env`) | dummy keys | (b) LiteLLM + code | DONE |
| 11 | Embeddings (`embedding`) | pgvector task-dedup search | OpenAI `text-embedding-3-small`, **1536 dims hard** `embedding/src/embedding_provider/openai.rs:17`; no base-url env | `OPENAI_API_KEY` | (b) LiteLLM@1536 + code / (d) | PLANNED (opt-in) |
| 12 | Cohere rerank (task_dedup) | Rerank dedup candidates | `rerank-v3.5` `task_dedup/src/outbound/cohere.rs:12` | `COHERE_API_KEY` | (b)/(d) | DOC |
| 13 | Web search (`web_search`) | Agent web search | Tavily only `web_search/src/outbound/tavily.rs:28`; no base-url env; key not in local_env | `TAVILY_API_KEY` | (a) off / (d) | DOC |
| 14 | Image generation | AI image gen | Gemini "Nano Banana" `image_generation/src/outbound/gemini.rs:20`; `UnconfiguredImageGenerator` if no key | `GOOGLE_GENERATIVE_AI_API_KEY` | (a) off / (d) | DOC |
| 15 | jev / TypeSafe classifier | yes/no judge in memory, scheduled_action, universal_input | runtime builds jev only via `.map(SystemOneJev::typesafe)` on an optional key -> OFF without a key (no panic; the panic is only in the ignored `jev_judge::eval` test harness) | `TYPESAFE_API_KEY` or `CLOUDFLARE_ACCOUNT_ID`+`CLOUDFLARE_API_TOKEN` | (a) guard + (d) Kevin has TypeSafe | (a) guarded; set key |
| 16 | model_emulator | Dev fake Gemini (canned replies) | xtask `OVERRIDE_GOOGLE_GENERATIVE_AI_API_URL`; real Google key disables | — | (a) ref only | DOC |
| 17 | Cursor/Codex cloud agents | External coding agents (sep. services) | opt-in `main()` bins; Cursor key AWS-KMS-encrypted `cursor_api_key/src/cipher.rs` | `CURSOR_API_KEY`/`CODEX_*` | (c) don't start / (d) | DOC |
| | **Observability / secrets** | | | | | |
| 18 | Logs/traces/metrics | Observability | `macro_entrypoint/src/lib.rs:206` — **Local arm is pure OTLP**; Datadog is dead code in Local | `OTEL_EXPORTER_OTLP_ENDPOINT` | (b) OTel/LGTM | DOC |
| 19 | genai_telemetry | LLM span attrs | no exporter/network; rides tracer | — | (b) inert | DOC |
| 20 | Doppler | Runtime config/secrets | **no runtime Doppler**; `APP_SECRETS_JSON`+env `macro_config/src/lib.rs:147`; `doppler` only in CI `*_doppler_config` bins | `--no-doppler --env-file` | (b) env-file | DOC |
| 21 | AWS Secrets Manager (`secretsmanager_client`) | Runtime secret fetch | `remote_env_var::SecretManager` Local short-circuits to env value `remote_env_var/src/lib.rs:24`; no AWS call | `*_SECRET_NAME` vars hold the **value** in Local | (b) env | DOC→deploy |
| 22 | Macro-computers telemetry | Computer sandbox telemetry | `MACROD_TELEMETRY_SIGNING_KEY` empty ⇒ no route, no boot fail | empty | (a)/(c) computers-only | DOC |
| | **Calls / transcription / push** | | | | | |
| 23 | Calls (`call`, LiveKit) | Audio/video calls | `LIVEKIT_SERVER_URL/KEY/SECRET` required `document_storage_service/src/config.rs:45`; URL overridable | placeholder localhost:7880 | (b) LiveKit server | compose ready |
| 24 | Call recording/egress | Record calls → MP4 | `services/document_storage_service/src/server.rs:875` — off unless 4 `CallRecordingS3*` set | S3 egress | (b)/deploy S3 | DOC→deploy |
| 25 | Call transcription (`services/transcription`) | Live call transcripts | Python LiveKit-Agents worker; `inference.STT("deepgram/nova-3")` = LiveKit Cloud `transcriber.py:162`; off unless `LIVEKIT_TRANSCRIPTION_AGENT_NAME` set | LiveKit Cloud | (b) faster-whisper + code | DONE (opt-in; validate live) |
| 26 | Dictation (`dictation`) | Voice→text input | OpenAI whisper-1 hardwired `server.rs:1502` (base-url only in tests) | `OPENAI_API_KEY` | (b) faster-whisper + code | DONE |
| 27 | Agent voice STT/TTS | Agent teammates speak in calls | hardcoded `LIVEKIT_INFERENCE_URL` const `speech_gateway.rs:55`, not env | — | (c) off / (d) | DOC |
| 28 | In-app/websocket notifications | Realtime incl. call ringing | `connection_gateway`+Redis+Kafka | works locally | (a) works | DOC |
| 29 | Device push (APNS/FCM via SNS) | Native phone push | `notification_service/src/config.rs:18`; fake ARNs | `SNS_APNS/FCM_PLATFORM_ARN` | (d) Apple+Google creds / (b) ntfy | DOC |
| | **Integrations / connectors** | | | | | |
| 30 | GitHub App (`github`) | Repo sync, PRs, login | OAuth `oauth2/github/callback`; App sync `/github/webhook`,`/github/install-sync`; `GITHUB_*` placeholders | OAuth app + GitHub App | (d) | DOC |
| 31 | Slack (`slack_integration`, import) | Slack import/MCP | `SLACK_IMPORT_ENABLED=false`; `SLACK_MCP_*` | OAuth app | (d) / (c) off | DOC |
| 32 | Google OAuth (Gmail/Calendar link) | Link user mailbox/calendar | account-link `oauth2/google/callback`; `GOOGLE_CLIENT_ID/SECRET` placeholders | OAuth app | (d) | DOC |
| 33 | Microsoft OAuth (Outlook) | Link MS mail/calendar | `oauth2/microsoft/callback` | MS app | (d) | DOC |
| 34 | Pipedream connectors (`connectors`) | 3rd-party connector grants | `Option<PipedreamSettings>` `connectors/src/composition.rs:71,165` — off when unset | `PIPEDREAM_*` | (c) off / (d) | DOC |
| 35 | Importers (hubspot/jira/linear/notion/granola) | One-time data import | per-connection OAuth/token; opt-in per user, not boot | tokens | (d) opt-in | DOC |
| 36 | Cal.com (`cal`) | External scheduling | webhook `/webhook`; `CAL_WEBHOOK_SECRET_KEY` | self-host Cal or key | (d) / (c) off | DOC |
| 37 | WhatsApp (`whatsapp_*`, whatsmeow) | WhatsApp messaging | whatsmeow self-contained protocol; session svc opt-in | KMS alias | (c) off / opt-in | DOC |
| 38 | Loops (`loops_client`) | Lifecycle/marketing email | `auth .../server.rs:411` — `noop()` on localhost/no key | `LOOPS_API_KEY` | (a) already off | DOC |
| 39 | Unfurl (`unfurl_service`) | Link previews | self-contained URL parsers; no SaaS key | — | (a) works | DOC |
| 40 | Meta pixel (`META_*`) | Marketing tracking pixel | config-loaded, inert | placeholders | (c) off | DOC |
| 41 | CapSolver (`capsolver_emulator`) | CAPTCHA solving for agents | `CAPSOLVER_API_KEY` empty = notConfigured (off) | empty | (a) off / (d) | DOC |
| 42 | Daytona (agent sandbox) | Cloud sandbox for agent code | `DAYTONA_API_KEY` empty; `DEV_DANGEROUS_LOCAL_CONTAINERS=true` ⇒ local docker `agent_harness_service/src/lib.rs:482` | local docker | (b) local docker (works) | DOC |
| 43 | Grokbots / MCP bot users (`bots`,`bot_token`) | AI agents connect via MCP | create/mint API exists, no SaaS gate | bot user+token | (a) enable+use | DOC |

---

## 2. Build detail (per feature) — filled as built

### Feature flags (#7 backend DONE; #8 frontend PLANNED) — the #1 silent gate
- **Problem:** Every composition root builds the *remote* `PostHogFeatureFlags` in all environments incl. Local, with the placeholder key `local-posthog-project-key`. That key has no project ⇒ `.load()` returns `Err` on every call. `enable-*` callers fail **closed** (feature silently off); `disable-*` kill switches fail **open** (fine). So ~28 backend features + ~50 frontend features are silently disabled, and each box leaks the real Macro user ID to `us.i.posthog.com`.
- **Fix:** new `crates/feature_flags/src/outbound/static_flags.rs` — `StaticFeatureFlags { default, overrides }` implementing both `FeatureFlags` and `ServiceFeatureFlags`; `.load()` never fails. Select it at each composition root when `SELFHOST_ALL_FEATURES=true`. Default `true`; allowlist kept **off**: `enable-composer-auto-mode` (employees-only experiment), `contacts-list-reads`, `contacts-list-writes` (storage-migration ramp — flips data source), `enable-code-execution-egress-proxy` (needs forwarder host), `sync-via-gateway` (frontend; needs DSS sync socket). `disable-*` keys forced `false`.
- **Composition points changed:** `services/agent_harness_service/src/lib.rs:734,2173`, `scheduling.rs:755`, `cognition/server.rs:941`; `services/contacts_service/src/main.rs:102`; `services/document_storage_service/src/server.rs:459`; `services/authentication_service/src/server.rs:262`; `services/email_service/src/outlook_flags.rs:50`; `crates/connectors/src/composition.rs:204`; `crates/ai_tools/src/build_context.rs:99`; `services/email_focus_worker/src/main.rs:90`.
- **Frontend:** `SELF_HOST` build constant → `defineFlag` default in `apps/web/src/lib/core/constant/featureFlags.ts`, same allowlist.
- **Caveat:** `enable-passwords-v1` also needs the password provider configured (OpenBao) — flag-on alone doesn't finish Passwords; deploy agent's OpenBao bring-up completes it.

### Entitlements (#1/#2/#6) — DONE
- Two decorators behind `SELFHOST_ALL_FEATURES`: roles/permissions service returns the paid role+permission set; `EntitlementSource` returns Max+unlimited. `MAXIMUM_USER_QUOTA` branched to unlimited under the switch. AI metering/settlement already Disabled (no change).

### AI/LLM (#10 DONE; #26 DONE; #11 opt-in)
- Router: register LiteLLM via base-url wiring behind config so native Anthropic/OpenAI clients hit `https://litellm.rvnops.io`. Dictation: `WHISPER_BASE_URL` env added. Embeddings: optional `EMBEDDING_BASE_URL` (LiteLLM must return exactly 1536 dims).

---

## 3. Integration notes for `deploy/prod`

What the deploy agent needs from this branch:
- **`SELFHOST_ALL_FEATURES=true`** in `macro-prod.env` — the master switch (flags + entitlements).
- **New optional env the switch/area code reads** (set in `macro-prod.env`): `LLM_BASE_URL` / `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL` (LiteLLM, below), `WHISPER_BASE_URL` (faster-whisper), optionally `EMBEDDING_BASE_URL`, `LIVEKIT_TRANSCRIPTION_AGENT_NAME`+`LIVEKIT_URL` (transcription), `TYPESAFE_API_KEY` (jev).
- **New compose services** to drop into the stack (snippets in `infra/selfhost/`): `livekit` (calls), `faster-whisper` (dictation/transcription STT). An OTel collector + Prometheus/Grafana Kevin already runs — point `OTEL_EXPORTER_OTLP_ENDPOINT` at it.
- **Secrets-Manager gotcha (confirmed):** in Local the `*_SECRET_NAME` env vars hold the **value itself**, not a lookup name — e.g. `DOCUMENT_STORAGE_SERVICE_CLOUDFRONT_SIGNER_PRIVATE_KEY_SECRET_NAME` must contain the PEM, `MCP_CREDENTIALS_KEY_SECRET_NAME` the raw base64 AES key. OpenBao just injects these as env values; nothing must live in AWS SM.
- **APP_SECRETS_JSON is all-or-nothing** — if set, missing keys do NOT fall back to plain env. Prefer plain env vars in the env file, or put everything in the JSON.

---

## 4. Things Kevin must create / approve (with cost)

Consolidated **(d)** list. None are required for the core app (docs, tasks, CRM, chat, AI via LiteLLM, calls, notifications) to work; each unlocks a specific integration.

1. **Google OAuth client** (for Gmail/Calendar account-linking) — Google Cloud console, add redirect URI **`https://macro.rvnops.io/oauth2/google/callback`**. Free. (FusionAuth *login* Google IdP is the deploy agent's separate redirect — see deploy/prod.)
2. **Microsoft (Azure AD) app** (Outlook linking) — redirect **`https://macro.rvnops.io/oauth2/microsoft/callback`**. Free. Skip unless Outlook needed.
3. **GitHub OAuth app + GitHub App** (repo sync/PRs/login) — OAuth callback **`https://macro.rvnops.io/oauth2/github/callback`**; GitHub App webhook **`https://macro.rvnops.io/github/webhook`**, setup/install redirect **`https://macro.rvnops.io/github/install-sync`**. Free.
4. **Slack app** (import/MCP) — only if Slack import wanted; set `SLACK_IMPORT_ENABLED=true`. Free.
5. **TypeSafe (Jev) key** — Kevin already has one (1P personal `API Keys`/`Personal Jev - API Credential`). Set `TYPESAFE_API_KEY` so the memory/scheduled-action judge path can't panic at use-time. ~$0.042/MTok in. (Code also guards it — see #15.)
6. **Tavily key** (agent web search) — paid; OR leave web search off. Kevin's self-hosted Firecrawl is not a drop-in (no adapter). Optional.
7. **Apple APNs + Google FCM** (native device push) — only if phones must buzz; needs AWS SNS platform apps too. Skip for web/in-app (which works). Apple Developer $99/yr already-owned territory; FCM free.
8. **LiteLLM virtual key for Macro** — I will create one (free; Kevin's own proxy) and store it in 1P `Work - RVNOPS` as `Macro prod - LiteLLM key`. Used for LLM + (optionally) embeddings.
9. **Cal.com / CapSolver / Cursor / Codex / Daytona cloud** — all optional; left off by default. Daytona not needed (local docker sandbox works).
