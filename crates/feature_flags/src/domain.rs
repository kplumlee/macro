//! Provider-neutral flag loading and immutable evaluation results.

use macro_user_id::user_id::MacroUserIdStr;
use rootcause::Report;
use std::{collections::HashMap, future::Future};

/// A successfully evaluated boolean flag or multivariate assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlagValue {
    /// Whether a boolean flag is enabled.
    Boolean(bool),
    /// The assigned variant of an enabled multivariate flag.
    Variant(String),
}

static ENABLED: FlagValue = FlagValue::Boolean(true);
static DISABLED: FlagValue = FlagValue::Boolean(false);

/// A policy consulted for keys absent from a [`FlagSnapshot`]'s evaluated set.
///
/// This is how the self-host "all features" switch turns every gated feature on
/// without enumerating the (growing) set of flag keys: an empty evaluated set
/// plus a `default: true` fallback reads as "enabled" for any `enable-*` key a
/// future upstream adds, while named `overrides` and the `disable-*` kill-switch
/// convention stay explicitly off. Upstream snapshots carry no fallback
/// ([`FlagSnapshot::new`]), so their reads are byte-identical to before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fallback {
    /// The value for a key with no evaluated entry and no override.
    default: bool,
    /// Per-key values that win over `default` (kept off while the rest are on).
    overrides: HashMap<String, FlagValue>,
}

impl Fallback {
    /// A fallback that returns `default` for unknown keys, with explicit
    /// per-key `overrides`.
    pub fn new(default: bool, overrides: impl IntoIterator<Item = (String, FlagValue)>) -> Self {
        Self {
            default,
            overrides: overrides.into_iter().collect(),
        }
    }

    /// Resolve a key against the policy. `disable-*` kill switches resolve to
    /// disabled regardless of `default`, so forcing features on never also
    /// trips a safety kill switch.
    fn resolve(&self, key: &str) -> &FlagValue {
        if let Some(value) = self.overrides.get(key) {
            return value;
        }
        if key.starts_with("disable-") {
            return &DISABLED;
        }
        if self.default { &ENABLED } else { &DISABLED }
    }
}

/// Stable results from one completed load for one authenticated user.
///
/// Reads perform no evaluation or network requests. Missing keys are distinct
/// from failed loads: only a successful load produces a snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagSnapshot {
    flags: HashMap<String, FlagValue>,
    fallback: Option<Fallback>,
}

impl FlagSnapshot {
    /// Construct a snapshot from successfully evaluated flags. Keys absent from
    /// `flags` read as missing (no fallback) — the upstream behavior.
    pub fn new(flags: impl IntoIterator<Item = (String, FlagValue)>) -> Self {
        Self {
            flags: flags.into_iter().collect(),
            fallback: None,
        }
    }

    /// Construct a snapshot whose absent keys resolve through `fallback`.
    /// Evaluated `flags` still win over the fallback.
    pub fn with_fallback(
        flags: impl IntoIterator<Item = (String, FlagValue)>,
        fallback: Fallback,
    ) -> Self {
        Self {
            flags: flags.into_iter().collect(),
            fallback: Some(fallback),
        }
    }

    /// Whether a flag is enabled, including any assigned variant.
    /// Disabled and missing keys return `false`.
    pub fn is_enabled(&self, key: &str) -> bool {
        matches!(
            self.get(key),
            Some(FlagValue::Boolean(true) | FlagValue::Variant(_))
        )
    }

    /// Read a flag, preserving the distinction between disabled and missing.
    /// A key absent from the evaluated set resolves through the fallback policy
    /// when one is set, else returns `None` (missing).
    pub fn get(&self, key: &str) -> Option<&FlagValue> {
        if let Some(value) = self.flags.get(key) {
            return Some(value);
        }
        self.fallback.as_ref().map(|fallback| fallback.resolve(key))
    }

    /// Read a variant; boolean and missing flags return `None`.
    pub fn variant(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(FlagValue::Variant(variant)) => Some(variant),
            _ => None,
        }
    }
}

