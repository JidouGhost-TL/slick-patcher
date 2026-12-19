//! Measured segmentation: how to cut a file so it deltas smallest.
//!
//! A file that grew shifts everything past the insertion, so aligned segments
//! stop matching; and zstd stores the input raw at certain reference sizes
//! with no warning. So every candidate cut is measured, every stored result is
//! rejected, and the budget is a constraint while patch size is the objective
//! within it.
//!
//! [`choose`] is pure and shared by every caller. [`measure`] and [`plan`]
//! need the native encoder.

#[cfg(feature = "native")]
use crate::codec::STORED_RATIO;
#[cfg(feature = "native")]
use std::path::Path;

/// Segment size and reference margin either side, in MiB. `None` spans the file.
pub const CANDIDATES: &[(Option<u64>, u64)] = &[
    (None, 0),
    (Some(256), 0),
    (Some(256), 16),
    (Some(128), 0),
    (Some(128), 16),
    (Some(64), 0),
    (Some(64), 16),
    (Some(32), 0),
    (Some(32), 8),
    (Some(16), 0),
    (Some(16), 8),
    (Some(8), 0),
    (Some(8), 4),
];

/// One output window and the reference window it is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub out_offset: u64,
    pub out_len: u64,
    pub ref_offset: u64,
    pub ref_len: u64,
}

/// One candidate cut, measured.
#[derive(Debug, Clone)]
pub struct Measurement {
    pub segment_mib: Option<u64>,
    pub margin_mib: u64,
    pub patch_bytes: u64,
    pub peak_window_bytes: u64,
    pub segments: Vec<Segment>,
}

/// Total patch bytes and peak window for one candidate, or `None` if unusable.
///
/// A candidate is unusable when any segment stores raw — that cut would
/// silently cost the player the whole window.
#[cfg(feature = "native")]
pub fn measure(
    reference: &[u8],
    target: &[u8],
    segment_mib: Option<u64>,
    margin_mib: u64,
    level: i32,
) -> Option<Measurement> {
    let target_len = target.len() as u64;
    let reference_len = reference.len() as u64;
    let step = match segment_mib {
        Some(mib) => mib.checked_mul(1 << 20)?,
        None => target_len,
    };
    if step == 0 {
        return None;
    }
    let margin = if segment_mib.is_none() { 0 } else { margin_mib.checked_mul(1 << 20)? };
    let mut segments = Vec::new();
    let mut total = 0u64;
    let mut peak = 0u64;
    let mut offset = 0u64;
    while offset < target_len {
        let out_len = step.min(target_len - offset);
        let (low, high) = if segment_mib.is_none() {
            (0, reference_len)
        } else {
            let high = offset.saturating_add(step).saturating_add(margin).min(reference_len);
            // The window shrinks — to empty — once offsets run past what the
            // reference holds; without the clamp the range inverts and panics.
            (offset.saturating_sub(margin).min(high), high)
        };
        let patch = crate::codec::make_raw(
            &reference[low as usize..high as usize],
            &target[offset as usize..(offset + out_len) as usize],
            level,
        )
        .ok()?;
        if patch.len() as f64 >= out_len as f64 * STORED_RATIO {
            return None;
        }
        total += patch.len() as u64;
        peak = peak.max((high - low) + out_len);
        segments.push(Segment {
            out_offset: offset,
            out_len,
            ref_offset: low,
            ref_len: high - low,
        });
        offset += out_len;
    }
    Some(Measurement {
        segment_mib,
        margin_mib,
        patch_bytes: total,
        peak_window_bytes: peak,
        segments,
    })
}

