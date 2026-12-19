//! Python bindings: the generator side both projects call into.
//!
//! Bytes in, bytes out; files are read inside Rust so large inputs cross the
//! boundary once. Errors surface as `ValueError` with the library message.

// `PyResult<Bound<..>>` returns trip a known clippy/pyo3 false positive.
#![allow(clippy::useless_conversion)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

fn value(error: slick_patch::Error) -> PyErr {
    PyErr::new::<pyo3::exceptions::PyValueError, _>(error.to_string())
}

/// Build a zstd delta turning `reference` into `target` at `level` (1..=22).
///
/// Refuses the silent store: a patch near the size of its input matched
/// nothing and is returned as an error, not as a patch.
#[pyfunction]
fn make_patch<'py>(
    py: Python<'py>,
    reference: &[u8],
    target: &[u8],
    level: i32,
) -> PyResult<Bound<'py, PyBytes>> {
    let out = slick_patch::codec::make(reference, target, level).map_err(value)?;
    Ok(PyBytes::new_bound(py, &out))
}

/// Reconstruct `expected_len` bytes from `reference` and `patch`.
///
/// The caller must already have proved `reference` is the right bytes.
#[pyfunction]
fn apply_patch<'py>(
    py: Python<'py>,
    reference: &[u8],
    patch: &[u8],
    expected_len: usize,
) -> PyResult<Bound<'py, PyBytes>> {
    let out = slick_patch::codec::apply(reference, patch, expected_len).map_err(value)?;
    Ok(PyBytes::new_bound(py, &out))
}

/// Compress without a reference. Storing incompressible input is expected here.
#[pyfunction]
fn make_standalone<'py>(
    py: Python<'py>,
    target: &[u8],
    level: i32,
) -> PyResult<Bound<'py, PyBytes>> {
    let out = slick_patch::codec::make_standalone(target, level).map_err(value)?;
    Ok(PyBytes::new_bound(py, &out))
}

/// Build a single-compressed HDiff delta in process.
#[pyfunction]
#[pyo3(signature = (reference, target, level = 22))]
fn make_hdiff<'py>(
    py: Python<'py>,
    reference: &[u8],
    target: &[u8],
    level: i32,
) -> PyResult<Bound<'py, PyBytes>> {
    let out = py
        .allow_threads(|| slick_patch::hdiff::make_hdiff(reference, target, level))
        .map_err(value)?;
    Ok(PyBytes::new_bound(py, &out))
}

/// Apply HDiff with explicit size and optional allocation caps.
#[pyfunction]
#[pyo3(signature = (reference, patch, expected_len, max_output_bytes = None, max_cache_bytes = 67108864))]
fn apply_hdiff<'py>(
    py: Python<'py>,
    reference: &[u8],
    patch: &[u8],
    expected_len: usize,
    max_output_bytes: Option<usize>,
    max_cache_bytes: usize,
) -> PyResult<Bound<'py, PyBytes>> {
    let out = py
        .allow_threads(|| {
            slick_patch::hdiff::apply_hdiff_bounded(
                reference,
                patch,
                expected_len,
                max_output_bytes.unwrap_or(expected_len),
                max_cache_bytes,
            )
        })
        .map_err(value)?;
    Ok(PyBytes::new_bound(py, &out))
}

/// SHA-256 of a file, streamed.
#[pyfunction]
fn sha256_file(path: PathBuf) -> PyResult<String> {
    slick_patch::hash::of_file(&path).map_err(value)
}

/// Measure every candidate segmentation of `target` against `reference` and
/// pick the smallest patch within `budget_bytes`, ties toward the smaller
/// peak. Returns a dict with `segments`, or `None` when nothing deltas.
///
/// Both files are memory-mapped for measurement, so multi-gigabyte inputs
/// plan without loading them whole.
#[pyfunction]
#[pyo3(signature = (reference, target, budget_bytes, tolerance = 1.10, level = 1))]
fn plan_files(
    py: Python<'_>,
    reference: PathBuf,
    target: PathBuf,
    budget_bytes: u64,
    tolerance: f64,
    level: i32,
) -> PyResult<Option<Py<PyDict>>> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(value(slick_patch::Error::Refused(format!(
            "tolerance is {tolerance}, want a finite value over 0"
        ))));
    }
    if !(1..=22).contains(&level) {
        return Err(value(slick_patch::Error::Refused(format!(
            "zstd level is {level}, want 1..=22"
        ))));
    }
    let Some((measured, within)) =
        slick_patch::plan::plan_files(&reference, &target, budget_bytes, tolerance, level)
            .map_err(value)?
    else {
        return Ok(None);
    };
    let dict = PyDict::new_bound(py);
    dict.set_item("segment_mib", measured.segment_mib)?;
    dict.set_item("margin_mib", measured.margin_mib)?;
    dict.set_item("patch_bytes", measured.patch_bytes)?;
    dict.set_item("peak_window_bytes", measured.peak_window_bytes)?;
    dict.set_item("within_budget", within)?;
    // BTreeMap, not HashMap: segment dicts must serialize in a stable order.
    let segments: Vec<BTreeMap<&str, u64>> = measured
        .segments
        .iter()
        .map(|segment| {
            BTreeMap::from([
                ("out_offset", segment.out_offset),
                ("out_len", segment.out_len),
                ("ref_offset", segment.ref_offset),
                ("ref_len", segment.ref_len),
            ])
        })
        .collect();
    dict.set_item("segments", segments)?;
    Ok(Some(dict.into()))
}

