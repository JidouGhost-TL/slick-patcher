//! Manifest parity: tiling validation and schema refusal.

use slick_patch::manifest::{PatchSet, SET_SCHEMA};
use std::path::Path;

fn set_json(segments: &str, output_bytes: u64) -> String {
    format!(
        r#"{{
      "schema": "{SET_SCHEMA}",
      "format": "zstd-patch-from",
      "files": [{{
        "path": "data/pack/a000.dat",
        "from_sha256": "{}",
        "to_sha256": "{}",
        "output_bytes": {output_bytes},
        "peak_window_bytes": 600,
        "segments": [{segments}]
      }}]
    }}"#,
        "a".repeat(64),
        "b".repeat(64),
    )
}

fn segment(out_offset: u64, out_len: u64) -> String {
    format!(
        r#"{{
        "out_offset": {out_offset}, "out_len": {out_len},
        "ref_offset": 0, "ref_len": 100,
        "patch": "patches/a000-{out_offset}.zst",
        "patch_sha256": "{}",
        "patch_bytes": 10
      }}"#,
        "c".repeat(64),
    )
}

#[test]
fn tiling_segments_parse() {
    let raw = set_json(&format!("{}, {}", segment(0, 400), segment(400, 600)), 1000);
    let set = PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).unwrap();
    assert_eq!(set.output_bytes(), 1000);
    assert_eq!(set.peak_window_bytes(), 600);
    assert!(set.file("data/pack/a000.dat").is_some());
    assert_eq!(set.locators().len(), 2);
}

#[test]
fn gap_is_refused() {
    let raw = set_json(&format!("{}, {}", segment(0, 400), segment(500, 500)), 1000);
    let error = PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).unwrap_err();
    assert!(error.to_string().contains("starts at 500"), "{error}");
}

#[test]
fn overlap_is_refused() {
    let raw = set_json(&format!("{}, {}", segment(0, 400), segment(300, 700)), 1000);
    assert!(PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).is_err());
}

#[test]
fn short_coverage_is_refused() {
    let raw = set_json(&segment(0, 400), 1000);
    let error = PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).unwrap_err();
    assert!(error.to_string().contains("cover 400 bytes"), "{error}");
}

#[test]
fn unknown_schema_is_refused() {
    let raw = set_json(&segment(0, 1000), 1000).replace(SET_SCHEMA, "slick-patch-set/v9");
    let error = PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).unwrap_err();
    assert!(error.to_string().contains("v9"), "{error}");
}

#[test]
fn unknown_format_is_refused() {
    let raw = set_json(&segment(0, 1000), 1000).replace("zstd-patch-from", "bsdiff");
    assert!(PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).is_err());
}

#[test]
fn locators_resolve_inside_and_only_inside() {
    use slick_patch::manifest::Segment;
    let dir = Path::new("/sets/040");
    let inside = |patch: &str| {
        Segment {
        out_offset: 0,
        out_len: 1,
        ref_offset: 0,
        ref_len: 1,
        patch: patch.to_string(),
        patch_sha256: String::new(),
        patch_bytes: 0,
        out_sha256: None,
    }
        .resolve(dir)
    };
    assert_eq!(
        inside("patches/seg.0000.zst").unwrap(),
        dir.join("patches/seg.0000.zst")
    );
    assert!(inside("../escape.zst").is_err());
    assert!(inside("patches/../../escape.zst").is_err());
    assert!(inside("/etc/passwd").is_err());
}

#[test]
fn peak_accounting_saturates_on_hostile_lengths() {
    let raw = set_json(&segment(0, 1000), 1000);
    let set = PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).unwrap();
    let mut hostile = set.file("data/pack/a000.dat").unwrap().clone();
    hostile.segments[0].ref_len = u64::MAX;
    hostile.segments[0].out_len = u64::MAX;
    assert_eq!(hostile.measured_peak_bytes(), u64::MAX);
}

#[test]
fn lone_entries_validate_tiling() {
    let raw = set_json(&format!("{}, {}", segment(0, 400), segment(500, 500)), 1000);
    // Whole-set parse refuses; a lone entry must get the same verdict.
    assert!(PatchSet::from_slice(raw.as_bytes(), Path::new("manifest.json")).is_err());
    let file: slick_patch::manifest::PatchFile = serde_json::from_str(
        &r#"{"path":"x","from_sha256":"f","to_sha256":"t","output_bytes":1000,
            "peak_window_bytes":600,"segments":[]}"#
            .replace(
                "[]",
                &format!("[{}, {}]", segment(0, 400), segment(500, 500)),
            ),
    )
    .unwrap();
    assert!(file.validate().is_err());
}
