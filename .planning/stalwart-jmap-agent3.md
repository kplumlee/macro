# Stalwart JMAP — agent 3 execution plan

## Decision log
- Secret store: OpenBao via existing `openbao_client`, STATIC service token (matches
  coordinator "a token for email_service"). Generated client hardcodes the KV mount name
  `passwords`, so email-link secrets live in a dedicated NAMESPACE `email-links` whose KV
  mount is (re)named `passwords` — the existing read/write/destroy generated methods then
  address it with `X-Vault-Namespace: email-links`. Value = encoded `jmap1:` string, path =
  link_id. Added `Session::from_static_token` (additive, passwords untouched).
  PROD RECONCILIATION: prod agent provisions namespace `email-links` + KV mount `passwords`
  (cas_required) + policy + token; email_service env `OPENBAO_ADDRESS` + `EMAIL_LINKS_OPENBAO_TOKEN`.
- JmapApi = EmailApiClientServiceImpl<JmapApiClientRepository, JmapTokenSource, AlwaysAllowRateLimiter>.
- Token source reads the stored jmap1: string from OpenBao by link_id; link API encodes
  JmapConnection and writes it.

## Steps / commits
- A (step1): openbao_client from_static_token; email_link_secrets store (trait+OpenBao+Unavailable+InMemory);
  jmap_token_source; JmapApi alias+ctor; config (address+token); 9 arms + jmap field on 5 dispatch structs;
  wire api.rs/composition.rs/pubsub_workers.rs; unit-test token source.
- B (step2): credential link route + unlink + reauth (OpenBao write/delete), trigger sync.
- C (step3): sync worker wiring + EventSource push listener + poll fallback.
- 5: e2e on stal instance. 4: UI.
