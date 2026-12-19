//! Edit-script parity: one test per tool shape the executor unifies.

use slick_patch_edit::script::{CheckAlgo, IntFmt, Op, Revert, Script, Value, SCRIPT_SCHEMA};
use slick_patch_edit::{apply, dry_run};

fn script(ops: Vec<Op>) -> Script {
    Script {
        schema: SCRIPT_SCHEMA.to_string(),
        target: None,
        source_sha256: None,
        ops,
    }
}

fn word(value: u32) -> Vec<u8> {
    value.to_le_bytes().to_vec()
}

/// Fixed-offset word-triple patches: (offset, expected word, new word).
#[test]
fn word_triples_apply_idempotently_and_revert() {
    let triples: Vec<(u64, u32, u32)> = vec![
        (0x100, 0xB4000180, 0xB4000140),
        (0x104, 0xF9000913, 0xA9004D13),
        (0x108, 0xA9417BF3, 0xF9000913),
    ];
    let mut data = vec![0u8; 0x200];
    for (off, orig, _) in &triples {
        data[*off as usize..*off as usize + 4].copy_from_slice(&orig.to_le_bytes());
    }
    let ops = triples
        .iter()
        .map(|(off, orig, new)| Op::Write {
            offset: *off,
            expected: word(*orig),
            bytes: word(*new),
            revert: Revert::Restore,
        })
        .collect();
    let script = script(ops);

    let report = dry_run(&script, &data).unwrap();
    assert!(report.ok);
    let (patched, report, revert) = apply(&script, &data).unwrap();
    assert!(report.ok);
    for (off, _, new) in &triples {
        assert_eq!(
            &patched[*off as usize..*off as usize + 4],
            &new.to_le_bytes()
        );
    }
    // Everything outside the triples is untouched.
    for (i, byte) in patched.iter().enumerate() {
        let touched = triples
            .iter()
            .any(|(off, _, _)| (0..4).any(|k| *off as usize + k == i));
        if !touched {
            assert_eq!(*byte, 0, "byte {i:#x} changed");
        }
    }

    // Re-applying is a no-op; the revert restores byte-exactly.
    let rerun = dry_run(&script, &patched).unwrap();
    assert!(rerun.ok);
    assert!(rerun
        .ops
        .iter()
        .all(|op| op.state == slick_patch_edit::exec::State::Noop));
    let (restored, _, _) = apply(&revert, &patched).unwrap();
    assert_eq!(restored, data);
}

/// A wrong word is the `mixed` state: refusal, and nothing applied.
#[test]
fn mixed_state_refuses_atomically() {
    let mut data = vec![0u8; 0x200];
    data[0x100..0x104].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());
    let script = script(vec![
        Op::Write {
            offset: 0x100,
            expected: word(0xB4000180),
            bytes: word(1),
            revert: Revert::Restore,
        },
        Op::Write {
            offset: 0x104,
            expected: word(0),
            bytes: word(2),
            revert: Revert::Restore,
        },
    ]);
    let report = dry_run(&script, &data).unwrap();
    assert!(!report.ok);
    assert!(apply(&script, &data).is_err());
}

/// The IL2CPP metadata shape: find, validate by pattern, append at EOF,
/// repoint a table entry at the appended bytes relative to its blob.
#[test]
fn append_and_repoint_without_shifting() {
    // Minimal string pool: table [(len, dataIndex)] at 0x40, blob at 0x80.
    let mut data = vec![0u8; 0x100];
    data[0x40..0x48].copy_from_slice(&[18, 0, 0, 0, 0, 0, 0, 0]); // len 18, di 0
    data[0x80..0x92].copy_from_slice(b"https://a.example/");
    let new_text = b"https://mirror.example:8080/pack";
    let script = script(vec![
        Op::ExpectPattern {
            offset: 0x80,
            len: 18,
            regex: r"https://\S+".to_string(),
        },
        Op::Append {
            id: "url".to_string(),
            bytes: new_text.to_vec(),
        },
        Op::WriteInt {
            offset: 0x40,
            fmt: IntFmt::U32Le,
            expected: Some(18),
            value: Value::Literal(new_text.len() as i64),
            revert: Revert::Restore,
        },
        Op::WriteInt {
            offset: 0x44,
            fmt: IntFmt::I32Le,
            expected: Some(0),
            value: Value::AppendOffset {
                id: "url".to_string(),
                minus: 0x80,
            },
            revert: Revert::Restore,
        },
    ]);
    let (patched, report, revert) = apply(&script, &data).unwrap();
    assert!(report.ok);
    assert_eq!(report.appends["url"], 0x100);
    // The old blob is untouched; the table points past it.
    assert_eq!(&patched[0x80..0x92], b"https://a.example/");
    assert_eq!(&patched[0x100..0x100 + new_text.len()], new_text);
    assert_eq!(
        u32::from_le_bytes(patched[0x40..0x44].try_into().unwrap()),
        new_text.len() as u32
    );
    assert_eq!(
        i32::from_le_bytes(patched[0x44..0x48].try_into().unwrap()),
        0x80
    );
    let (restored, _, _) = apply(&revert, &patched).unwrap();
    assert_eq!(restored, data);
}

