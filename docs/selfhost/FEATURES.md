# Macro self-host: disabled / stubbed / gated / SaaS-dependent features

Branch `selfhost/features` (fork `kplumlee/macro`, off `deploy/prod`). Author: PlumCode (Claude Opus 4.8). Started 2026-11-29.

**Scope of this doc / branch:** every integration or feature that is disabled, stubbed, plan-gated, feature-flag-gated, or SaaS-dependent when Macro runs in self-host (`Environment=local`, `--no-doppler --env-file`). For each: what it does for users, how it is gated, what it needs, and a plan — one of:

- **(a) Works with config only** — just needs a real key/endpoint. Paid services flagged.
- **(b) Self-hosted replacement** — a service we run (LiveKit, faster-whisper, LiteLLM, OTel/Prometheus, env-file instead of Doppler, ntfy/none for push).
- **(c) Remove the gate** — treat every team as fully entitled (enterprise/unlimited), no Stripe. ONE config switch, not scattered hacks.
- **(d) Needs Kevin** — an external account / OAuth app he must create, or a paid key. Exact steps + callback URLs on `https://macro.rvnops.io`.

Costs are flagged explicitly. No secret values appear here (names/booleans/paths only).

**Not in this branch (owned elsewhere):**
- S3/SQS/DynamoDB → MinIO/ElasticMQ/dynamodb-local, SES→SMTP, backups, OpenBao bring-up, FusionAuth Google IdP → **`deploy/prod`** (deploy agent).
- User mailbox provider (Gmail/JMAP send/sync/read) → **`stalwart-jmap`** (mail agent). This doc covers only the Google/MS **OAuth app** gating, not the mail transport.

---

## 0. The self-host switch (design)

A single env var, read in a small number of composition points. Default **off** → upstream behavior unchanged, so future upstream merges stay clean. When on:

- Feature-flag provider → static "all flags enabled" (with an allowlist for genuinely experimental/kill-switch flags that must stay off).
- Plan/tier resolver → top tier (Enterprise/unlimited) for every team; **no Stripe calls**.
- `AiUsageBilling` → `Disabled` (no metering blocks / overage charges).

Proposed name: **`SELFHOST_ALL_FEATURES`** (bool). Set by the stack's env file. Exact wiring: §1–§2 below. TBD after agent inventory: the exact composition points.

---

## 1. Inventory table

