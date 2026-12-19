//! Planner parity: `choose` semantics and end-to-end geometry that reconstructs.

use slick_patch::plan::{self, Measurement, Segment};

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

fn measurement(patch_bytes: u64, peak_window_bytes: u64) -> Measurement {
    Measurement {
        segment_mib: None,
        margin_mib: 0,
        patch_bytes,
        peak_window_bytes,
        segments: Vec::new(),
    }
}

#[test]
fn choose_prefers_smallest_patch_within_budget() {
    let results = vec![
        measurement(100, 10),
        measurement(50, 20),
        measurement(200, 5),
    ];
    assert_eq!(choose(&results, 20, 1.10), Some((1, true)));
}

#[test]
fn choose_breaks_ties_toward_smaller_peak() {
    // 55 is within 10% of 50, so the smaller peak wins.
    let results = vec![measurement(50, 20), measurement(55, 10)];
    assert_eq!(choose(&results, 20, 1.10), Some((1, true)));
    // Outside tolerance the smaller patch wins despite the peak.
    let results = vec![measurement(50, 20), measurement(60, 10)];
    assert_eq!(choose(&results, 20, 1.10), Some((0, true)));
}

#[test]
fn choose_never_picks_whole_file_when_nothing_fits() {
    // The whole-file row has the smallest patch but the worst peak; with no
    // affordable row the smallest peak must win, not the smallest patch.
    let results = vec![measurement(10, 1000), measurement(500, 100)];
    assert_eq!(choose(&results, 50, 1.10), Some((1, false)));
}

#[test]
fn choose_empty_is_none() {
    assert_eq!(choose(&[], 50, 1.10), None);
}

#[test]
fn choose_degenerate_tolerance_falls_back_without_panicking() {
    let results = vec![measurement(50, 20), measurement(55, 10)];
    // Under 1.0 (or NaN) even the best row misses its own ceiling; the
    // fallback is the smallest patch, not a panic.
    assert_eq!(choose(&results, 20, 0.5), Some((0, true)));
    assert_eq!(choose(&results, 20, f64::NAN), Some((0, true)));
}

#[test]
fn plan_rejects_unusable_arguments() {
    let reference = bytes(23, 1 << 20);
    let target = bytes(23, 1 << 20);
    assert!(plan::plan(&reference, &target, 512 << 20, f64::NAN, 1).is_none());
    assert!(plan::plan(&reference, &target, 512 << 20, 0.0, 1).is_none());
    assert!(plan::plan(&reference, &target, 512 << 20, 1.10, 0).is_none());
    assert!(plan::plan(&reference, &target, 512 << 20, 1.10, 99).is_none());
}

#[test]
fn hostile_geometry_returns_none_without_panicking() {
    let reference = bytes(24, 1 << 10);
    let target = bytes(24, 1 << 10);
    assert!(plan::measure(&reference, &target, Some(u64::MAX), 0, 1).is_none());
    assert!(plan::measure(&reference, &target, Some(8), u64::MAX, 1).is_none());
}

#[test]
fn exhausted_reference_shrinks_windows_instead_of_panicking() {
    let target = vec![7u8; 20 << 20];
    let measured = plan::measure(&[], &target, Some(8), 0, 1).expect("degenerate but valid");
    assert_eq!(measured.segments.len(), 3);
    assert!(measured.segments.iter().all(|s| s.ref_len == 0));
    for segment in &measured.segments {
        assert!(segment.ref_offset <= segment.ref_offset + segment.ref_len);
    }
}

fn choose(results: &[Measurement], budget: u64, tolerance: f64) -> Option<(usize, bool)> {
    plan::choose(results, budget, tolerance)
}

