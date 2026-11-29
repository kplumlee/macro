# Self-host AWS layer (macro-prod)

Macro is deeply coupled to AWS primitives (S3, SQS, DynamoDB, KMS, SES) and its
dev stack fakes them with **LocalStack, which loses all data on stop**. This
directory replaces LocalStack with **durable, self-hosted equivalents** for the
production `macro-prod` instance, with no dependency on AWS or any SaaS.

## The one hard constraint

Every AWS client in Macro resolves its endpoint through a **single** env var,
`LOCAL_AWS_URL=http://localstack:4566` (see `crates/macro_aws_config`). There is
**no per-service endpoint** — S3, SQS, DynamoDB and KMS all dial the same host.
So the backends can't simply be pointed at by env; instead an **AWS gateway**
sits at that address and routes each request to the right backend.

## Components (all pinned)

| Piece | Image | Replaces | Durability |
|---|---|---|---|
| `aws-gateway` | `nginx:1.27.3-alpine` + `aws-gateway/nginx.conf` | LocalStack front door | stateless |
| `minio` | `macro-selfhost-minio:RELEASE.2025-07-23T15-54-02Z` (built from AGPL source, `minio/Dockerfile`) | S3 (8 buckets) | `selfhost_minio_data` volume, **versioning on** |
| `elasticmq` | `softwaremill/elasticmq-native:1.6.11` + `elasticmq/elasticmq.conf` | SQS (28 queues) | `selfhost_elasticmq_data` volume (queues + messages persist) |
| `dynamodb` | `amazon/dynamodb-local:2.5.2` (`-sharedDb -dbPath /data`) | DynamoDB (3 tables) | `selfhost_dynamodb_data` volume |
| `kms` | `nsmithuk/local-kms:3.11.7` | KMS (5 CMKs) | `selfhost_kms_data` volume, enforces EncryptionContext |
| `s3-sqs-bridge` | `macro-selfhost-s3-sqs-bridge:dev` (Go, `s3-sqs-bridge/`) | S3->SQS ObjectCreated events | MinIO persistent `queue_dir` |

SecretsManager is **intentionally disabled** (it is also disabled in Macro's dev
LocalStack, `SERVICES=sqs,dynamodb,s3,kms`); the gateway returns the exact
LocalStack 501 body. SES is replaced by the `ses_client` SMTP relay (separate).
SNS / Lambda / EventBridge are unused in local mode (the justfile `tick_*` loop
stands in for EventBridge; no SNS/Lambda calls on this path).

## How routing works

`aws-gateway` is **aliased `localstack`** on both Docker networks, so
`LOCAL_AWS_URL`, every catalog queue URL (`http://localstack:4566/000000000000/<q>`)
and the Caddy storage routes resolve to it with **zero env changes**. It routes
by the **SigV4 credential-scope service** in the `Authorization` header
(`.../us-east-1/<service>/aws4_request`): `s3`->MinIO, `sqs`->ElasticMQ,
`dynamodb`->dynamodb-local, `kms`->local-kms, `secretsmanager`->501. Requests
with no Authorization header (browser presigned uploads carry the scope in a
query param) **default to MinIO**.

### MinIO SigV4 (the subtle part)

Unlike LocalStack, MinIO validates SigV4. Two consequences, both handled:

1. **Credentials.** Macro's clients sign with the aws-config *test* pair
   (`ANOTREAL` / `notrealrnr...`), fixed in code by `.test_credentials()`. MinIO's
   root is set to that exact pair so signatures validate. This is **not a real
   secret** (it is the public `aws-credential-types` test value); MinIO is never
   exposed off the Docker network (reached only via the gateway and via Caddy's
   storage routes behind Cloudflare Access), so access control is Access + network
   isolation, not this key.
2. **Host.** MinIO checks the signature against the `Host` header as received.
   The gateway forwards the client's **original** Host unchanged, so in-network
   services (sign `localstack:4566`) and the host-side provisioner (signs
   `localhost:24106`) both validate. Browser presigned URLs are signed for
   `localstack:4566`, so Caddy pins `Host: localstack:4566` on the `/local-storage`
   and `/static-file` routes (`proxy.rs` selfhost static block).

## The S3->SQS event bridge

Only one S3->SQS path is wired in local mode: `doc-storage` ObjectCreated ->
`document-upload-finalizer-queue`. MinIO can't publish to an SQS ARN, so MinIO
fires a **webhook** (`MINIO_NOTIFY_WEBHOOK_*`, target `FINALIZER`) to
`s3-sqs-bridge`, which strips the `s3:` prefix MinIO adds to `eventName`, emits
`{"Records":[...]}`, and enqueues it on ElasticMQ. The bridge returns 2xx only
after the SQS send succeeds, so MinIO retries (buffered in its persistent
`queue_dir`) on failure -> **at-least-once** delivery, verified by killing the
bridge mid-upload and seeing the event delivered on return. Tests: `go test ./...`
in `s3-sqs-bridge/`.

## How it's switched on

The xtask reads `MACRO_SELFHOST_AWS` from its process env (set by `deploy.sh`).
When set:
- `gen_compose::compose_files` appends `docker-compose.selfhost.yml`;
- `gen_compose::add_localstack_service` omits LocalStack;
- `localstack::provision` runs its self-host branch: buckets get **versioning**
  (not `PutBucketCors`, which MinIO lacks — CORS is global via
  `MINIO_API_CORS_ALLOW_ORIGIN`), `static-file-storage` gets an **anonymous
  read** policy, and the finalizer wiring points at MinIO's webhook ARN. Queues
  (incl. redrive/DLQ/visibility), tables and KMS keys provision unchanged.

The resource **catalog stays single-source** in `resources.rs`; only the few
backend-incompatible calls branch.

## Ops

- **Backup:** tar each named volume (`selfhost_minio_data`, `_elasticmq_data`,
  `_dynamodb_data`, `_kms_data`) — a complete, consistent copy including MinIO
  versioning metadata. No `mc` needed.
- **Memory:** `docker-compose.selfhost.yml` caps the heavy services
  (OpenSearch/Kafka heaps + mem_limits) so one runaway can't OOM the host.
- **Rebuild MinIO:** `docker build infra/selfhost/minio` (AGPL source, pinned
  tag) — never depends on MinIO's now-gated registry.

---

# Feature-replacement compose snippets (selfhost/features)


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
