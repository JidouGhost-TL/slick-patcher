"""Bindings parity: the Python surface both generators will call into."""

import hashlib
import json

import pytest

from slick_patch import (
    apply_patch,
    make_patch,
    make_standalone,
    plan_files,
    reconstruct,
    sha256_file,
)


def test_make_apply_round_trip():
    reference = bytes(range(256)) * 4000
    target = bytearray(reference)
    target[100_000:101_000] = b"x" * 1000
    patch = make_patch(reference, bytes(target), 3)
    assert len(patch) < len(target) // 2
    assert apply_patch(reference, patch, len(target)) == bytes(target)


def test_silent_store_is_a_value_error():
    import os

    reference = os.urandom(50_000)
    target = os.urandom(50_000)
    with pytest.raises(ValueError, match="stored the input raw"):
        make_patch(reference, target, 3)
    # Standalone compression may store; applying it still works.
    frame = make_standalone(target, 3)
    assert apply_patch(b"", frame, len(target)) == target


def test_wrong_source_is_why_callers_hash_first():
    # The documented hazard: a delta applied to the wrong source either
    # errors (lengths diverge) or returns wrong bytes with success. The
    # library cannot tell; the caller must hash the reference beforehand.
    reference = bytes(range(256)) * 1000
    target = bytearray(reference)
    target[:100] = b"y" * 100
    patch = make_patch(reference, bytes(target), 1)
    try:
        out = apply_patch(b"z" * len(reference), patch, len(target))
    except ValueError:
        return
    assert bytes(out) != bytes(target)


def test_sha256_file_matches_hashlib(tmp_path):
    blob = tmp_path / "a.bin"
    blob.write_bytes(b"abc" * 10000)
    assert sha256_file(blob) == hashlib.sha256(blob.read_bytes()).hexdigest()


def test_plan_files_reconstructs(tmp_path):
    reference = bytes(range(256)) * 40_000  # ~10 MiB
    target = bytearray(reference)
    target[5_000_000:5_100_000] = bytes((i * 7) % 256 for i in range(100_000))
    ref_path = tmp_path / "ref.bin"
    new_path = tmp_path / "new.bin"
    ref_path.write_bytes(reference)
    new_path.write_bytes(bytes(target))

    planned = plan_files(ref_path, new_path, 512 << 20)
    assert planned is not None
    assert planned["within_budget"] is True
    segments = planned["segments"]
    assert [s["out_offset"] for s in segments] == sorted(s["out_offset"] for s in segments)

    rebuilt = bytearray()
    for segment in segments:
        window = reference[segment["ref_offset"]:segment["ref_offset"] + segment["ref_len"]]
        want = bytes(target[segment["out_offset"]:segment["out_offset"] + segment["out_len"]])
        patch = make_patch(window, want, 1)
        rebuilt += apply_patch(window, patch, len(want))
    assert bytes(rebuilt) == bytes(target)


def test_plan_files_segment_dicts_serialize_stably(tmp_path):
    # Rust HashMap order is per-process random; segment dicts must serialize
    # identically across interpreters, so plan twice in fresh processes.
    import subprocess
    import sys

    ref_path = tmp_path / "ref.bin"
    new_path = tmp_path / "new.bin"
    reference = bytes(range(256)) * 40_000
    target = bytearray(reference)
    target[5_000_000:5_100_000] = bytes((i * 7) % 256 for i in range(100_000))
    ref_path.write_bytes(reference)
    new_path.write_bytes(bytes(target))
    probe = (
        "import json; from slick_patch import plan_files; "
        f"print(json.dumps(plan_files({str(ref_path)!r}, {str(new_path)!r}, 512 << 20)))"
    )
    outs = [
        subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True, check=True).stdout
        for _ in range(2)
    ]
    assert outs[0] == outs[1]


def test_plan_files_returns_none_when_nothing_shared(tmp_path):
    import os

    ref_path = tmp_path / "ref.bin"
    new_path = tmp_path / "new.bin"
    ref_path.write_bytes(os.urandom(1 << 20))
    new_path.write_bytes(os.urandom(1 << 20))
    assert plan_files(ref_path, new_path, 512 << 20) is None