/// Pick a measurement: smallest patch within budget, ties broken toward the
/// smaller peak; when nothing fits, the smallest peak regardless.
///
/// Returns the index and whether it is within budget. Choosing the smallest
/// patch when nothing fits would pick the whole-file plan — the worst memory
/// outcome there is — which is exactly backwards.
///
/// Total: a tolerance under `1.0` (or NaN) can exclude even the best row, so
/// an empty shortlist falls back to the smallest patch rather than panicking.
pub fn choose(results: &[Measurement], budget: u64, tolerance: f64) -> Option<(usize, bool)> {
    let affordable: Vec<usize> = results
        .iter()
        .enumerate()
        .filter_map(|(index, row)| (row.peak_window_bytes <= budget).then_some(index))
        .collect();
    if !affordable.is_empty() {
        let best = affordable
            .iter()
            .map(|&index| results[index].patch_bytes)
            .min()
            .expect("affordable is not empty");
        let ceiling = best as f64 * tolerance;
        let shortlist: Vec<usize> = affordable
            .into_iter()
            .filter(|&index| results[index].patch_bytes as f64 <= ceiling)
            .collect();
        if shortlist.is_empty() {
            let pick = results
                .iter()
                .enumerate()
                .filter(|(_, row)| row.peak_window_bytes <= budget)
                .min_by_key(|(_, row)| row.patch_bytes)
                .expect("affordable is not empty")
                .0;
            return Some((pick, true));
        }
        let pick = shortlist
            .into_iter()
            .min_by_key(|&index| results[index].peak_window_bytes)
            .expect("shortlist is not empty");
        return Some((pick, true));
    }
    results
        .iter()
        .enumerate()
        .min_by_key(|(_, row)| row.peak_window_bytes)
        .map(|(index, _)| (index, false))
}

/// Measure every candidate cut and pick one. `None` means no cut deltas at
/// all — zstd stored a segment raw for every candidate — or the arguments
/// are unusable (non-finite or non-positive tolerance, level outside
/// `1..=22`).
#[cfg(feature = "native")]
pub fn plan(
    reference: &[u8],
    target: &[u8],
    budget: u64,
    tolerance: f64,
    level: i32,
) -> Option<(Measurement, bool)> {
    if !tolerance.is_finite() || tolerance <= 0.0 || !(1..=22).contains(&level) {
        return None;
    }
    let mut results = Vec::new();
    for &(segment_mib, margin_mib) in CANDIDATES {
        if segment_mib.is_some_and(|mib| mib << 20 >= target.len() as u64) {
            continue;
        }
        if let Some(measured) = measure(reference, target, segment_mib, margin_mib, level) {
            results.push(measured);
        }
    }
    choose(&results, budget, tolerance).map(|(index, within)| (results[index].clone(), within))
}

/// Measure every candidate cut directly from two files via memory maps.
///
/// Equivalent to reading both files whole and calling [`plan`], but the
/// inputs stay mapped instead of heap-allocated, so multi-gigabyte files
/// plan without spiking memory.
///
/// Safety caveat: the files must not be modified while mapped — a concurrent
/// write or truncation can surface torn bytes or abort the process. Callers
/// must ensure the inputs are stable for the duration of the call.
#[cfg(feature = "native")]
pub fn plan_files(
    ref_path: &Path,
    tgt_path: &Path,
    budget: u64,
    tolerance: f64,
    level: i32,
) -> crate::Result<Option<(Measurement, bool)>> {
    let ref_file = std::fs::File::open(ref_path).map_err(|e| crate::error::at(ref_path, e))?;
    let tgt_file = std::fs::File::open(tgt_path).map_err(|e| crate::error::at(tgt_path, e))?;
    // SAFETY: the caller upholds the documented contract that neither file
    // is modified while mapped; the maps are read-only and do not outlive
    // this call.
    let reference =
        unsafe { memmap2::Mmap::map(&ref_file) }.map_err(|e| crate::error::at(ref_path, e))?;
    let target =
        unsafe { memmap2::Mmap::map(&tgt_file) }.map_err(|e| crate::error::at(tgt_path, e))?;
    Ok(plan(&reference, &target, budget, tolerance, level))
}