| # | Feature / integration | What it does for users | Gate (mechanism + file:line) | Plan | Status |
|---|---|---|---|---|---|
| | **Entitlements / billing** | | | | |
| 1 | AI usage billing (`ai_billing`) | Meters AI spend; caps free plan, charges overage | `AiUsageBilling` enum from config bool; `AI_USAGE_*_ALLOWANCE_CENTS` (5 required) | (c) | TODO |
| 2 | Plan tiers (Free/Premium/Business/Max) | Gates seats, AI allowance, features | plan resolved from Stripe subscription → enum (resolver TBD) | (c) | TODO |
| 3 | Stripe (`stripe_inbox`) | Subscription/billing webhooks | `STRIPE_SECRET_KEY`, price IDs, `STRIPE_WEBHOOK_SECRET_KEY` (placeholders) | (c) disable | TODO |
| 4 | Quotas (`user_quota`, `rate_limit`) | Per-plan limits | TBD | (c) | TODO |
| | **Feature flags / analytics** | | | | |
| 5 | Feature flags (`feature_flags`) | Gate rollout of features | PostHog (`posthog`/`posthog_local`); missing key ⇒ `is_enabled`=false | (c) all-on | TODO |
| 6 | Product analytics (`analytics_client`) | PostHog product events | `POSTHOG_API_KEY` placeholder | (c)/no-op | TODO |
| | **AI / LLM** | | | | |
| 7 | LLM providers (`anthropic`, `ai_engine`, agent router) | All AI chat/agents | dummy keys `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `FIREWORK_API_KEY`, `CEREBRAS_API_KEY`, `COHERE_API_KEY` | (b) LiteLLM / (d) | TODO |
| 8 | Embeddings (`embedding`) | Vector search index | provider TBD | (b) LiteLLM / (d) | TODO |
| 9 | Web search (`web_search`) | Agent web search | provider key TBD | (a)/(b) Firecrawl | TODO |
| 10 | Image generation (`image_generation`) | AI image gen | provider key TBD | (a)/(b)/(d) | TODO |
| 11 | model_emulator | Dev fake LLM | `MODEL_EMULATOR` API key var | ref only | TODO |
| 12 | Cursor/Codex cloud agents | External coding agents | `CURSOR_API_KEY_KMS_KEY_ID`, `CODEX_OAUTH_KMS_KEY_ID` | (c) disable / (d) | TODO |
| | **Observability / secrets** | | | | |
| 13 | Datadog logs/traces (`macro_entrypoint`) | Observability | exporter choice TBD (datadog_fmt.rs/grafana.rs) | (b) OTel/Prom | TODO |
| 14 | genai_telemetry | LLM telemetry | export target TBD | (b) OTel | TODO |
| 15 | Doppler (secrets/config) | Runtime config/secrets | `--no-doppler --env-file` seam | (b) env-file | TODO |
| 16 | AWS Secrets Manager (`secretsmanager_client`) | Runtime secret fetch | `LOCAL_AWS_URL`/LocalStack | (b)/deploy | TODO |
| | **Calls / transcription / push** | | | | |
| 17 | Calls (`call`, LiveKit) | Audio/video calls | `LIVEKIT_SERVER_URL/API_KEY/API_SECRET` (placeholder) + metered via ai_usage | (b) LiveKit | TODO |
| 18 | Transcription (`services/transcription`) | Call/meeting transcripts | provider TBD | (b) faster-whisper | TODO |
| 19 | Dictation (`dictation`, Whisper) | Voice→text | Whisper API; base-url TBD | (b) faster-whisper | TODO |
| 20 | Device push (`notification_service`, APNS/FCM via SNS) | iOS/Android push | `SNS_APNS/FCM_PLATFORM_ARN` | (d)/(b) ntfy/none | TODO |
| | **Integrations / connectors** | | | | |
| 21 | GitHub App (`github`) | Repo sync, PRs, GitHub login | `GITHUB_*` OAuth+sync+webhook (placeholder) | (d) | TODO |
| 22 | Slack (`slack_integration`, import) | Slack import/MCP | `SLACK_IMPORT_ENABLED=false`, `SLACK_MCP_*` | (d) | TODO |
| 23 | Google OAuth (Gmail/Calendar/Drive) | User mail/calendar link | `GOOGLE_CLIENT_ID/SECRET` (placeholder) | (d) | TODO |
| 24 | Microsoft OAuth (Outlook) | MS mail/calendar link | MS creds (placeholder) | (d) | TODO |
| 25 | Pipedream connectors (`connectors`) | Third-party connectors | `PIPEDREAM_*` | (d)/(c) | TODO |
| 26 | Importers (hubspot/jira/linear/notion/granola) | One-time data import | per-connector OAuth/token | (d) opt-in | TODO |
| 27 | Cal.com (`cal`) | External scheduling | `CAL_WEBHOOK_SECRET_KEY` | (d)/(c) | TODO |
| 28 | WhatsApp (`whatsapp_*`, whatsmeow) | WhatsApp messaging | self-contained protocol? | TBD | TODO |
| 29 | Loops (`loops_client`) | Lifecycle/marketing email | boot-required? | (c) disable | TODO |
| 30 | Unfurl (`unfurl_service`) | Link previews | SaaS key? | (a)/self | TODO |
| 31 | Meta pixel (`META_*`) | Marketing tracking pixel | config-loaded, inert | (c) disable | TODO |
| 32 | CapSolver (`capsolver_emulator`) | CAPTCHA solving for agents | `CAPSOLVER_API_KEY` empty=off | (c) off / (d) | TODO |
| 33 | Daytona (agent sandbox) | Cloud sandbox for agent code | `DAYTONA_API_KEY` empty; `DEV_DANGEROUS_LOCAL_CONTAINERS=true` uses local docker | (b) local docker | TODO |
| 34 | Grokbots / MCP bot users (`bots`, `bot_token`) | AI agents connect via MCP | bot user+token creation | (a) enable | TODO |

(Status fills in as each is built. Rows refined from agent inventory.)

---

## 2. Build detail (per feature)

_Filled in as features are built. Each: gate found, change made, config switch, tests, verification._

---

## 3. Integration notes for `deploy/prod`

_Things the deploy agent needs from this branch: new env vars the switch introduces, any new compose services (LiveKit, faster-whisper, OTel collector) to drop into the stack, and any secret names._

- `SELFHOST_ALL_FEATURES=true` must be set in `macro-prod.env` (the switch).
- Compose snippets for self-hosted replacements live in `infra/selfhost/` (pinned images, healthchecks, restart policies, named volumes, memory limits).
- (more as built)

---

## 4. Things Kevin must create / approve (with cost)

_Consolidated (d) list: external accounts, OAuth apps (with exact callback URLs), paid keys._

- (filled from inventory)
