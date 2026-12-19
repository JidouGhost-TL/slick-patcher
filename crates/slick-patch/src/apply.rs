//! Streaming file rebuild: chunked apply pathways in native Rust.
//!
//! The engine holds one invariant the browser patcher measured its way to:
//! intermediate hashing is optional, but the final target hash is
//! mandatory. Everything else here serves that shape:
//!
//! * patch bytes are authenticated before decode, always;
//! * per-segment output hashes are manifest-driven (present or not);
//! * decoded bytes stream to the writer and the single-pass hasher —
//!   no full-output buffer, no second read to prove it;
//! * copies move in chunks with an optional hash;
//! * the writer is buffered behind a bounded buffer.
//!
//! Defaults come from mobile Blob I/O benchmarks (`16 MiB`
//! copy chunks, `1 MiB` writer buffer); retune per platform rather than
//! assuming they transfer. Deliberately not ported: pipelined reads, which
//! hide browser slicing latency — OS readahead covers sequential native
//! reads.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::error::at;
use crate::manifest::{PatchFile, Segment};
use crate::{hash, Error, Result};

/// Chunk size for copy operations. Measured default for streaming I/O.
pub const DEFAULT_COPY_CHUNK_BYTES: usize = 16 << 20;
/// Coalesces small writes. Measured default for buffered writers.
pub const DEFAULT_WRITER_BUFFER_BYTES: usize = 1 << 20;
/// Largest chunk or writer buffer the engine will allocate, however the
/// options are set. An allocation size is a caller parameter, but a
/// caller parameter that aborts is a footgun.
pub const MAX_BUFFER_BYTES: usize = 256 << 20;
/// Segments decoded per parallel batch. Bounds resident decoded bytes while
/// keeping typical sets to a single batch.
const DECODE_BATCH: usize = 4;

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Streaming chunk for copies and decoded output. Clamped to
    /// [`MAX_BUFFER_BYTES`].
    pub copy_chunk_bytes: usize,
    /// Buffer behind the output writer. Clamped to [`MAX_BUFFER_BYTES`].
    pub writer_buffer_bytes: usize,
    /// Refuse any segment whose output exceeds this. `None` (the default)
    /// trusts the manifest, which whole-file plans require; sets facing
    /// untrusted manifests should set both caps, since a hostile length
    /// otherwise sizes an allocation.
    pub max_segment_bytes: Option<u64>,
    /// Refuse any reference window exceeding this. See `max_segment_bytes`.
    pub max_window_bytes: Option<u64>,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        ApplyOptions {
            copy_chunk_bytes: DEFAULT_COPY_CHUNK_BYTES,
            writer_buffer_bytes: DEFAULT_WRITER_BUFFER_BYTES,
            max_segment_bytes: None,
            max_window_bytes: None,
        }
    }
}

impl ApplyOptions {
    fn chunk(&self) -> usize {
        self.copy_chunk_bytes.clamp(1, MAX_BUFFER_BYTES)
    }