def _emit_set(tmp_path, reference: bytes, target: bytes):
    """Plan, emit patch blobs, and return a PatchFile entry + paths."""
    ref_path = tmp_path / "ref.bin"
    new_path = tmp_path / "new.bin"
    ref_path.write_bytes(reference)
    new_path.write_bytes(bytes(target))
    planned = plan_files(ref_path, new_path, 512 << 20)
    assert planned is not None
    patches_dir = tmp_path / "patches"
    patches_dir.mkdir()
    segments = []
    for index, window in enumerate(planned["segments"]):
        locator = f"seg.{index:04d}.zst"
        window_bytes = reference[window["ref_offset"]:window["ref_offset"] + window["ref_len"]]
        want = bytes(target[window["out_offset"]:window["out_offset"] + window["out_len"]])
        patch = make_patch(window_bytes, want, 1)
        (patches_dir / locator).write_bytes(patch)
        segments.append({
            "out_offset": window["out_offset"], "out_len": window["out_len"],
            "ref_offset": window["ref_offset"], "ref_len": window["ref_len"],
            "patch": locator, "patch_sha256": hashlib.sha256(patch).hexdigest(),
            "patch_bytes": len(patch),
            "out_sha256": hashlib.sha256(want).hexdigest(),
        })
    entry = {
        "path": "data/pack/a000.dat",
        "from_sha256": hashlib.sha256(reference).hexdigest(),
        "to_sha256": hashlib.sha256(bytes(target)).hexdigest(),
        "output_bytes": len(target),
        "peak_window_bytes": planned["peak_window_bytes"],
        "segments": segments,
    }
    return entry, ref_path, patches_dir


def test_reconstruct_rebuilds_and_proves(tmp_path):
    reference = bytes(range(256)) * 20_000  # ~5 MiB
    target = bytearray(reference)
    target[1_000_000:1_050_000] = bytes((i * 13) % 256 for i in range(50_000))
    entry, ref_path, patches_dir = _emit_set(tmp_path, reference, target)
    out_path = tmp_path / "out.bin"

    size, sha = reconstruct(ref_path, entry["from_sha256"], json.dumps(entry),
                            patches_dir, out_path)
    assert size == len(target)
    assert sha == entry["to_sha256"]
    assert out_path.read_bytes() == bytes(target)


def test_reconstruct_hashes_reference_when_not_given(tmp_path):
    reference = bytes(range(256)) * 20_000
    target = bytearray(reference)
    target[:1000] = b"q" * 1000
    entry, ref_path, patches_dir = _emit_set(tmp_path, reference, target)
    size, sha = reconstruct(ref_path, None, json.dumps(entry), patches_dir,
                            tmp_path / "out.bin")
    assert (size, sha) == (len(target), entry["to_sha256"])


def test_reconstruct_refuses_wrong_reference(tmp_path):
    reference = bytes(range(256)) * 20_000
    target = bytearray(reference)
    target[:1000] = b"q" * 1000
    entry, ref_path, patches_dir = _emit_set(tmp_path, reference, target)
    with pytest.raises(ValueError, match="patch source"):
        reconstruct(ref_path, "0" * 64, json.dumps(entry), patches_dir,
                    tmp_path / "out.bin")


def test_reconstruct_refuses_escaping_locator(tmp_path):
    reference = bytes(range(256)) * 20_000
    target = bytearray(reference)
    target[:1000] = b"q" * 1000
    entry, ref_path, patches_dir = _emit_set(tmp_path, reference, target)
    entry["segments"][0]["patch"] = "../escape.zst"
    with pytest.raises(ValueError, match="escapes its directory"):
        reconstruct(ref_path, entry["from_sha256"], json.dumps(entry),
                    patches_dir, tmp_path / "out.bin")


def test_plan_files_rejects_bad_arguments(tmp_path):
    ref_path = tmp_path / "ref.bin"
    new_path = tmp_path / "new.bin"
    ref_path.write_bytes(b"a" * 1000)
    new_path.write_bytes(b"a" * 999 + b"b")
    with pytest.raises(ValueError, match="tolerance"):
        plan_files(ref_path, new_path, 512 << 20, tolerance=float("nan"))
    with pytest.raises(ValueError, match="tolerance"):
        plan_files(ref_path, new_path, 512 << 20, tolerance=0.0)
    with pytest.raises(ValueError, match="level"):
        plan_files(ref_path, new_path, 512 << 20, level=99)
