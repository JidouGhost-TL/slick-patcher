//! Apply-engine parity: streaming rebuild, the mandatory final gate, and the
//! copy fast path with skippable per-op hashing.

use sha2::{Digest, Sha256};
use slick_patch::apply::{self, ApplyOptions, CopyJob};
use slick_patch::manifest::{PatchFile, Segment};
use std::path::{Path, PathBuf};

fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.max(1);
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u8
        })
        .collect()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("slick-apply-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A two-segment file over a 2 MiB fixture, patches emitted at level 1.
fn fixture() -> (Vec<u8>, Vec<u8>, PatchFile, Vec<Vec<u8>>) {
    let reference = bytes(31, 2 << 20);
    let mut target = reference.clone();
    target[100..200].copy_from_slice(&bytes(32, 100));
    target[(2 << 20) - 200..].copy_from_slice(&bytes(33, 200));
    let mut segments = Vec::new();
    let mut patches = Vec::new();
    for (index, offset) in [0u64, 1 << 20].iter().enumerate() {
        let window = &reference[*offset as usize..*offset as usize + (1 << 20)];
        let want = &target[*offset as usize..*offset as usize + (1 << 20)];
        let patch = slick_patch::codec::make(window, want, 1).unwrap();
        segments.push(Segment {
            out_offset: *offset,
            out_len: 1 << 20,
            ref_offset: *offset,
            ref_len: 1 << 20,
            patch: format!("patches/seg.{index:04}.zst"),
            patch_sha256: hex(&Sha256::digest(&patch)),
            patch_bytes: patch.len() as u64,
            out_sha256: Some(hex(&Sha256::digest(want))),
        });
        patches.push(patch);
    }
    let file = PatchFile {
        path: "data/pack/a000.dat".to_string(),
        from_sha256: hex(&Sha256::digest(&reference)),
        to_sha256: hex(&Sha256::digest(&target)),
        output_bytes: target.len() as u64,
        peak_window_bytes: 2 << 20,
        segments,
    };
    (reference, target, file, patches)
}

#[test]
fn streaming_rebuild_is_byte_exact() {
    let (reference, target, file, patches) = fixture();
    let ref_path = scratch("ref.bin");
    let out_path = scratch("out.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let mut calls = 0u32;
    let report = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| calls += 1,
    )
    .unwrap();
    assert_eq!(report.bytes, target.len() as u64);
    assert_eq!(report.sha256, file.to_sha256);
    assert_eq!(std::fs::read(&out_path).unwrap(), target);
    assert!(calls > 0, "progress must be reported");
}

#[test]
fn many_small_segments_rebuild_byte_exact() {
    // Twelve 64 KiB segments: exercises the parallel decode fan-out while
    // staying small enough to run anywhere.
    const SEGMENTS: usize = 12;
    const SEGMENT: usize = 64 << 10;
    let reference = bytes(101, SEGMENTS * SEGMENT);
    let mut target = reference.clone();
    for i in 0..SEGMENTS {
        let at = i * SEGMENT + 100;
        target[at..at + 64].copy_from_slice(&bytes(200 + i as u64, 64));
    }
    let mut segments = Vec::new();
    let mut patches = Vec::new();
    for (index, want) in target.chunks(SEGMENT).enumerate() {
        let offset = (index * SEGMENT) as u64;
        let window = &reference[offset as usize..offset as usize + want.len()];
        let patch = slick_patch::codec::make(window, want, 1).unwrap();
        segments.push(Segment {
            out_offset: offset,
            out_len: want.len() as u64,
            ref_offset: offset,
            ref_len: want.len() as u64,
            patch: format!("patches/many.{index:04}.zst"),
            patch_sha256: hex(&Sha256::digest(&patch)),
            patch_bytes: patch.len() as u64,
            out_sha256: Some(hex(&Sha256::digest(want))),
        });
        patches.push(patch);
    }
    let file = PatchFile {
        path: "data/pack/many.dat".to_string(),
        from_sha256: hex(&Sha256::digest(&reference)),
        to_sha256: hex(&Sha256::digest(&target)),
        output_bytes: target.len() as u64,
        peak_window_bytes: SEGMENT as u64,
        segments,
    };
    let ref_path = scratch("ref-many.bin");
    let out_path = scratch("out-many.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let mut calls = 0u32;
    let mut last = 0u64;
    let report = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |done, _| {
            calls += 1;
            assert!(done >= last, "progress must be reported in order");
            last = done;
        },
    )
    .unwrap();
    assert_eq!(report.bytes, target.len() as u64);
    assert_eq!(report.sha256, file.to_sha256);
    assert_eq!(std::fs::read(&out_path).unwrap(), target);
    assert!(calls > 0, "progress must be reported");
}

#[test]
fn wrong_reference_is_refused_before_any_work() {
    let (reference, _, file, patches) = fixture();
    let ref_path = scratch("ref-wrong.bin");
    let out_path = scratch("out-wrong.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let error = apply::apply_segments(
        &ref_path,
        &"0".repeat(64),
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("patch source"), "{error}");
    assert!(!out_path.exists(), "no output on refusal");
}

#[test]
fn corrupt_patch_is_refused_before_decode() {
    // A content bitflip fails at authentication, naming the blob — before
    // any byte is decoded, and with no output left behind.
    let (reference, _, file, mut patches) = fixture();
    patches[1][100] ^= 0xff;
    let ref_path = scratch("ref-corrupt.bin");
    let out_path = scratch("out-corrupt.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let error = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("seg.0001"), "{error}");
    assert!(!out_path.exists(), "no output on detection");
}

#[test]
fn short_patch_is_refused_by_length_before_decode() {
    // Truncation, the common corruption, fails fast by length, before the
    // (also failing) hash even runs.
    let (reference, _, file, mut patches) = fixture();
    let short = patches[1].len() - 1;
    patches[1].truncate(short);
    let ref_path = scratch("ref-short.bin");
    let out_path = scratch("out-short.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let error = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("seg.0001"), "{error}");
    assert!(error.to_string().contains("bytes"), "{error}");
}

#[test]
fn failure_leaves_neither_output_nor_staging_file() {
    let (reference, _, mut file, patches) = fixture();
    // Break the target hash so streaming succeeds and only the final gate
    // fires — the worst case for leftover bytes.
    file.to_sha256 = "f".repeat(64);
    let ref_path = scratch("ref-leftover.bin");
    let out_path = scratch("out-leftover.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    assert!(apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| {},
    )
    .is_err());
    assert!(!out_path.exists());
    assert!(!out_path.with_file_name("out-leftover.bin.partial").exists());
}

#[test]
fn zero_sized_buffers_do_not_panic() {
    let (reference, target, file, patches) = fixture();
    let ref_path = scratch("ref-zero.bin");
    let out_path = scratch("out-zero.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let options = ApplyOptions {
        copy_chunk_bytes: 0,
        writer_buffer_bytes: 0,
        ..ApplyOptions::default()
    };
    let report = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &options,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(report.bytes, target.len() as u64);
    assert_eq!(std::fs::read(&out_path).unwrap(), target);
}

#[test]
fn caps_refuse_hostile_lengths_before_allocating() {
    let (reference, _, file, patches) = fixture();
    let ref_path = scratch("ref-cap.bin");
    let out_path = scratch("out-cap.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    // 1 MiB segments and windows against 1 KiB caps.
    let options = ApplyOptions {
        max_segment_bytes: Some(1024),
        max_window_bytes: Some(1024),
        ..ApplyOptions::default()
    };
    let error = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &options,
        &mut |_, _| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("cap"), "{error}");
    assert!(!out_path.exists());
}

#[test]
fn failed_rename_cleans_up_staging() {
    let (reference, _, file, patches) = fixture();
    let dir = std::env::temp_dir().join(format!("slick-apply-mv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ref_path = dir.join("ref.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    // Renaming a file over a directory fails after the whole stream
    // succeeded — the worst case for leftover staging bytes.
    let out_path = dir.join("out.bin");
    std::fs::create_dir(&out_path).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let result = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &ApplyOptions::default(),
        &mut |_, _| {},
    );
    assert!(result.is_err());
    assert!(!out_path.with_file_name("out.bin.partial").exists());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn absurd_chunk_sizes_are_clamped_not_fatal() {
    let (reference, target, file, patches) = fixture();
    let ref_path = scratch("ref-clamp.bin");
    let out_path = scratch("out-clamp.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    let patch_refs: Vec<&[u8]> = patches.iter().map(Vec::as_slice).collect();
    let options = ApplyOptions {
        copy_chunk_bytes: usize::MAX,
        writer_buffer_bytes: usize::MAX,
        ..ApplyOptions::default()
    };
    let report = apply::apply_segments(
        &ref_path,
        &file.from_sha256,
        &file,
        &patch_refs,
        &out_path,
        &options,
        &mut |_, _| {},
    )
    .unwrap();
    assert_eq!(report.bytes, target.len() as u64);
    assert_eq!(std::fs::read(&out_path).unwrap(), target);
}

#[test]
fn copy_fast_path_streams_with_optional_hash() {
    let data = bytes(41, 5 << 20);
    let src_path = scratch("copy-src.bin");
    std::fs::write(&src_path, &data).unwrap();
    let options = ApplyOptions {
        copy_chunk_bytes: 1 << 20,
        ..ApplyOptions::default()
    };

    // With hashing: digest matches.
    let mut source = std::fs::File::open(&src_path).unwrap();
    let mut hashed = Sha256::new();
    let mut plain_out = Vec::new();
    let moved = apply::copy_range(
        &mut source,
        &src_path,
        &mut plain_out,
        Path::new("out"),
        CopyJob {
            offset: 0,
            length: data.len() as u64,
            hash: Some(&mut hashed),
        },
        &options,
    )
    .unwrap();
    assert_eq!(moved, data.len() as u64);
    assert_eq!(plain_out, data);
    assert_eq!(hex(&hashed.finalize()), hex(&Sha256::digest(&data)));

    // Without: bytes still move; the caller owns verification afterwards.
    let mut source = std::fs::File::open(&src_path).unwrap();
    let mut skipped_out = Vec::new();
    let moved = apply::copy_range(
        &mut source,
        &src_path,
        &mut skipped_out,
        Path::new("out"),
        CopyJob {
            offset: 0,
            length: data.len() as u64,
            hash: None,
        },
        &options,
    )
    .unwrap();
    assert_eq!(moved, data.len() as u64);
    assert_eq!(skipped_out, data);
}
