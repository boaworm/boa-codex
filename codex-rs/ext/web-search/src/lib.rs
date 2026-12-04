// Local patch: registers a local endpoint for the unit-test binary, which builds a `Config`
// with no provider. See `test-provider-support`.
#[cfg(test)]
use codex_test_provider_support as _;

mod extension;
mod history;
mod output;
mod schema;
mod tool;

pub use extension::install;
