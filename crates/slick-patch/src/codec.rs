//! The delta primitive both patchers share: zstd `--patch-from`.
//!
//! Two hazards live here, both measured rather than theorised, and both
//! checked in code:
//!
//! * **zstd stores the input raw at certain reference sizes.** 100% ratio, no
//!   warning, exit zero, and it round-trips perfectly — only the size gives it
//!   away. [`make`] refuses to hand back a patch that did not compress.
//! * **Applying a delta does not verify its source.** A single flipped byte in
//!   a large reference yields a wrong output, success, and exit zero. Callers
//!   must hash the reference first; nothing here can detect it.

use crate::{Error, Result};

/// zstd's largest window on a 64-bit build. Covers a whole-file reference.
pub const MAX_WINDOW_LOG: u32 = 31;

/// A patch this close to its input means zstd matched nothing and stored it.
pub const STORED_RATIO: f64 = 0.9;

/// The first four bytes of a formatted zstd dictionary, little-endian.
const DICTIONARY_MAGIC: [u8; 4] = 0xEC30_A437u32.to_le_bytes();

/// Reconstruct `expected_len` bytes from `reference` and `patch`.
///
/// The caller is responsible for having proved `reference` is the right bytes.
pub fn apply(reference: &[u8], patch: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    // `--patch-from` references are raw content, but the decoder decides
    // between raw and formatted dictionaries by these four bytes and offers no
    // way to insist. A window that happens to begin with them would be misread;
    // refuse it by name rather than fail as a mysterious hash mismatch later.
    //
    // The 8-byte floor mirrors both decoders: C zstd (`dictSize < 8` takes
    // the raw path unconditionally, zstd_decompress.c) and the pure-Rust
    // decoder (`src.len() < 8 || magic mismatch` takes raw, dictionary.rs).
    // A shorter window cannot be misread, so there is nothing to refuse.
    if reference.len() >= 8 && reference[..4] == DICTIONARY_MAGIC {
        return Err(Error::Refused(
            "a reference window begins with the zstd dictionary magic and cannot be \
             read as raw content; this patch set needs re-segmenting"
                .to_string(),
        ));
    }
    let options = zstandard::DecoderOptions {
        max_window_size: Some(1u64 << MAX_WINDOW_LOG),
        max_output_size: Some(expected_len),
        ..zstandard::DecoderOptions::default()
    };
    let out = if reference.is_empty() {
        zstandard::decode_all_with_options(patch, options)
    } else {
        zstandard::decode_all_with_dict_and_options(patch, reference, options)
    }
    .map_err(|error| Error::Zstd(error.to_string()))?;
    if out.len() != expected_len {
        return Err(Error::Refused(format!(
            "patch produced {} bytes, the manifest says {expected_len}",
            out.len()
        )));
    }
    Ok(out)
}

/// Decode into a caller-owned buffer. Returns the byte count written.
pub fn apply_into(reference: &[u8], patch: &[u8], out: &mut [u8]) -> Result<usize> {
    let decoded = apply(reference, patch, out.len())?;
    out[..decoded.len()].copy_from_slice(&decoded);
    Ok(decoded.len())
}

#[cfg(feature = "native")]
/// Build a delta that turns `reference` into `target`, refusing the silent
/// store: a patch near the size of its input matched nothing.
pub fn make(reference: &[u8], target: &[u8], level: i32) -> Result<Vec<u8>> {
    let out = make_raw(reference, target, level)?;
    if out.len() as f64 >= target.len() as f64 * STORED_RATIO {
        return Err(Error::Refused(format!(
            "delta is {} bytes against a {}-byte target: zstd found no matches and \
             stored the input raw",
            out.len(),
            target.len()
        )));
    }
    Ok(out)
}

#[cfg(feature = "native")]
/// Build a delta without the stored-input check, for callers that apply their
/// own per-candidate policy (see [`crate::plan`]).
pub fn make_raw(reference: &[u8], target: &[u8], level: i32) -> Result<Vec<u8>> {
    if !(1..=22).contains(&level) {
        return Err(Error::Refused(format!(
            "zstd level is {level}, want 1..=22"
        )));
    }
    let window_log = window_log_for(reference.len().max(target.len()));
    let mut cctx = zstd_safe::CCtx::create();
    cctx.set_parameter(zstd_safe::CParameter::CompressionLevel(level))
        .map_err(zstd_error)?;
    cctx.set_parameter(zstd_safe::CParameter::EnableLongDistanceMatching(true))
        .map_err(zstd_error)?;
    cctx.set_parameter(zstd_safe::CParameter::WindowLog(window_log))
        .map_err(zstd_error)?;
    cctx.ref_prefix(reference).map_err(zstd_error)?;
    let mut out = Vec::with_capacity(zstd_safe::compress_bound(target.len()));
    cctx.compress2(&mut out, target).map_err(zstd_error)?;
    Ok(out)
}

#[cfg(feature = "native")]
/// Compress without a reference, for the one case where a delta is not
/// available. Plain compression storing incompressible input is expected and
/// harmless, unlike a *delta* that silently does the same thing.
pub fn make_standalone(target: &[u8], level: i32) -> Result<Vec<u8>> {
    if !(1..=22).contains(&level) {
        return Err(Error::Refused(format!(
            "zstd level is {level}, want 1..=22"
        )));
    }
    let mut out = Vec::with_capacity(zstd_safe::compress_bound(target.len()));
    zstd_safe::compress(&mut out, target, level).map_err(zstd_error)?;
    Ok(out)
}

#[cfg(feature = "native")]
fn window_log_for(bytes: usize) -> u32 {
    let mut log = 10u32;
    while (1usize << log) < bytes && log < MAX_WINDOW_LOG {
        log += 1;
    }
    log
}

#[cfg(feature = "native")]
fn zstd_error(code: usize) -> Error {
    Error::Zstd(zstd_safe::get_error_name(code).to_string())
}