/// Flag keys kept OFF under the self-host "all features" switch: genuine
/// experiments, employee-only gates, storage-migration ramps, and flags that
/// need infrastructure not present in a self-host (an egress forwarder, the
/// DSS sync socket). Everything else defaults on.
pub const SELFHOST_KEPT_OFF: &[&str] = &[
    // Employees-only composer experiment.
    "enable-composer-auto-mode",
    // Directory storage-migration ramps: on flips the data source.
    "contacts-list-reads",
    "contacts-list-writes",
    // Needs an egress forwarder host.
    "enable-code-execution-egress-proxy",
    // Frontend: needs the DSS sync socket deployed.
    "sync-via-gateway",
];

/// The snapshot returned for every user/service when the self-host switch is on:
/// `enable-*` and other positive flags enabled, `disable-*` kill switches off,
/// and [`SELFHOST_KEPT_OFF`] held off.
pub fn selfhost_snapshot() -> FlagSnapshot {
    let overrides = SELFHOST_KEPT_OFF
        .iter()
        .map(|key| ((*key).to_owned(), FlagValue::Boolean(false)));
    FlagSnapshot::with_fallback(std::iter::empty(), Fallback::new(true, overrides))
}

/// When `SELFHOST_ALL_FEATURES` is on, the snapshot every flag load should
/// return without contacting PostHog; otherwise `None` (evaluate normally).
pub fn selfhost_override() -> Option<FlagSnapshot> {
    macro_env::selfhost_all_features().then(selfhost_snapshot)
}

/// Capability for loading all flags for an authenticated Macro user.
///
/// Implementations use the exact Macro user ID as the distinct ID, without
/// deriving it from email or normalizing it. Failures, including incomplete
/// evaluations, return an error; callers own fallback policy. No reads on the
/// resulting snapshot can trigger further evaluation.
pub trait FeatureFlags: Send + Sync {
    /// Await evaluation once, then use synchronous reads on the returned snapshot.
    fn load(
        &self,
        user_id: &MacroUserIdStr<'_>,
    ) -> impl Future<Output = Result<FlagSnapshot, Report>> + Send;
}

/// Explicit service evaluation identity, independent of authenticated users.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServiceContext(&'static str);
impl ServiceContext {
    /// Select a documented, stable service distinct ID for global rollout.
    pub const fn new(distinct_id: &'static str) -> Self {
        Self(distinct_id)
    }
    /// The exact service distinct ID sent to the evaluator.
    pub const fn distinct_id(self) -> &'static str {
        self.0
    }
}

/// Load a global service decision through the same strict snapshot contract.
pub trait ServiceFeatureFlags: Send + Sync {
    /// Evaluate the explicit service context without fabricating a user identity.
    fn load_service(
        &self,
        context: ServiceContext,
    ) -> impl Future<Output = Result<FlagSnapshot, Report>> + Send;
}

#[cfg(test)]
mod selfhost_test {
    use super::*;

    #[test]
    fn selfhost_snapshot_enables_positive_flags_and_keeps_kill_switches_off() {
        let snapshot = selfhost_snapshot();
        // Positive feature flags are on, including keys added by a later upstream.
        assert!(snapshot.is_enabled("enable-crm-merge"));
        assert!(snapshot.is_enabled("enable-passwords-v1"));
        assert!(snapshot.is_enabled("some-future-enable-flag"));
        // disable-* kill switches stay off so safety behavior is preserved.
        assert!(!snapshot.is_enabled("disable-memory-refresh"));
        assert!(!snapshot.is_enabled("disable-agent-idle-release-retry"));
        // The allowlist is explicitly held off.
        for key in SELFHOST_KEPT_OFF {
            assert!(!snapshot.is_enabled(key), "{key} should be kept off");
        }
    }

    #[test]
    fn plain_snapshot_has_no_fallback() {
        // Upstream snapshots keep the missing/disabled distinction.
        let snapshot = FlagSnapshot::new([("x".to_owned(), FlagValue::Boolean(true))]);
        assert!(snapshot.is_enabled("x"));
        assert_eq!(snapshot.get("absent"), None);
    }
}
