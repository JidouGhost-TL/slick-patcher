//! Execution: dry-run reporting, verified application, revert generation.
//!
//! Both passes simulate ops in order over a working copy. Application is
//! atomic by construction: a refusal discards the copy, so callers never see
//! a half-written buffer. Static writes must be pairwise disjoint and fall
//! inside the innermost open region; appends grow the file and bind offsets
//! later ops can derive from.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use slick_patch::Error;

use crate::script::{CheckAlgo, Op, Revert, Script, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// A gate that holds, or an op with nothing to do.
    Satisfied,
    /// Would change bytes (dry run) or changed them (apply).
    WillApply,
    /// Already in the post-state; a re-run is a no-op, not an error.
    Noop,
    /// Fails its gate. Dry runs report it; apply stops here.
    Refused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpReport {
    pub index: usize,
    pub op: String,
    pub offset: Option<u64>,
    pub state: State,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub ok: bool,
    pub ops: Vec<OpReport>,
    pub appends: BTreeMap<String, u64>,
    pub sha_before: String,
    pub sha_after: Option<String>,
    pub bytes_changed: u64,
}

/// Simulate the script without changing anything. Errors only on malformed
/// scripts (bad regex, unbound names, out-of-bounds ranges); per-op gate
/// failures come back as `Refused` states with `ok: false`.
pub fn dry_run(script: &Script, data: &[u8]) -> Result<Report, Error> {
    run(script, data, false).map(|(report, _, _)| report)
}

/// Apply the script, refusing on the first failed gate. Returns the patched
/// bytes, the report, and a revert script that restores every op marked
/// [`Revert::Restore`].
pub fn apply(script: &Script, data: &[u8]) -> Result<(Vec<u8>, Report, Script), Error> {
    let (report, bytes, revert) = run(script, data, true)?;
    Ok((bytes.expect("apply keeps its working copy"), report, revert))
}

struct Sim {
    bytes: Vec<u8>,
    appends: BTreeMap<String, u64>,
    region: Option<(u64, u64)>,
    stored: Vec<(u64, u64)>,
    revert_ops: Vec<Op>,
    pre_append_len: Option<u64>,
    changed: u64,
}

fn op_name(op: &Op) -> &'static str {
    match op {
        Op::Expect { .. } => "expect",
        Op::ExpectPattern { .. } => "expect_pattern",
        Op::Write { .. } => "write",
        Op::WriteInt { .. } => "write_int",
        Op::Append { .. } => "append",
        Op::Truncate { .. } => "truncate",
        Op::BeginRegion { .. } => "begin_region",
        Op::EndRegion => "end_region",
        Op::Checksum { .. } => "checksum",
    }
}

fn run(
    script: &Script,
    data: &[u8],
    strict: bool,
) -> Result<(Report, Option<Vec<u8>>, Script), Error> {
    if let Some(expected) = script.source_sha256.as_deref() {
        let found = slick_patch::hash::of_bytes(data);
        if found != expected {
            return Err(Error::Hash {
                what: "edit script source".to_string(),
                expected: expected.to_string(),
                found,
            });
        }
    }
    let mut sim = Sim {
        bytes: data.to_vec(),
        appends: BTreeMap::new(),
        region: None,
        stored: Vec::new(),
        revert_ops: Vec::new(),
        pre_append_len: None,
        changed: 0,
    };
    let mut ops = Vec::with_capacity(script.ops.len());
    let mut ok = true;
    for (index, op) in script.ops.iter().enumerate() {
        let report = step(index, op, &mut sim)?;
        if report.state == State::Refused {
            ok = false;
            ops.push(report.clone());
            if strict {
                return Err(Error::Refused(format!(
                    "op {index} ({}): {}",
                    op_name(op),
                    report.detail
                )));
            }
            // A refused dry run keeps simulating: one report names every
            // problem, not just the first.
            continue;
        }
        ops.push(report);
    }
    if let Some(len) = sim.pre_append_len {
        sim.revert_ops.push(Op::Truncate { len });
    }
    sim.revert_ops.reverse();
    let sha_after = ok.then(|| slick_patch::hash::of_bytes(&sim.bytes));
    let report = Report {
        ok,
        ops,
        appends: sim.appends.clone(),
        sha_before: slick_patch::hash::of_bytes(data),
        sha_after: sha_after.clone(),
        bytes_changed: sim.changed,
    };
    let revert = Script {
        schema: crate::script::SCRIPT_SCHEMA.to_string(),
        target: script.target.as_ref().map(|t| format!("revert of {t}")),
        source_sha256: sha_after,
        ops: sim.revert_ops,
    };
    Ok((report, ok.then_some(sim.bytes), revert))
}

