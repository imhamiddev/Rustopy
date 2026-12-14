//! Rustopy core: the transfer engine behind the Rustopy file copier.
//!
//! The crate has no UI dependencies; the app drives it through jobs and
//! renders their snapshots.

pub mod control;
pub mod copy;
pub mod fsutil;
pub mod hash;
pub mod media;
pub mod scan;
pub mod speed;
pub mod tuning;
pub mod types;

pub use control::{Cancelled, Control};
pub use media::MediaKind;
pub use types::*;
