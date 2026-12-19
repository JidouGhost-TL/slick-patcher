//! Shared binary-patch foundation for streaming and in-place patchers.
//!
//! Seven pieces, each usable alone:
//!
//! * `hdiff` — in-process HDiff generation and bounded apply (native only).
//! * [`codec`] — zstd `--patch-from` deltas with two safety guards:
//!   silent raw-store detection and dictionary-magic refusal.
//! * [`plan`] — measured segmentation: which cut of a file deltas smallest
//!   within a memory budget.
//! * [`manifest`] — the `slick-patch-set/v1` model for segmented routes.
//!
//! Plus the supporting pieces:
//!
//! * [`apply`] — streaming rebuild engine (native only).
//! * [`hash`] — SHA-256 helpers.
//! * [`error`] — the shared error type.

#[cfg(feature = "native")]
pub mod apply;
pub mod codec;
pub mod error;
pub mod hash;
pub mod manifest;
pub mod plan;

pub use error::{Error, Result};

#[cfg(feature = "native")]
pub mod hdiff;
