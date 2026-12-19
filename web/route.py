#!/usr/bin/env python3
"""Plan a servable hdiff route: old dir + new dir -> manifest + diffs.

The output dir is one servable unit: manifest.json
(slick-hdiff-route/v2), one .hdiff per changed file (split into
--slice-mb parts for piecemeal download), plus slick-patch.js +
hpatch.wasm so a web client needs nothing else. Identical files are
omitted (the client keeps its bytes); deleted files list under
"deleted"; new files diff against an empty base, which hpatch applies
with an empty old buffer.

Diffs are single-compressed (-SD, HDIFFSF20): one zstd stream the
applier reads sequentially, which is what makes the streaming path
cheap. Default level 22 prioritizes transfer size over offline
generation time.

Usage:
  python web/route.py --old v1 --new v2 --out routes/v1-to-v2 \\
      --from v1 --to v2 [--level 22] [--slice-mb 32] [--clean]
"""
import argparse
import hashlib
import json
import os
import shutil
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Direct repository invocations use the built bindings in the pinned venv.
if __name__ == "__main__":
    repository_python = os.path.join(ROOT, ".venv", "Scripts" if os.name == "nt" else "bin",
                                     "python.exe" if os.name == "nt" else "python")
    if os.path.isfile(repository_python) and os.path.realpath(sys.prefix) != os.path.realpath(os.path.join(ROOT, ".venv")):
        os.execv(repository_python, [repository_python, __file__, *sys.argv[1:]])
SLICK_JS = os.path.join(ROOT, "web", "slick-patch.js")
HPATCH_WASM = os.path.join(ROOT, "dist", "hpatch.wasm")
NOTICE_FILES = ("LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES")


def sha_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def hdiff_version():
    return "HDiffPatch::hdiffz v5.1.3 (in-process slick-patch)"


def make_diff(old_path, new_path, diff_path, level):
    # Imports happen after CLI argument parsing so --help needs no bindings.
    from slick_patch import make_hdiff
    with open(new_path, "rb") as f:
        target = f.read()
    reference = b""
    if old_path:
        with open(old_path, "rb") as f:
            reference = f.read()
    diff = make_hdiff(reference, target, level)
    with open(diff_path, "wb") as f:
        f.write(diff)


def to_locator(rel):
    # Manifest names are URL-style locators on every host OS.
    return rel.replace(os.sep, "/")


def split_diff(diff_p, diff_rel, slice_bytes):
    """Split a diff into parts; hash each part in the same read pass.

    Returns (parts, total): parts is [{name, bytes, sha256}], always at
    least one entry (slice off, or a diff smaller than one slice).
    """
    size = os.path.getsize(diff_p)
    if not slice_bytes or size <= slice_bytes:
        # Single part keeps the diff's own name (no .partNNNN suffix).
        with open(diff_p, "rb") as f:
            data = f.read()
        return ([{"name": diff_rel, "bytes": len(data),
                  "sha256": hashlib.sha256(data).hexdigest()}], len(data))
    parts, total, index = [], 0, 0
    with open(diff_p, "rb") as f:
        while True:
            data = f.read(slice_bytes)
            if not data:
                break
            part_rel = f"{diff_rel}.part{index:04d}"
            part_p = f"{diff_p}.part{index:04d}"
            with open(part_p, "wb") as g:
                g.write(data)
            parts.append({"name": part_rel, "bytes": len(data),
                          "sha256": hashlib.sha256(data).hexdigest()})
            total += len(data)
            index += 1
    os.remove(diff_p)  # only the parts ship
    return parts, total