/// The save-file shape: typed field writes plus recomputed checksums.
#[test]
fn typed_fields_with_checksum_repair() {
    // [version u32be][funds u32be][sum u16be over first 8]
    let mut data = vec![0u8; 10];
    data[0..4].copy_from_slice(&0x0Fu32.to_be_bytes());
    data[4..8].copy_from_slice(&100u32.to_be_bytes());
    let sum: u16 = data[0..8].iter().map(|b| *b as u16).sum();
    data[8..10].copy_from_slice(&sum.to_be_bytes());
    let script = script(vec![
        Op::WriteInt {
            offset: 4,
            fmt: IntFmt::U32Be,
            expected: Some(100),
            value: Value::Literal(99999),
            revert: Revert::Restore,
        },
        Op::Checksum {
            algo: CheckAlgo::Sum16Be,
            start: 0,
            end: 8,
            store_at: 8,
            revert: Revert::Restore,
        },
    ]);
    let (patched, report, _) = apply(&script, &data).unwrap();
    assert!(report.ok);
    assert_eq!(u32::from_be_bytes(patched[4..8].try_into().unwrap()), 99999);
    let expect: u16 = patched[0..8].iter().map(|b| *b as u16).sum();
    assert_eq!(
        u16::from_be_bytes(patched[8..10].try_into().unwrap()),
        expect
    );
}

/// The code-cave shape: blobs must stay inside their region and disjoint.
#[test]
fn regions_bound_and_writes_stay_disjoint() {
    let data = vec![0u8; 0x400];
    let inside = script(vec![
        Op::BeginRegion {
            start: 0x100,
            end: 0x200,
        },
        Op::Write {
            offset: 0x100,
            expected: vec![0; 16],
            bytes: vec![1; 16],
            revert: Revert::Leave,
        },
        Op::EndRegion,
    ]);
    assert!(dry_run(&inside, &data).unwrap().ok);

    let escape = script(vec![
        Op::BeginRegion {
            start: 0x100,
            end: 0x200,
        },
        Op::Write {
            offset: 0x1F8,
            expected: vec![0; 16],
            bytes: vec![1; 16],
            revert: Revert::Leave,
        },
        Op::EndRegion,
    ]);
    assert!(!dry_run(&escape, &data).unwrap().ok);

    let overlap = script(vec![
        Op::Write {
            offset: 0x100,
            expected: vec![0; 16],
            bytes: vec![1; 16],
            revert: Revert::Leave,
        },
        Op::Write {
            offset: 0x108,
            expected: vec![0; 16],
            bytes: vec![2; 16],
            revert: Revert::Leave,
        },
    ]);
    assert!(!dry_run(&overlap, &data).unwrap().ok);
}

#[test]
fn overflowing_ranges_error_without_panicking() {
    let data = vec![0u8; 64];
    // offset + len overflows u64; even the error message must not panic.
    let over = script(vec![Op::Expect {
        offset: u64::MAX,
        bytes: vec![0; 8],
    }]);
    assert!(dry_run(&over, &data).is_err());
    let store = script(vec![Op::Checksum {
        algo: CheckAlgo::Sum16Be,
        start: 0,
        end: 8,
        store_at: u64::MAX,
        revert: Revert::Restore,
    }]);
    assert!(dry_run(&store, &data).is_err());
}

#[test]
fn checksum_store_inside_body_is_refused() {
    let data = vec![1u8; 64];
    let inner = script(vec![Op::Checksum {
        algo: CheckAlgo::Sum16Be,
        start: 0,
        end: 32,
        store_at: 16,
        revert: Revert::Restore,
    }]);
    let report = dry_run(&inner, &data).unwrap();
    assert!(!report.ok);
    assert!(apply(&inner, &data).is_err());
}

#[test]
fn non_ascii_hex_is_refused_without_panicking() {
    // "aéb" straddles byte 2 mid-char: byte-slicing it would panic.
    let raw = r#"{"schema":"slick-edit-script/v1","ops":[
        {"op":"expect","offset":0,"bytes":"aéb"}]}"#;
    assert!(Script::from_slice(raw.as_bytes()).is_err());
    let raw = r#"{"schema":"slick-edit-script/v1","ops":[
        {"op":"expect","offset":0,"bytes":"zz"}]}"#;
    assert!(Script::from_slice(raw.as_bytes()).is_err());
}

#[test]
fn u64_fields_saturate_past_i64_max() {
    assert_eq!(
        IntFmt::U64Le.decode(&u64::MAX.to_le_bytes()),
        Some(i64::MAX)
    );
    assert_eq!(
        IntFmt::U64Be.decode(&u64::MAX.to_be_bytes()),
        Some(i64::MAX)
    );
    assert_eq!(IntFmt::U64Le.decode(&42u64.to_le_bytes()), Some(42));
    assert_eq!(IntFmt::U32Le.decode(&[0u8; 100]), None);
    assert_eq!(IntFmt::U32Le.decode(&[0u8; 3]), None);
}

#[test]
fn source_gate_and_truncate() {
    let data = vec![7u8; 64];
    let sha = slick_patch::hash::of_bytes(&data);
    let gated = Script {
        schema: SCRIPT_SCHEMA.to_string(),
        target: None,
        source_sha256: Some("0".repeat(64)),
        ops: vec![],
    };
    assert!(apply(&gated, &data).is_err());
    let gated = Script {
        source_sha256: Some(sha),
        ..gated
    };
    let (same, report, _) = apply(&gated, &data).unwrap();
    assert!(report.ok);
    assert_eq!(same, data);

    let shrink = script(vec![Op::Truncate { len: 32 }]);
    let (short, _, revert) = apply(&shrink, &data).unwrap();
    assert_eq!(short.len(), 32);
    // Dropped bytes are unrecoverable, so a hand-written truncate records no
    // revert op; the empty revert script says exactly that.
    assert!(revert.ops.is_empty());

    let grow = script(vec![Op::Truncate { len: 128 }]);
    assert!(!dry_run(&grow, &data).unwrap().ok);
}
