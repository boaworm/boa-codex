#![recursion_limit = "256"]

// Local patch: registers a local endpoint for the unit-test binary, which builds a `Config`
// with no provider. See `test-provider-support`.
#[cfg(test)]
use codex_test_provider_support as _;

pub mod apply_command;
mod chatgpt_client;
pub mod connectors;
pub mod get_task;
