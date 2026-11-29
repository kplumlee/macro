# infra/selfhost — drop-in services for the Macro self-host

Production-ready compose snippets for the self-hosted replacements that the
`selfhost/features` branch wires Macro to reach. The deploy agent drops these
into the `macro-prod` compose project (same network as the app) and sets the
matching env in `macro-prod.env`. Each file documents its own env wiring.

| File | Replaces (SaaS) | Macro env to set | FEATURES.md |
|---|---|---|---|
| `livekit.compose.yml` + `livekit.yaml` | LiveKit Cloud | `LIVEKIT_SERVER_URL=http://livekit:7880`, `LIVEKIT_API_KEY`, `LIVEKIT_API_SECRET`, `LIVEKIT_URL=ws://livekit:7880` | #23 |
| `faster-whisper.compose.yml` | OpenAI Whisper API | `WHISPER_BASE_URL=http://faster-whisper:8000/v1` | #26 (#25 opt-in) |

## Observability (no snippet needed)
Macro's Local arm is pure OTLP. Point it at the OTel collector Kevin already
runs: `OTEL_EXPORTER_OTLP_ENDPOINT=http://<collector>:4317` (gRPC). Logs,
traces, and metrics all flow there; there is no Datadog dependency and no
`/metrics` scrape endpoint (metrics are OTLP push). FEATURES.md #18–#22.

## LLM (no snippet — uses Kevin's LiteLLM)
Set `OPENAI_BASE_URL=https://litellm.rvnops.io/v1` and
`ANTHROPIC_BASE_URL=https://litellm.rvnops.io` (LiteLLM's Anthropic
passthrough) plus a LiteLLM virtual key as both `OPENAI_API_KEY` and
`ANTHROPIC_API_KEY`. The 5 router keys still just need to be non-empty.
FEATURES.md #10. Validate a real agent turn before calling it done; confirm
LiteLLM serves the model ids Macro requests (default `claude-opus-4-8`) or map
them in LiteLLM.

## The master switch
`SELFHOST_ALL_FEATURES=true` in `macro-prod.env` turns on the feature-flag and
entitlement switches (no PostHog, no Stripe, every team fully entitled). Also
bootstrap teams with `enterprise=true` so the teams-crate gates (join, invite
caps, seat roles) pass. FEATURES.md §0, #1–#8.

All images are pinned. Bump tags deliberately; re-validate after any bump.