    fn writer_buffer(&self) -> usize {
        self.writer_buffer_bytes.clamp(1, MAX_BUFFER_BYTES)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub bytes: u64,
    pub sha256: String,
}

/// Rebuild `file` from `reference` plus one patch blob per segment, writing
/// `out` and proving the result.
///
/// `reference_sha256` is the hash the caller already computed while
/// surveying. Checking it here rather than re-hashing is not a shortcut:
/// it is the one gate that stops a delta being applied to the wrong source.
/// `patches[i]` belongs to `file.segments[i]`; each is authenticated
/// against the manifest before it is decoded.
///
/// Output is staged: bytes land in `out` with a `.partial` suffix and are
/// renamed over `out` only after the final hash proves them. A failure —
/// including a failed rename — removes the staging file, so `out` never
/// holds a half-written rebuild.
///
/// The reference is hashed for the source gate up front; decode tasks then
/// reopen it to read their windows in parallel. A source swapped mid-run
/// still cannot slip through: the final target hash proves the staged bytes.
pub fn apply_segments(
    reference: &Path,
    reference_sha256: &str,
    file: &PatchFile,
    patches: &[&[u8]],
    out: &Path,
    options: &ApplyOptions,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Report> {
    if patches.len() != file.segments.len() {
        return Err(Error::Refused(format!(
            "{}: {} patch blobs for {} segments",
            file.path,
            patches.len(),
            file.segments.len()
        )));
    }
    let mut source = std::fs::File::open(reference).map_err(|e| at(reference, e))?;
    let found = hash::of_reader(&mut source).map_err(|e| at(reference, e))?;
    if found != reference_sha256 {
        return Err(Error::Hash {
            what: format!("{reference:?} as patch source"),
            expected: reference_sha256.to_string(),
            found,
        });
    }
    drop(source);
    let staged = staged_path(out);
    let result = stream_segments(reference, file, patches, &staged, options, progress);
    match result {
        Ok(report) => {
            if let Err(error) = std::fs::rename(&staged, out).map_err(|e| at(out, e)) {
                let _ = std::fs::remove_file(&staged);
                return Err(error);
            }
            Ok(report)
        }
        Err(error) => {
            let _ = std::fs::remove_file(&staged);
            Err(error)
        }
    }
}

fn staged_path(out: &Path) -> std::path::PathBuf {
    let mut name = out.as_os_str().to_owned();
    name.push(".partial");
    out.with_file_name(name)
}

fn stream_segments(
    reference: &Path,
    file: &PatchFile,
    patches: &[&[u8]],
    staged: &Path,
    options: &ApplyOptions,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Report> {
    let handle = std::fs::File::create(staged).map_err(|e| at(staged, e))?;
    let mut writer = std::io::BufWriter::with_capacity(options.writer_buffer(), handle);
    // Authenticate every blob before any decode, in manifest order: cheap,
    // and the first corrupt blob in index order is still the error reported.
    for (segment, patch) in file.segments.iter().zip(patches.iter()) {
        check_patch(segment, patch, &file.path)?;
    }
    // Decode in parallel, in bounded batches; each task reads its window
    // through its own handle. Batching bounds resident memory to a few
    // segments instead of the whole set, while batches run sequentially and
    // each collect preserves segment order — so the first error in index
    // order still wins, exactly as in the sequential loop.
    let mut target_hash = Sha256::new();
    let mut written = 0u64;
    // Segment and patch slices align: their lengths were checked equal above.
    for (seg_batch, patch_batch) in file
        .segments
        .chunks(DECODE_BATCH)
        .zip(patches.chunks(DECODE_BATCH))
    {
        let decoded: Vec<Result<Vec<u8>>> = seg_batch
            .par_iter()
            .zip(patch_batch.par_iter())
            .map(|(segment, patch)| decode_segment(reference, &file.path, segment, patch, options))
            .collect();
        for bytes in decoded {
            for chunk in bytes?.chunks(options.chunk()) {
                target_hash.update(chunk);
                writer.write_all(chunk).map_err(|e| at(staged, e))?;
                written += chunk.len() as u64;
                progress(written, file.output_bytes);
            }
        }
    }
    writer.flush().map_err(|e| at(staged, e))?;
    drop(writer);
    if written != file.output_bytes {
        return Err(Error::Refused(format!(
            "{}: wrote {written} bytes, the manifest says {}",
            file.path, file.output_bytes
        )));
    }
    // The mandatory gate, from the single pass: the digest covers exactly the
    // bytes written, so no second read is needed to prove them.
    let found = format!("{:x}", target_hash.finalize());
    if found != file.to_sha256 {
        return Err(Error::Hash {
            what: format!("the rebuilt {}", file.path),
            expected: file.to_sha256.clone(),
            found,
        });
    }
    Ok(Report {
        bytes: written,
        sha256: file.to_sha256.clone(),
    })
}

/// Decode one segment: cap checks, window read, decode, output hash. Runs on
/// rayon tasks; the per-segment check order matches the old sequential loop.
fn decode_segment(
    reference: &Path,
    file_path: &str,
    segment: &Segment,
    patch: &[u8],
    options: &ApplyOptions,
) -> Result<Vec<u8>> {
    if let Some(cap) = options.max_segment_bytes {
        if segment.out_len > cap {
            return Err(Error::Refused(format!(
                "{}: segment output {} exceeds the {cap}-byte cap",
                segment.patch, segment.out_len
            )));
        }
    }
    let mut source = std::fs::File::open(reference).map_err(|e| at(reference, e))?;
    let window = read_window(&mut source, reference, segment, options)?;
    let expected = usize::try_from(segment.out_len)
        .map_err(|_| Error::Refused(format!("{file_path}: a segment larger than memory")))?;
    let decoded = crate::codec::apply(&window, patch, expected)?;
    if let Some(expected) = segment.output_sha256() {
        let found = hash::of_bytes(&decoded);
        if found != expected {
            return Err(Error::Hash {
                what: format!("segment {} of {file_path}", segment.patch),
                expected: expected.to_string(),
                found,
            });
        }
    }
    Ok(decoded)
}

/// Check one segment's patch blob against the manifest before decoding it.
fn check_patch(segment: &Segment, patch: &[u8], what: &str) -> Result<()> {
    if patch.len() as u64 != segment.patch_bytes {
        return Err(Error::Refused(format!(
            "{what}: {} is {} bytes, the manifest says {}",
            segment.patch,
            patch.len(),
            segment.patch_bytes
        )));
    }
    let found = hash::of_bytes(patch);
    if found != segment.patch_sha256 {
        return Err(Error::Hash {
            what: format!("patch segment {} of {what}", segment.patch),
            expected: segment.patch_sha256.clone(),
            found,
        });
    }
    Ok(())
}

fn read_window(
    source: &mut std::fs::File,
    reference: &Path,
    segment: &Segment,
    options: &ApplyOptions,
) -> Result<Vec<u8>> {
    if segment.ref_len == 0 {
        return Ok(Vec::new());
    }
    if let Some(cap) = options.max_window_bytes {
        if segment.ref_len > cap {
            return Err(Error::Refused(format!(
                "{}: reference window {} exceeds the {cap}-byte cap",
                segment.patch, segment.ref_len
            )));
        }
    }
    let len = usize::try_from(segment.ref_len)
        .map_err(|_| Error::Refused("a reference window larger than memory".to_string()))?;
    let mut window = vec![0u8; len];
    source
        .seek(SeekFrom::Start(segment.ref_offset))
        .map_err(|e| at(reference, e))?;
    source
        .read_exact(&mut window)
        .map_err(|e| at(reference, e))?;
    Ok(window)
}

/// Copy one verified range: the copy-op fast path.
///
/// The range moves in chunks; `job.hash` decides whether a running digest is
/// fed as it moves. Callers that pass no hasher must verify the assembled
/// output afterwards — see [`apply_segments`] for the enforced shape.
/// One copy operation: a range plus whether to feed a running digest.
pub struct CopyJob<'a> {
    pub offset: u64,
    pub length: u64,
    pub hash: Option<&'a mut Sha256>,
}

pub fn copy_range(
    source: &mut std::fs::File,
    reference: &Path,
    out: &mut dyn Write,
    out_name: &Path,
    mut job: CopyJob<'_>,
    options: &ApplyOptions,
) -> Result<u64> {
    source
        .seek(SeekFrom::Start(job.offset))
        .map_err(|e| at(reference, e))?;
    let mut remaining = job.length;
    let mut chunk = vec![0u8; options.chunk()];
    let mut moved = 0u64;
    while remaining > 0 {
        let want = (remaining as usize).min(chunk.len());
        source
            .read_exact(&mut chunk[..want])
            .map_err(|e| at(reference, e))?;
        if let Some(hasher) = job.hash.as_deref_mut() {
            hasher.update(&chunk[..want]);
        }
        out.write_all(&chunk[..want]).map_err(|e| at(out_name, e))?;
        remaining -= want as u64;
        moved += want as u64;
    }
    Ok(moved)
}
