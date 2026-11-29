//! `mux-agent board`: a read-only, live list of the default core's agents (Herdr order).

pub mod feed;
pub mod hcenv;
pub mod model;
pub mod run;
pub mod ui;

pub use run::{board, guard_main, take_main};