#[test]
fn planned_geometry_reconstructs_byte_exact() {
    // 20 MiB with a shifted middle: small enough for a unit test, large
    // enough that the 8 MiB candidates are considered.
    let reference = bytes(11, 20 << 20);
    let mut target = reference.clone();
    target[9 << 20..11 << 20].copy_from_slice(&bytes(12, 2 << 20));

    let (planned, within) =
        plan::plan(&reference, &target, 512 << 20, 1.10, 1).expect("must delta");
    assert!(within, "a 512 MiB budget fits any cut of a 20 MiB file");
    assert!(!planned.segments.is_empty());

    // Segments must tile the output with no gap or overlap.
    let mut at = 0u64;
    for segment in &planned.segments {
        assert_eq!(segment.out_offset, at, "segments must tile exactly");
        at += segment.out_len;
    }
    assert_eq!(at, target.len() as u64);

    // Peak accounting must match the widest window actually needed.
    let peak = planned
        .segments
        .iter()
        .map(|s: &Segment| s.ref_len + s.out_len)
        .max()
        .unwrap();
    assert_eq!(planned.peak_window_bytes, peak);

    // Every segment decodes against its own window and concatenates to target.
    let mut rebuilt = Vec::with_capacity(target.len());
    for segment in &planned.segments {
        let window = &reference
            [segment.ref_offset as usize..(segment.ref_offset + segment.ref_len) as usize];
        let want =
            &target[segment.out_offset as usize..(segment.out_offset + segment.out_len) as usize];
        let patch = slick_patch::codec::make(window, want, 1).unwrap();
        rebuilt.extend_from_slice(&slick_patch::codec::apply(window, &patch, want.len()).unwrap());
    }
    assert_eq!(rebuilt, target);
}

#[test]
fn unshared_bytes_have_no_plan() {
    let reference = bytes(21, 1 << 20);
    let target = bytes(22, 1 << 20);
    assert!(plan::plan(&reference, &target, 512 << 20, 1.10, 1).is_none());
}

#[test]
fn plan_files_agrees_with_plan() {
    // 10 MiB with a replaced middle: large enough that the 8 MiB
    // candidates are considered, small enough to stay fast.
    let reference = bytes(51, 10 << 20);
    let mut target = reference.clone();
    target[4 << 20..6 << 20].copy_from_slice(&bytes(52, 2 << 20));

    let dir = std::env::temp_dir().join(format!("slick-plan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ref_path = dir.join("plan-files-ref.bin");
    let tgt_path = dir.join("plan-files-tgt.bin");
    std::fs::write(&ref_path, &reference).unwrap();
    std::fs::write(&tgt_path, &target).unwrap();

    let from_slices =
        plan::plan(&reference, &target, 512 << 20, 1.10, 1).expect("fixture must delta");
    let from_files = plan::plan_files(&ref_path, &tgt_path, 512 << 20, 1.10, 1)
        .unwrap()
        .expect("mapped fixture must delta");

    assert_eq!(from_files.1, from_slices.1);
    assert_eq!(from_files.0.segment_mib, from_slices.0.segment_mib);
    assert_eq!(from_files.0.margin_mib, from_slices.0.margin_mib);
    assert_eq!(from_files.0.patch_bytes, from_slices.0.patch_bytes);
    assert_eq!(
        from_files.0.peak_window_bytes,
        from_slices.0.peak_window_bytes
    );
    assert_eq!(from_files.0.segments, from_slices.0.segments);

    // Agreement extends to the no-plan case.
    let lonely_ref = bytes(53, 1 << 20);
    let lonely_tgt = bytes(54, 1 << 20);
    assert!(plan::plan(&lonely_ref, &lonely_tgt, 512 << 20, 1.10, 1).is_none());
    let lonely_ref_path = dir.join("plan-files-lonely-ref.bin");
    let lonely_tgt_path = dir.join("plan-files-lonely-tgt.bin");
    std::fs::write(&lonely_ref_path, &lonely_ref).unwrap();
    std::fs::write(&lonely_tgt_path, &lonely_tgt).unwrap();
    assert!(
        plan::plan_files(&lonely_ref_path, &lonely_tgt_path, 512 << 20, 1.10, 1)
            .unwrap()
            .is_none()
    );
}
