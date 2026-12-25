//! Friheim user-facing messages for the launcher UI (presentation layer).
//!
//! English is the source locale (decision 2026-12-25): strings added by
//! Friheim live here, so a future locale is a sibling module with the
//! same items — no call-site changes. Upstream rpatchur strings keep
//! their original English wording inline, to keep the fork diff small.

use std::fmt::Display;

pub const NO_PATCH_SERVER_YET: &str = "No Friheim patch server is published yet (local/test mode).";
pub const CLIENT_NOT_INSTALLED: &str =
    "Friheim client is not installed yet. Let the automatic update finish first.";

pub fn could_not_start_setup(error: impl Display) -> String {
    format!("Could not start Setup: {error}")
}

pub fn could_not_start_program(program: &str, error: impl Display) -> String {
    format!("could not start {program}: {error}")
}

pub fn setup_tool_exited(status: impl Display) -> String {
    format!("the setup tool exited with {status}")
}

pub fn could_not_wait_for_setup(error: impl Display) -> String {
    format!("error waiting for Setup: {error}")
}

pub fn could_not_start_client(error: impl Display) -> String {
    format!("Could not start the client: {error}")
}
