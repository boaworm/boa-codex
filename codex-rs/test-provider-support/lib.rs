//! Local patch: give every test binary a `boa-config.json` endpoint to fall back to.
//!
//! `M1.10 (6)` removed the built-in `"openai"` provider and its provider-id fallback, so a
//! `Config` built without `model_provider` now resolves the first endpoint in
//! `$CODEX_HOME/boa-config.json` and errors when there is none. Test binaries do not write
//! that file, so they register a synthetic local endpoint instead via
//! [`codex_model_provider_info::set_test_local_endpoints`].
//!
//! `core_test_support` registers it from a `#[ctor]` in its own `lib.rs`. Crates whose tests
//! build a `Config` but do not link `core_test_support` add this crate as a dev-dependency
//! and link it for the side effect:
//!
//! ```ignore
//! #[cfg(test)]
//! use codex_test_provider_support as _;
//! ```
use ctor::ctor;

/// Register the synthetic endpoint. Idempotent; the first registration in a process wins.
pub fn ensure_test_local_endpoints() {
    codex_model_provider_info::set_test_local_endpoints();
}

#[ctor]
fn register_ambient_local_endpoint_for_tests() {
    ensure_test_local_endpoints();
}
