//! Verified in-place binary edits, as data.
//!
//! Four tools across the two projects are the same machine: read a file
//! whole, verify what is there, write bounded changes, repair integrity,
//! report. Native ARM patches, IL2CPP metadata repointing, executable text,
//! and save edits differ only in how they *find* their offsets — locators
//! stay project-side — while execution, gating, and revert generation live
//! here, once.
//!
//! A script is JSON ([`Script`]); [`dry_run`] reports each op as
//! will-apply, no-op, or refused without touching anything; [`apply`]
//! refuses on the first failed gate and returns the patched bytes, a
//! report, and a revert script. Revert is per-op metadata (`Restore` vs
//! `Leave`), never an automatic inverse: some tools deliberately leave
//! dead bytes behind, and a revert that "cleaned" them would corrupt a
//! sibling patch.

pub mod exec;
pub mod script;

pub use exec::{apply, dry_run};
pub use script::{CheckAlgo, IntFmt, Op, Revert, Script, Value};