fn step(index: usize, op: &Op, sim: &mut Sim) -> Result<OpReport, Error> {
    let here = |state, detail: String| OpReport {
        index,
        op: op_name(op).to_string(),
        offset: op_offset(op),
        state,
        detail,
    };
    match op {
        Op::Expect { offset, bytes } => {
            let current = range_of(sim, *offset, bytes.len() as u64)?;
            if current == bytes.as_slice() {
                Ok(here(
                    State::Satisfied,
                    format!("{} bytes match", bytes.len()),
                ))
            } else {
                Ok(here(State::Refused, "bytes differ".to_string()))
            }
        }
        Op::ExpectPattern { offset, len, regex } => {
            let current = range_of(sim, *offset, *len)?;
            let text = match std::str::from_utf8(current) {
                Ok(text) => text,
                Err(_) => return Ok(here(State::Refused, "range is not UTF-8".to_string())),
            };
            let full = format!("\\A(?:{regex})\\z");
            let matcher =
                regex::Regex::new(&full).map_err(|e| malformed(index, op, &e.to_string()))?;
            if matcher.is_match(text) {
                Ok(here(State::Satisfied, "pattern matches".to_string()))
            } else {
                Ok(here(State::Refused, format!("{text:?} does not match")))
            }
        }
        Op::Write {
            offset,
            expected,
            bytes,
            revert,
        } => {
            if bytes.is_empty() {
                return Err(malformed(index, op, "empty write"));
            }
            let current = range_of(sim, *offset, bytes.len() as u64)?.to_vec();
            if current == *bytes && expected.as_slice() != bytes.as_slice() {
                return Ok(here(State::Noop, "already patched".to_string()));
            }
            if current != *expected {
                return Ok(here(
                    State::Refused,
                    "expected bytes not present".to_string(),
                ));
            }
            if expected.as_slice() == bytes.as_slice() {
                return Ok(here(State::Noop, "expected equals replacement".to_string()));
            }
            if let Err(detail) = claim(sim, *offset, bytes.len() as u64) {
                return Ok(here(State::Refused, detail));
            }
            sim.bytes[*offset as usize..*offset as usize + bytes.len()].copy_from_slice(bytes);
            sim.changed += bytes.len() as u64;
            if *revert == Revert::Restore {
                sim.revert_ops.push(Op::Write {
                    offset: *offset,
                    expected: bytes.clone(),
                    bytes: current,
                    revert: Revert::Restore,
                });
            }
            Ok(here(State::WillApply, format!("{} bytes", bytes.len())))
        }
        Op::WriteInt {
            offset,
            fmt,
            expected,
            value,
            revert,
        } => {
            let resolved = resolve_value(index, op, sim, value)?;
            let encoded = fmt.encode(resolved).map_err(|e| malformed(index, op, &e))?;
            let current = range_of(sim, *offset, fmt.width() as u64)?.to_vec();
            let current_value = fmt
                .decode(&current)
                .ok_or_else(|| malformed(index, op, "field width drift"))?;
            if current_value == resolved {
                return Ok(here(State::Noop, format!("already {resolved}")));
            }
            if let Some(want) = expected {
                if current_value != *want {
                    return Ok(here(
                        State::Refused,
                        format!("holds {current_value}, expected {want}"),
                    ));
                }
            }
            if let Err(detail) = claim(sim, *offset, fmt.width() as u64) {
                return Ok(here(State::Refused, detail));
            }
            sim.bytes[*offset as usize..*offset as usize + encoded.len()].copy_from_slice(&encoded);
            sim.changed += encoded.len() as u64;
            if *revert == Revert::Restore {
                sim.revert_ops.push(Op::WriteInt {
                    offset: *offset,
                    fmt: *fmt,
                    expected: Some(resolved),
                    value: Value::Literal(current_value),
                    revert: Revert::Restore,
                });
            }
            Ok(here(
                State::WillApply,
                format!("{current_value} -> {resolved}"),
            ))
        }
        Op::Append { id, bytes } => {
            if bytes.is_empty() {
                return Err(malformed(index, op, "empty append"));
            }
            if sim.appends.contains_key(id) {
                return Err(malformed(
                    index,
                    op,
                    &format!("append id {id:?} bound twice"),
                ));
            }
            let at = sim.bytes.len() as u64;
            sim.pre_append_len.get_or_insert(at);
            sim.bytes.extend_from_slice(bytes);
            sim.appends.insert(id.clone(), at);
            sim.changed += bytes.len() as u64;
            Ok(here(
                State::WillApply,
                format!("{} bytes at {at}", bytes.len()),
            ))
        }
        Op::Truncate { len } => {
            let current = sim.bytes.len() as u64;
            if *len > current {
                return Ok(here(
                    State::Refused,
                    format!("{current} bytes, cannot extend to {len}"),
                ));
            }
            if *len == current {
                return Ok(here(State::Noop, "already that length".to_string()));
            }
            sim.bytes.truncate(*len as usize);
            Ok(here(State::WillApply, format!("{current} -> {len}")))
        }
        Op::BeginRegion { start, end } => {
            if start >= end {
                return Err(malformed(index, op, "empty region"));
            }
            sim.region = Some((*start, *end));
            Ok(here(State::Satisfied, format!("{start}..{end}")))
        }
        Op::EndRegion => {
            sim.region = None;
            Ok(here(State::Satisfied, "region closed".to_string()))
        }
        Op::Checksum {
            algo,
            start,
            end,
            store_at,
            revert,
        } => {
            let body = range_of(
                sim,
                *start,
                end.checked_sub(*start)
                    .ok_or_else(|| malformed(index, op, "checksum range ends before it starts"))?,
            )?
            .to_vec();
            // A store inside its own body is self-inconsistent: the sum would
            // cover the pre-store bytes while claiming to cover the result.
            let store_end = store_at.saturating_add(algo.width() as u64);
            if *store_at < *end && *start < store_end {
                return Ok(here(
                    State::Refused,
                    "store_at lies inside the checksummed body".to_string(),
                ));
            }
            let encoded = algo.compute(&body);
            let current = range_of(sim, *store_at, encoded.len() as u64)?.to_vec();
            if current == encoded {
                return Ok(here(State::Noop, "checksum already current".to_string()));
            }
            if let Err(detail) = claim(sim, *store_at, encoded.len() as u64) {
                return Ok(here(State::Refused, detail));
            }
            sim.bytes[*store_at as usize..*store_at as usize + encoded.len()]
                .copy_from_slice(&encoded);
            // The store is re-read and re-verified: a computed value is only
            // as honest as the bytes that landed.
            let stored = range_of(sim, *store_at, encoded.len() as u64)?.to_vec();
            if stored != encoded {
                return Ok(here(
                    State::Refused,
                    "stored checksum does not verify".to_string(),
                ));
            }
            sim.changed += encoded.len() as u64;
            if *revert == Revert::Restore {
                sim.revert_ops.push(Op::Write {
                    offset: *store_at,
                    expected: encoded,
                    bytes: current,
                    revert: Revert::Restore,
                });
            }
            Ok(here(
                State::WillApply,
                format!("{:?} over {start}..{end}", algo_name(*algo)),
            ))
        }
    }
}

