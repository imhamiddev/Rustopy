//! Rustopy core: the transfer engine behind the Rustopy file copier.
//!
//! The crate has no UI dependencies; the app drives it through [`Job`]
//! (added in later modules) and renders its [`Snapshot`]s.

pub mod media;
pub mod types;

pub use media::MediaKind;
pub use types::*;
