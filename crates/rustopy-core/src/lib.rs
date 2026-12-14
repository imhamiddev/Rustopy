//! Rustopy core: the transfer engine behind the Rustopy file copier.
//!
//! The crate has no UI dependencies; the app drives it through jobs and
//! renders their snapshots.

pub mod types;

pub use types::*;
