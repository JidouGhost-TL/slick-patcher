//! Codec parity: round-trips, both documented hazards, and interop with the
//! reference `zstd` CLI in both directions.

use slick_patch::codec;
use std::process::Command;

/// Deterministic filler, no extra dependencies.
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

#[test]
fn delta_round_trip() {
    let reference = bytes(1, 200_000);
    let mut target = reference.clone();
    target[50_000..60_000].copy_from_slice(&bytes(2, 10_000));
    let patch = codec::make(&reference, &target, 3).unwrap();
    assert!(patch.len() < target.len() / 2, "a 5% change should delta small");
    let rebuilt = codec::apply(&reference, &patch, target.len()).unwrap();
    assert_eq!(rebuilt, target);
}

#[test]
fn silent_store_is_refused() {
    // Random bytes share nothing with the reference: zstd stores them raw.
    let reference = bytes(1, 100_000);
    let target = bytes(2, 100_000);
    let error = codec::make(&reference, &target, 3).unwrap_err();
    assert!(error.to_string().contains("stored the input raw"), "{error}");
    // The standalone path may store; that is expected and harmless there.
    let frame = codec::make_standalone(&target, 3).unwrap();
    assert_eq!(codec::apply(&[], &frame, target.len()).unwrap(), target);
}

#[test]
fn dictionary_magic_reference_is_refused_by_name() {
    let mut reference = bytes(1, 100_000);
    reference[..4].copy_from_slice(&0xEC30_A437u32.to_le_bytes());
    let target = bytes(1, 100_000);
    let patch = codec::make_raw(&reference, &target, 1).unwrap();
    let error = codec::apply(&reference, &patch, target.len()).unwrap_err();
    assert!(error.to_string().contains("dictionary magic"), "{error}");
}

#[test]
fn wrong_length_is_refused() {
    let reference = bytes(1, 50_000);
    let target = bytes(1, 50_000);
    let patch = codec::make(&reference, &target, 1).unwrap();
    assert!(codec::apply(&reference, &patch, target.len() + 1).is_err());
    assert!(codec::apply(&reference, &patch, target.len().saturating_sub(1)).is_err());
}

fn zstd_available() -> bool {
    Command::new("zstd").arg("--version").output().is_ok_and(|out| out.status.success())
}

fn cli_decode(reference: &[u8], patch: &[u8]) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("slick-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ref_path = dir.join("ref");
    let patch_path = dir.join("patch.zst");
    std::fs::write(&ref_path, reference).unwrap();
    std::fs::write(&patch_path, patch).unwrap();
    let out = Command::new("zstd")
        .args(["-d", "--long=31"])
        .arg(format!("--patch-from={}", ref_path.display()))
        .arg(&patch_path)
        .arg("-c")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(out.status.success(), "zstd CLI decode failed");
    out.stdout
}

fn cli_encode(reference: &[u8], target: &[u8]) -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("slick-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ref_path = dir.join("ref");
    let new_path = dir.join("new");
    std::fs::write(&ref_path, reference).unwrap();
    std::fs::write(&new_path, target).unwrap();
    let out = Command::new("zstd")
        .args(["-3", "--long=27"])
        .arg(format!("--patch-from={}", ref_path.display()))
        .arg(&new_path)
        .arg("-c")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(out.status.success(), "zstd CLI encode failed");
    out.stdout
}

#[test]
fn interop_with_reference_cli_both_directions() {
    if !zstd_available() {
        eprintln!("zstd CLI not on PATH; skipping interop test");
        return;
    }
    let reference = bytes(7, 300_000);
    let mut target = reference.clone();
    target[100_000..150_000].copy_from_slice(&bytes(8, 50_000));

    // Our encoder, their decoder.
    let patch = codec::make_raw(&reference, &target, 3).unwrap();
    assert_eq!(cli_decode(&reference, &patch), target);

    // Their encoder, our decoder.
    let cli_patch = cli_encode(&reference, &target);
    assert_eq!(codec::apply(&reference, &cli_patch, target.len()).unwrap(), target);
}