/// Rebuild one file from `reference` plus the patch blobs a `PatchFile`
/// manifest names, writing `output` and proving it.
///
/// `patch_file_json` is one `files[]` entry of a `slick-patch-set/v1`
/// manifest; patch blobs load from `patches_dir` by locator (locators that
/// would escape the directory are refused). Pass a precomputed
/// `reference_sha256` to skip re-hashing a surveyed source, or `None` to
/// hash it here. Returns `(bytes, sha256)`.
///
/// This is what generator verify steps call instead of spawning one `zstd`
/// subprocess per segment: in-process decode, single-pass output hashing,
/// and the final target hash as the mandatory gate.
#[pyfunction]
#[pyo3(signature = (reference, reference_sha256, patch_file_json, patches_dir, output))]
fn reconstruct(
    reference: PathBuf,
    reference_sha256: Option<String>,
    patch_file_json: String,
    patches_dir: PathBuf,
    output: PathBuf,
) -> PyResult<(u64, String)> {
    let file: slick_patch::manifest::PatchFile =
        serde_json::from_str(&patch_file_json).map_err(|e| {
            value(slick_patch::Error::Refused(format!(
                "patch file entry: {e}"
            )))
        })?;
    file.validate().map_err(value)?;
    let expected_reference = match reference_sha256 {
        Some(sha) => sha,
        None => slick_patch::hash::of_file(&reference).map_err(value)?,
    };
    let mut blobs = Vec::with_capacity(file.segments.len());
    for segment in &file.segments {
        let path = segment.resolve(&patches_dir).map_err(value)?;
        blobs.push(std::fs::read(&path).map_err(|e| {
            value(slick_patch::Error::Io {
                path: path.clone(),
                source: e,
            })
        })?);
    }
    let patch_refs: Vec<&[u8]> = blobs.iter().map(Vec::as_slice).collect();
    let mut progress = |_: u64, _: u64| {};
    let report = slick_patch::apply::apply_segments(
        &reference,
        &expected_reference,
        &file,
        &patch_refs,
        &output,
        &slick_patch::apply::ApplyOptions::default(),
        &mut progress,
    )
    .map_err(value)?;
    Ok((report.bytes, report.sha256))
}

/// Simulate an edit script against `data` without changing anything.
/// Returns the report as JSON; per-op gate failures are `refused` states,
/// not errors.
#[pyfunction]
fn edit_dry_run(data: &[u8], script_json: &str) -> PyResult<String> {
    let script =
        slick_patch_edit::script::Script::from_slice(script_json.as_bytes()).map_err(value)?;
    let report = slick_patch_edit::dry_run(&script, data).map_err(value)?;
    serde_json::to_string(&report)
        .map_err(|e| value(slick_patch::Error::Refused(format!("report: {e}"))))
}

/// Apply an edit script to `data`. Returns
/// `(patched_bytes, report_json, revert_script_json)`.
#[pyfunction]
fn edit_apply<'py>(
    py: Python<'py>,
    data: &[u8],
    script_json: &str,
) -> PyResult<(Bound<'py, PyBytes>, String, String)> {
    let script =
        slick_patch_edit::script::Script::from_slice(script_json.as_bytes()).map_err(value)?;
    let (patched, report, revert) = slick_patch_edit::apply(&script, data).map_err(value)?;
    let report = serde_json::to_string(&report)
        .map_err(|e| value(slick_patch::Error::Refused(format!("report: {e}"))))?;
    let revert = serde_json::to_string(&revert)
        .map_err(|e| value(slick_patch::Error::Refused(format!("revert script: {e}"))))?;
    Ok((PyBytes::new_bound(py, &patched), report, revert))
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(make_hdiff, m)?)?;
    m.add_function(wrap_pyfunction!(apply_hdiff, m)?)?;
    m.add_function(wrap_pyfunction!(make_patch, m)?)?;
    m.add_function(wrap_pyfunction!(apply_patch, m)?)?;
    m.add_function(wrap_pyfunction!(make_standalone, m)?)?;
    m.add_function(wrap_pyfunction!(sha256_file, m)?)?;
    m.add_function(wrap_pyfunction!(plan_files, m)?)?;
    m.add_function(wrap_pyfunction!(reconstruct, m)?)?;
    m.add_function(wrap_pyfunction!(edit_dry_run, m)?)?;
    m.add_function(wrap_pyfunction!(edit_apply, m)?)?;
    Ok(())
}
