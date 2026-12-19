"""Edit-script parity: self-contained golden tests for all edit-script shapes.

Verifies word-triple patching, atomic refusal on mismatched state, string-table
append-and-repoint without shifting, and typed big-endian field writes with
two-section checksum repair, including exact revert round-trips.
"""
import json
import struct

import pytest

from slick_patch import edit_apply, edit_dry_run


def as_script(ops):
    return json.dumps({"schema": "slick-edit-script/v1", "ops": ops})


def _sum16be(buf, start, end):
    return sum(buf[start:end]) & 0xFFFF


def test_word_triples_apply_idempotently_and_revert():
    """Fixed-offset word triples apply byte-exactly, are idempotent, and revert."""
    triples = [
        (0x100, 0xB4000180, 0xB4000140),
        (0x104, 0xF9000913, 0xA9004D13),
        (0x108, 0xA9417BF3, 0xF9000913),
        (0x120, 0x52800020, 0x52800000),
        (0x140, 0xD65F03C0, 0xD503201F),
        (0x180, 0x14000010, 0x14000004),
    ]
    size = max(off for off, _, _ in triples) + 16
    data = bytearray(size)
    for off, orig, _ in triples:
        struct.pack_into("<I", data, off, orig)

    expected = bytearray(data)
    for off, orig, new in triples:
        assert struct.unpack_from("<I", expected, off)[0] == orig
        struct.pack_into("<I", expected, off, new)

    ops = [
        {
            "op": "write",
            "offset": off,
            "expected": struct.pack("<I", orig).hex(),
            "bytes": struct.pack("<I", new).hex(),
        }
        for off, orig, new in triples
    ]
    patched, report, revert = edit_apply(bytes(data), as_script(ops))
    assert bytes(patched) == bytes(expected)
    assert json.loads(report)["ok"] is True

    # Re-running is a no-op; revert restores the original bytes identically.
    rerun = json.loads(edit_dry_run(bytes(patched), as_script(ops)))
    assert rerun["ok"] is True
    assert all(op["state"] == "noop" for op in rerun["ops"])
    restored, _, _ = edit_apply(bytes(patched), revert)
    assert bytes(restored) == bytes(data)


def test_mixed_state_refuses_atomically():
    """A mismatched expected word refuses cleanly without partial writes."""
    off, orig, new = 0x100, 0xB4000180, 0xB4000140
    data = bytearray(off + 16)
    struct.pack_into("<I", data, off, 0xDEADBEEF)
    ops = [{
        "op": "write",
        "offset": off,
        "expected": struct.pack("<I", orig).hex(),
        "bytes": struct.pack("<I", new).hex(),
    }]
    report = json.loads(edit_dry_run(bytes(data), as_script(ops)))
    assert report["ok"] is False
    assert report["ops"][0]["state"] == "refused"
    with pytest.raises(ValueError, match="expected bytes not present"):
        edit_apply(bytes(data), as_script(ops))


def test_string_table_append_and_repoint():
    """Validate string by regex, append replacement at EOF, repoint table entry."""
    old = b"https://cdn.example/"
    new = b"https://mirror.example:8080/pack"
    sl_off, sd_off = 0x40, 0x80
    data = bytearray(0x100)
    struct.pack_into("<Ii", data, 0, 0xFAB11BAF, 29)
    struct.pack_into("<ii", data, 8, sl_off, 8)
    struct.pack_into("<ii", data, 16, sd_off, len(old))
    struct.pack_into("<Ii", data, sl_off, len(old), 0)
    data[sd_off:sd_off + len(old)] = old

    # Reference golden output: append new bytes at EOF, update (len, dataIndex).
    expected = bytearray(data)
    append_pos = len(expected)
    expected.extend(new)
    struct.pack_into("<Ii", expected, sl_off, len(new), append_pos - sd_off)

    ops = [
        {"op": "expect_pattern", "offset": sd_off, "len": len(old),
         "regex": r"https://\S+"},
        {"op": "append", "id": "url", "bytes": new.hex()},
        {"op": "write_int", "offset": sl_off, "fmt": "u32le",
         "expected": len(old), "value": {"literal": len(new)}},
        # `appendoffset` is the schema spelling of Value::AppendOffset.
        {"op": "write_int", "offset": sl_off + 4, "fmt": "i32le",
         "expected": 0,
         "value": {"appendoffset": {"id": "url", "minus": sd_off}}},
    ]
    patched, report, revert = edit_apply(bytes(data), as_script(ops))
    assert bytes(patched) == bytes(expected)
    assert json.loads(report)["ok"] is True

    restored, _, _ = edit_apply(bytes(patched), revert)
    assert bytes(restored) == bytes(data)


def test_typed_fields_and_two_section_checksum_repair():
    """Big-endian typed field write plus two-section sum16be checksum repair."""
    s1_end, s1_sum = 0x100, 0x100
    s2_beg, s2_end, s2_sum = 0x102, 0x200, 0x200
    field_off = 0x140
    total_size = 0x202

    data = bytearray(total_size)
    struct.pack_into(">I", data, 0, 0x0F)
    struct.pack_into(">I", data, s2_beg, 0x16)
    struct.pack_into(">i", data, field_off, 100)
    struct.pack_into(">H", data, s1_sum, _sum16be(data, 0, s1_end))
    struct.pack_into(">H", data, s2_sum, _sum16be(data, s2_beg, s2_end))

    expected = bytearray(data)
    struct.pack_into(">i", expected, field_off, 99999)
    struct.pack_into(">H", expected, s1_sum, _sum16be(expected, 0, s1_end))
    struct.pack_into(">H", expected, s2_sum, _sum16be(expected, s2_beg, s2_end))

    ops = [
        {"op": "write_int", "offset": field_off, "fmt": "i32be",
         "expected": 100, "value": {"literal": 99999}},
        {"op": "checksum", "algo": "sum16be", "start": 0,
         "end": s1_end, "store_at": s1_sum},
        {"op": "checksum", "algo": "sum16be", "start": s2_beg,
         "end": s2_end, "store_at": s2_sum},
    ]
    patched, report, revert = edit_apply(bytes(data), as_script(ops))
    assert bytes(patched) == bytes(expected)
    assert json.loads(report)["ok"] is True
    assert struct.unpack_from(">H", patched, s1_sum)[0] == _sum16be(patched, 0, s1_end)
    assert struct.unpack_from(">H", patched, s2_sum)[0] == _sum16be(patched, s2_beg, s2_end)

    restored, _, _ = edit_apply(bytes(patched), revert)
    assert bytes(restored) == bytes(data)
