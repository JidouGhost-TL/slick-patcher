#![cfg(feature = "native")]
use slick_patch::hdiff::{apply_hdiff, apply_hdiff_bounded, make_hdiff};

#[test]
fn round_trips_edits_additions_and_empty_output() {
    for (old, new) in [
        (
            b"a repeated phrase a repeated phrase".as_slice(),
            b"a repeated phrase a changed phrase".as_slice(),
        ),
        (b"".as_slice(), b"brand new file".as_slice()),
        (b"old file".as_slice(), b"".as_slice()),
        (b"".as_slice(), b"".as_slice()),
    ] {
        let patch = make_hdiff(old, new, 1).unwrap();
        assert!(patch.starts_with(b"HDIFFSF20"));
        assert_eq!(apply_hdiff(old, &patch, new.len()).unwrap(), new);
        assert!(apply_hdiff(old, &patch, new.len() + 1).is_err());
    }
}

#[test]
fn refuses_bad_data_and_limits() {
    let old = vec![12u8; 100_000];
    let mut new = old.clone();
    new[50_000] = 31;
    let patch = make_hdiff(&old, &new, 1).unwrap();
    assert!(make_hdiff(&old, &new, 0).is_err());
    assert!(make_hdiff(&old, &new, 23).is_err());
    assert!(apply_hdiff(&old[..100], &patch, new.len()).is_err());
    assert!(apply_hdiff_bounded(&old, &patch, new.len(), new.len() - 1, 1 << 20).is_err());
    assert!(apply_hdiff_bounded(&old, &patch, new.len(), new.len(), 0).is_err());
    for length in 0..patch.len() {
        assert!(
            apply_hdiff(&old, &patch[..length], new.len()).is_err(),
            "truncation {length}"
        );
    }
}

#[test]
fn interop_with_pinned_cli_both_directions() {
    use std::process::Command;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tools = root.join("third_party/hdiff");
    let dir = std::env::temp_dir().join(format!("slick-hdiff-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let old = vec![55u8; 200_000];
    let mut new = old.clone();
    new[44..50].copy_from_slice(b"edited");
    std::fs::write(dir.join("old"), &old).unwrap();
    std::fs::write(dir.join("new"), &new).unwrap();
    std::fs::write(dir.join("native.diff"), make_hdiff(&old, &new, 22).unwrap()).unwrap();
    assert!(Command::new(tools.join("hpatchz"))
        .args([dir.join("old"), dir.join("native.diff"), dir.join("out")])
        .status()
        .unwrap()
        .success());
    assert_eq!(std::fs::read(dir.join("out")).unwrap(), new);
    assert!(Command::new(tools.join("hdiffz"))
        .args(["-m", "-SD", "-c-zstd-22"])
        .args([dir.join("old"), dir.join("new"), dir.join("cli.diff")])
        .status()
        .unwrap()
        .success());
    assert_eq!(
        apply_hdiff(
            &old,
            &std::fs::read(dir.join("cli.diff")).unwrap(),
            new.len()
        )
        .unwrap(),
        new
    );
    std::fs::remove_dir_all(dir).unwrap();
}
