//! mux-agent: one verb per call, one JSON object (or -Text) on stdout, exit 0 ok, 1 error, 2 refused or usage.

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
compile_error!("mux-agent runs on Windows, Linux and macOS only");

pub mod agents;
pub mod board;
pub mod caller;
pub mod checks;
pub mod cli;
pub mod ctx;
pub mod error;
pub mod goals;
pub mod hc;
pub mod hold;
pub mod json;
pub mod launcher;
pub mod launcher_scope;
pub mod mux;
pub mod paint;
pub mod parse;
pub mod proc;
pub mod sandbox;
pub mod session;
pub mod sidebar;
pub mod spawn;
pub mod state;
#[cfg(test)]
pub(crate) mod testing;
pub mod util;

#[cfg(test)]
mod caller_hc_tests;