def main():
    ap = argparse.ArgumentParser(description="Plan a servable hdiff route.")
    ap.add_argument("--old", required=True, help="old tree root")
    ap.add_argument("--new", required=True, help="new tree root")
    ap.add_argument("--out", required=True, help="output route dir")
    ap.add_argument("--from", dest="frm", required=True, help="from label")
    ap.add_argument("--to", required=True, help="to label")
    ap.add_argument("--level", type=int, default=22, choices=range(1, 23),
                    help="zstd level 1-22, recorded in the manifest "
                         "(default 22: offline cost, ship size)")
    ap.add_argument("--slice-mb", type=float, default=32,
                    help="split diffs into parts of this many MB "
                         "(default 32; 0 disables slicing)")
    ap.add_argument("--clean", action="store_true",
                    help="wipe --out first so stale diffs cannot survive")
    args = ap.parse_args()
    if args.slice_mb < 0:
        sys.exit("--slice-mb must be >= 0")
    slice_bytes = int(args.slice_mb * 1024 * 1024)
    for flag, path in (("--old", args.old), ("--new", args.new)):
        if not os.path.isdir(path):
            sys.exit(f"{flag} is not a directory: {path}")
    try:
        from slick_patch import make_hdiff  # noqa: F401
    except ImportError:
        sys.exit("missing slick_patch HDiff bindings: run maturin develop --release in .venv")
    for what, path, build in (
            ("slick-patch.js", SLICK_JS, "it ships with the repo"),
            ("hpatch.wasm", HPATCH_WASM, "run web/hpatch/build.sh first"),
            *((name, os.path.join(ROOT, name), "it ships with the repo")
              for name in NOTICE_FILES)):
        if not os.path.exists(path):
            sys.exit(f"missing {what} at {path}: {build}")
    if args.clean and os.path.exists(args.out):
        shutil.rmtree(args.out)
    if os.path.exists(args.out) and os.listdir(args.out):
        sys.exit(f"refusing to plan into non-empty {args.out} "
                 "(pass --clean to wipe it first)")

    new_files = {}
    for base, _, names in os.walk(args.new):
        for n in names:
            full = os.path.join(base, n)
            new_files[os.path.relpath(full, args.new)] = full
    old_files = {}
    for base, _, names in os.walk(args.old):
        for n in names:
            full = os.path.join(base, n)
            old_files[os.path.relpath(full, args.old)] = full

    os.makedirs(args.out, exist_ok=True)
    files, deleted, diff_bytes = [], [], 0
    for rel in sorted(new_files):
        new_p, old_p = new_files[rel], old_files.get(rel)
        # One hash per file: the compare and the manifest share it.
        new_sha = sha_file(new_p)
        old_sha = sha_file(old_p) if old_p is not None else None
        if old_sha is not None and old_sha == new_sha:
            continue  # identical: the client keeps its bytes
        loc = to_locator(rel)
        diff_rel = loc + ".hdiff"
        diff_p = os.path.join(args.out, diff_rel)
        parent = os.path.dirname(diff_p)
        if parent:
            os.makedirs(parent, exist_ok=True)
        make_diff(old_p, new_p, diff_p, args.level)
        parts, total = split_diff(diff_p, diff_rel, slice_bytes)
        entry = {"path": loc,
                 "from_sha256": old_sha,
                 "from_bytes": os.path.getsize(old_p) if old_p else 0,
                 "to_sha256": new_sha,
                 "output_bytes": os.path.getsize(new_p),
                 "parts": parts}
        files.append(entry)
        diff_bytes += total
        extra = f" in {len(parts)} parts" if len(parts) > 1 else ""
        print(f"  {loc}: {total:,} bytes{extra}", flush=True)
    for rel in sorted(old_files):
        if rel not in new_files:
            deleted.append(to_locator(rel))
    manifest = {"schema": "slick-hdiff-route/v2", "from": args.frm,
                "to": args.to, "format": "hdiff-sd", "level": args.level,
                "hdiff": hdiff_version(), "files": files,
                "deleted": deleted,
                "client": {"slick-patch.js": sha_file(SLICK_JS),
                           "hpatch.wasm": sha_file(HPATCH_WASM)}}
    with open(os.path.join(args.out, "manifest.json"), "w") as f:
        json.dump(manifest, f, indent=1)
    shutil.copy(SLICK_JS, args.out)
    shutil.copy(HPATCH_WASM, args.out)
    for name in NOTICE_FILES:
        shutil.copy(os.path.join(ROOT, name), args.out)
    print(f"route {args.frm}->{args.to}: {len(files)} diffs, "
          f"{len(deleted)} deleted, {diff_bytes:,} patch bytes in {args.out}")


if __name__ == "__main__":
    main()