fn algo_name(algo: CheckAlgo) -> &'static str {
    match algo {
        CheckAlgo::Sum16Be => "sum16be",
        CheckAlgo::Sum16Le => "sum16le",
    }
}

fn op_offset(op: &Op) -> Option<u64> {
    match op {
        Op::Expect { offset, .. }
        | Op::ExpectPattern { offset, .. }
        | Op::Write { offset, .. }
        | Op::WriteInt { offset, .. } => Some(*offset),
        Op::Checksum { store_at, .. } => Some(*store_at),
        Op::Truncate { len } => Some(*len),
        Op::Append { .. } | Op::BeginRegion { .. } | Op::EndRegion => None,
    }
}

fn malformed(index: usize, op: &Op, detail: &str) -> Error {
    Error::Refused(format!(
        "op {index} ({}): malformed script: {detail}",
        op_name(op)
    ))
}

/// Borrow a byte range, bounds-checked in `u64` before any narrowing cast.
fn range_of(sim: &Sim, offset: u64, len: u64) -> Result<&[u8], Error> {
    let end = offset
        .checked_add(len)
        .filter(|&end| end <= sim.bytes.len() as u64)
        .ok_or_else(|| {
        Error::Refused(format!(
            "range {offset}..{} exceeds {} bytes",
            offset.saturating_add(len),
            sim.bytes.len()
        ))
    })?;
    Ok(&sim.bytes[offset as usize..end as usize])
}

/// Record a stored range: it must be pairwise disjoint from every earlier
/// stored range and fall inside the open region, if any. Violations are gate
/// failures, reported as states like any other mismatch.
fn claim(sim: &mut Sim, offset: u64, len: u64) -> Result<(), String> {
    let end = offset.saturating_add(len);
    if let Some((start, stop)) = sim.region {
        if offset < start || end > stop {
            return Err(format!("{offset}..{end} escapes region {start}..{stop}"));
        }
    }
    for &(prior, prior_end) in &sim.stored {
        if offset < prior_end && prior < end {
            return Err(format!(
                "{offset}..{end} overlaps stored range {prior}..{prior_end}"
            ));
        }
    }
    sim.stored.push((offset, end));
    Ok(())
}

fn resolve_value(index: usize, op: &Op, sim: &Sim, value: &Value) -> Result<i64, Error> {
    match value {
        Value::Literal(value) => Ok(*value),
        Value::AppendOffset { id, minus } => {
            let base =
                sim.appends.get(id).copied().ok_or_else(|| {
                malformed(index, op, &format!("append id {id:?} is not bound"))
            })?;
            let resolved = base.checked_sub(*minus).ok_or_else(|| {
                malformed(
                    index,
                    op,
                    &format!("append {id:?} at {base} minus {minus} underflows"),
                )
            })?;
            i64::try_from(resolved).map_err(|_| malformed(index, op, "resolved offset exceeds i64"))
        }
    }
}
