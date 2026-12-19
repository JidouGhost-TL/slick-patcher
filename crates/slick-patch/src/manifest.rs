//! The `slick-patch-set/v1` model both generators converge on.
//!
//! One set patches named files from stated source hashes to stated target
//! hashes, in segments. The source hash is stated rather than implied, so
//! applying a patch to the wrong source is a refusal instead of silent
//! corruption. Container concerns (which ZIP member, which disc path) stay in
//! the projects; this model only names artifact-relative patch locators.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{error::at, Error, Result};

pub const SET_SCHEMA: &str = "slick-patch-set/v1";

/// The only patch format this library applies.
pub const PATCH_FORMAT: &str = "zstd-patch-from";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchSet {
    pub schema: String,
    pub format: String,
    pub files: Vec<PatchFile>,
    /// The directory this manifest was loaded from; segment locators resolve
    /// against it. Not part of the published format.
    #[serde(skip)]
    dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchFile {
    pub path: String,
    pub from_sha256: String,
    pub to_sha256: String,
    pub output_bytes: u64,
    pub peak_window_bytes: u64,
    pub segments: Vec<Segment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub out_offset: u64,
    pub out_len: u64,
    pub ref_offset: u64,
    pub ref_len: u64,
    /// Locator relative to the patch set directory; the consumer resolves it.
    pub patch: String,
    pub patch_sha256: String,
    pub patch_bytes: u64,
    /// Expected hash of the decoded output. Optional: sets that carry it get
    /// per-segment output verification; older sets verify at the file level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_sha256: Option<String>,
}

impl Segment {
    pub fn output_sha256(&self) -> Option<&str> {
        self.out_sha256.as_deref()
    }

    /// Resolve the patch locator against `dir`, refusing anything that would
    /// escape it lexically (absolute paths, `..`). Symlinks inside the
    /// directory are still followed by the OS; that is safe here because
    /// blob bytes are hash-authenticated against the manifest before use,
    /// so a link can only produce a refusal, never a wrong decode.
    pub fn resolve(&self, dir: &Path) -> Result<PathBuf> {
        let locator = Path::new(&self.patch);
        if locator.is_absolute()
            || locator.components().any(|component| {
                !matches!(
                    component,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            })
        {
            return Err(Error::Refused(format!(
                "patch locator escapes its directory: {:?}",
                self.patch
            )));
        }
        Ok(dir.join(locator))
    }
}

impl PatchSet {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read(path).map_err(|e| at(path, e))?;
        let mut set = Self::from_slice(&raw, path)?;
        set.dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(set)
    }

    /// Parse a manifest already in memory. `origin` is only for messages.
    pub fn from_slice(raw: &[u8], origin: &Path) -> Result<Self> {
        let set: PatchSet = serde_json::from_slice(raw).map_err(|e| at(origin, e))?;
        if set.schema != SET_SCHEMA {
            return Err(Error::Schema {
                path: origin.to_path_buf(),
                found: set.schema,
                expected: SET_SCHEMA.to_string(),
            });
        }
        if set.format != PATCH_FORMAT {
            return Err(Error::Refused(format!(
                "{}: patch format is {:?}, this library applies {PATCH_FORMAT:?}",
                origin.display(),
                set.format
            )));
        }
        for file in &set.files {
            file.check_segments()?;
        }
        Ok(set)
    }

    /// Where the segment artifacts live.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file(&self, path: &str) -> Option<&PatchFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// The most memory any one file in this set will ask for.
    pub fn peak_window_bytes(&self) -> u64 {
        self.files
            .iter()
            .map(|file| file.peak_window_bytes)
            .max()
            .unwrap_or(0)
    }

    pub fn output_bytes(&self) -> u64 {
        self.files.iter().map(|file| file.output_bytes).sum()
    }

    /// Every locator the set names, for prefetching or auditing.
    pub fn locators(&self) -> BTreeMap<&str, &Segment> {
        self.files
            .iter()
            .flat_map(|file| {
                file.segments
                    .iter()
                    .map(|segment| (segment.patch.as_str(), segment))
            })
            .collect()
    }
}

impl PatchFile {
    /// The same tiling check whole-set parsing runs, for entries that arrive
    /// alone (a binding argument, a single-file rebuild).
    pub fn validate(&self) -> Result<()> {
        self.check_segments()
    }

    /// Segments must tile the output exactly. A gap would be written as zeroes
    /// and would still hash-fail at the end, but it would fail after all of
    /// the work rather than before any.
    fn check_segments(&self) -> Result<()> {
        let mut at = 0u64;
        for (position, segment) in self.segments.iter().enumerate() {
            if segment.out_offset != at {
                return Err(Error::Refused(format!(
                    "{}: segment {position} starts at {} but the previous one ended at {at}",
                    self.path, segment.out_offset
                )));
            }
            at = at.checked_add(segment.out_len).ok_or_else(|| {
                Error::Refused(format!("{}: segment lengths overflow", self.path))
            })?;
        }
        if at != self.output_bytes {
            return Err(Error::Refused(format!(
                "{}: segments cover {at} bytes but the output is {} bytes",
                self.path, self.output_bytes
            )));
        }
        Ok(())
    }

    /// Peak resident bytes while applying: the reference window plus the
    /// output window built from it. Saturates: manifest lengths are
    /// untrusted input and must not wrap the accounting.
    pub fn measured_peak_bytes(&self) -> u64 {
        self.segments
            .iter()
            .map(|segment| segment.ref_len.saturating_add(segment.out_len))
            .max()
            .unwrap_or(0)
    }
}
