//! Stalwart JMAP outbound adapter.
//!
//! This module provides the pure provider-neutral mapping layer ([`convert`])
//! between the `jmap_client` wire types and Macro's provider-neutral email
//! models. The capability-port trait implementations that drive it (the
//! `JmapApiClientRepository`) are described in
//! `docs/architecture/email-jmap-provider.md`.

/// Pure JMAP <-> Macro model mappings.
pub mod convert;
