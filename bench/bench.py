#!/usr/bin/env python3
"""Standardized release benchmark: v1 vs hdiff, persisted artifacts.

Methodology (fixed — a number is only real if it is in results.json):
- Release bindings only. The harness builds them itself with
  `maturin develop --release` and records the proof (binding path, rustc,
  git rev) in every bundle. `--no-build` skips the build but marks the
  bundle UNVERIFIED rather than trusting the ambient install.
- hdiff comes from third_party (pinned; see third_party/VERSIONS). The
  harness builds it when the binaries are missing and records the
  version in every bundle.
- Size: plan each case at the same level, record bytes + plan wall
  time. v1 re-encodes per grid unit (same codec as the routes).
  Every case also measures the shipped route config (-m -SD
  -c-zstd-22) as hdiff_shipped, so the bench tracks what route.py
  emits, not just the same-level comparison.
- Speed: N decode reps (default 3), sha-verified every rep. All reps
  persist; reports use min and median. Reference hashing is timed
  separately as the IO floor.
- Level-20 churn cases are opt-in (`--full`); default is zstd-10.
  Missing external corpora skip their case with a reason.
- The synthetic case always runs: generated fixtures, no external data,
  so the harness self-validates on any machine.
- Output: a new timestamped dir per run (never overwrite) with
  results.json (schema 3) + SUMMARY.md.

External corpora must be configured explicitly via environment variables
(or `--pair-ref` / `--pair-tgt`):
  SLICK_BENCH_PAIR_REF / _TGT     single-file reference -> target pair
  SLICK_BENCH_ROUTE_DIR / _ZIP    v1 route manifest dir + source zip archive
  SLICK_BENCH_ROUTE_PREFIX        optional member prefix inside the zip archive
  SLICK_BENCH_CHURN_REF / _TGT    high-churn reference -> target pair
  SLICK_BENCH_HDIFFZ / _HPATCHZ   hdiff binaries (default: third_party)
  SLICK_BENCH_OUT                 results root (default: bench/results)
"""
import argparse
import hashlib
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import time
import zipfile
from datetime import datetime, timezone

SCHEMA = 3
GRID = 8 << 20
LEVEL = 10
# What route.py ships; every case measures it alongside the same-level
# comparison. Keep in sync with web/route.py (flags + default level).
SHIPPED_FLAGS = ["-m", "-SD", "-c-zstd-22"]

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "python"))
OUT_ROOT = os.environ.get("SLICK_BENCH_OUT", os.path.join(ROOT, "bench", "results"))
HDIFF_DIR = os.path.join(ROOT, "third_party", "hdiff")

CASES = ("synthetic", "pair", "route", "churn")


def env(name, default=None):
    val = os.environ.get(name)
    return val if val else default


def sh(args, cwd=ROOT):
    return subprocess.run(args, cwd=cwd, capture_output=True, text=True)


def hdiffz():
    return env("SLICK_BENCH_HDIFFZ", os.path.join(HDIFF_DIR, "hdiffz"))


def hpatchz():
    return env("SLICK_BENCH_HPATCHZ", os.path.join(HDIFF_DIR, "hpatchz"))


def ensure_hdiff():
    if os.path.exists(hdiffz()) and os.path.exists(hpatchz()):
        return
    r = sh(["bash", os.path.join(ROOT, "third_party", "build.sh")])
    if r.returncode != 0:
        raise SystemExit(f"hdiff build failed:\n{r.stderr[-2000:]}")


def hdiff_version():
    r = sh([hdiffz()])
    for line in r.stderr.splitlines() + r.stdout.splitlines():
        if "hdiffz" in line.lower():
            return line.strip()
    return "unknown"


def sha_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def cpu_model():
    try:
        with open("/proc/cpuinfo") as f:
            for line in f:
                if line.startswith("model name"):
                    return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def maturin_bin():
    venv_maturin = os.path.join(ROOT, ".venv", "bin", "maturin")
    return venv_maturin if os.path.exists(venv_maturin) else "maturin"


def provenance(built):
    git_rev = sh(["git", "rev-parse", "HEAD"]).stdout.strip()
    dirty = bool(sh(["git", "status", "--porcelain"]).stdout.strip())
    import slick_patch
    import glob
    pkgdir = os.path.dirname(os.path.abspath(slick_patch.__file__))
    natives = sorted(glob.glob(os.path.join(pkgdir, "*.so"))
                     + glob.glob(os.path.join(os.path.dirname(pkgdir), "*.so")))
    return {
        "schema": SCHEMA,
        "time_utc": datetime.now(timezone.utc).isoformat(),
        "git_rev": git_rev,
        "git_dirty": dirty,
        "rustc": sh(["rustc", "--version"]).stdout.strip(),
        "maturin": sh([maturin_bin(), "--version"]).stdout.strip(),
        "binding": os.path.abspath(slick_patch.__file__),
        "binding_native": natives[0] if natives else None,
        "hdiffz": hdiffz(),
        "hdiff_version": hdiff_version(),
        "built_by_harness": built,
        "verified_release": built,
        "nproc": os.cpu_count(),
        "cpu": cpu_model(),
        "machine": platform.platform(),
    }


def build_release(no_build):
    if no_build:
        return False
    r = sh([maturin_bin(), "develop", "--release", "-m",
            "crates/slick-patch-py/Cargo.toml"])
    if r.returncode != 0:
        raise SystemExit(f"release build failed:\n{r.stderr[-2000:]}")
    return True


def v1_regen(slick_patch, ref_bytes, tgt_bytes, level, blobs_dir):
    """Same-window v1 deltas per grid unit; returns (total, manifest)."""
    os.makedirs(blobs_dir, exist_ok=True)
    segments, total, at, i = [], 0, 0, 0
    from_sha = hashlib.sha256(ref_bytes).hexdigest()
    while at < len(tgt_bytes):
        seg = tgt_bytes[at:at + GRID]
        win = ref_bytes[at:at + GRID] if at < len(ref_bytes) else b""
        try:
            p = bytes(slick_patch.make_patch(bytes(win), bytes(seg), level))
            ro, rl = at, len(win)
        except ValueError:
            p = bytes(slick_patch.make_standalone(bytes(seg), level))
            ro, rl = 0, 0
        name = f"{i:05d}.zst"
        with open(os.path.join(blobs_dir, name), "wb") as f:
            f.write(p)
        segments.append({"out_offset": at, "out_len": len(seg),
                         "ref_offset": ro, "ref_len": rl, "patch": name,
                         "patch_sha256": hashlib.sha256(p).hexdigest(),
                         "patch_bytes": len(p)})
        total += len(p)
        at += GRID
        i += 1
    manifest = {"path": "", "from_sha256": from_sha,
                "to_sha256": hashlib.sha256(tgt_bytes).hexdigest(),
                "output_bytes": len(tgt_bytes),
                "peak_window_bytes": GRID, "segments": segments}
    return total, manifest


def time_decode(slick_patch, ref_path, tgt_path, manifest, blobs_dir,
                workdir, reps):
    """N verified v1 decode reps; returns dict with all reps + min + median."""
    want = sha_file(tgt_path)
    t0 = time.perf_counter()
    ref_sha = sha_file(ref_path)
    hash_s = time.perf_counter() - t0
    man_json = manifest if isinstance(manifest, str) else json.dumps(manifest)
    times = []
    for rep in range(reps):
        out = os.path.join(workdir, f"out-{rep}")
        t0 = time.perf_counter()
        _, got = slick_patch.reconstruct(ref_path, ref_sha, man_json,
                                         blobs_dir, out)
        times.append(time.perf_counter() - t0)
        check(got == want, f"v1 sha mismatch rep {rep}")
        os.remove(out)
    return {"reps": [round(t, 3) for t in times],
            "min_s": round(min(times), 3),
            "median_s": round(statistics.median(times), 3),
            "ref_hash_s": round(hash_s, 3)}


def gen_hdiff(ref_path, tgt_path, out_path, flags):
    if not os.path.exists(hdiffz()):
        raise SystemExit(f"no hdiffz at {hdiffz()} (bad SLICK_BENCH_HDIFFZ?)")
    t0 = time.perf_counter()
    subprocess.run([hdiffz()] + flags + [ref_path, tgt_path, out_path],
                   check=True, capture_output=True)
    return {"bytes": os.path.getsize(out_path),
            "gen_s": round(time.perf_counter() - t0, 1)}


def level_flags(level):
    return [f"-c-zstd-{level}"]


def hdiff_both(ref_p, tgt_p, out_p, shipped_p, level, workdir, reps):
    """Same-level hdiff plus the shipped route config, both decoded."""
    hz = gen_hdiff(ref_p, tgt_p, out_p, level_flags(level))
    hz["decode"] = time_hdiff(ref_p, tgt_p, out_p, workdir, reps)
    sh = gen_hdiff(ref_p, tgt_p, shipped_p, SHIPPED_FLAGS)
    sh["decode"] = time_hdiff(ref_p, tgt_p, shipped_p, workdir, reps)
    return hz, sh


def check(cond, message):
    if not cond:
        raise SystemExit(f"verification failed: {message}")


def time_hdiff(ref_path, tgt_path, diff_path, workdir, reps):
    if not os.path.exists(hpatchz()):
        return {"skipped": f"no hpatchz at {hpatchz()}"}
    want = sha_file(tgt_path)
    times = []
    for rep in range(reps):
        out = os.path.join(workdir, f"hout-{rep}")
        t0 = time.perf_counter()
        subprocess.run([hpatchz(), ref_path, diff_path, out],
                       check=True, capture_output=True)
        times.append(time.perf_counter() - t0)
        check(sha_file(out) == want, f"hdiff sha mismatch rep {rep}")
        os.remove(out)
    return {"reps": [round(t, 3) for t in times],
            "min_s": round(min(times), 3),
            "median_s": round(statistics.median(times), 3)}


def case_synthetic(slick_patch, workdir, reps):
    """Generated fixtures: 8 MiB synthetic binary pair with byte edits. Always runs."""
    rnd = __import__("random").Random(1234)
    base = bytearray(rnd.randbytes(8 << 20))
    base[0:4] = b"\x7fELF"
    ref = bytes(base)
    tgt = bytearray(base)
    for i in range(0, len(tgt), 4096):
        tgt[i] = (tgt[i] + 1) & 0xFF
    tgt = bytes(tgt)
    ref_p, tgt_p = os.path.join(workdir, "syn.ref"), os.path.join(workdir, "syn.tgt")
    with open(ref_p, "wb") as f:
        f.write(ref)
    with open(tgt_p, "wb") as f:
        f.write(tgt)
    t0 = time.perf_counter()
    v1_bytes, v1_man = v1_regen(slick_patch, ref, tgt, LEVEL,
                                os.path.join(workdir, "syn_v1"))
    v1_time = time.perf_counter() - t0
    hz, sh = hdiff_both(ref_p, tgt_p, os.path.join(workdir, "syn.hdiff"),
                        os.path.join(workdir, "syn.sh.hdiff"), LEVEL,
                        workdir, reps)
    return {"case": "synthetic", "out_bytes": len(tgt),
            "v1": {"total": v1_bytes, "plan_s": round(v1_time, 2),
                   "decode": time_decode(slick_patch, ref_p, tgt_p, v1_man,
                                         os.path.join(workdir, "syn_v1"),
                                         workdir, reps)},
            "hdiff_shipped": sh,
            "hdiff": hz}


def case_pair(slick_patch, workdir, reps, ref_override=None, tgt_override=None):
    ref_p = ref_override or env("SLICK_BENCH_PAIR_REF")
    tgt_p = tgt_override or env("SLICK_BENCH_PAIR_TGT")
    if not (ref_p and tgt_p and os.path.exists(ref_p) and os.path.exists(tgt_p)):
        return {"case": "pair", "skipped": "set SLICK_BENCH_PAIR_REF and SLICK_BENCH_PAIR_TGT"}
    with open(ref_p, "rb") as f:
        ref = f.read()
    with open(tgt_p, "rb") as f:
        tgt = f.read()
    t0 = time.perf_counter()
    v1_bytes, v1_man = v1_regen(slick_patch, ref, tgt, LEVEL,
                                os.path.join(workdir, "pair_v1"))
    v1_time = time.perf_counter() - t0
    hz, sh = hdiff_both(ref_p, tgt_p, os.path.join(workdir, "pair.hdiff"),
                        os.path.join(workdir, "pair.sh.hdiff"), LEVEL,
                        workdir, reps)
    return {"case": "pair", "out_bytes": len(tgt),
            "v1": {"total": v1_bytes, "plan_s": round(v1_time, 2),
                   "decode": time_decode(slick_patch, ref_p, tgt_p, v1_man,
                                         os.path.join(workdir, "pair_v1"),
                                         workdir, reps)},
            "hdiff_shipped": sh,
            "hdiff": hz}


def materialize_v1(slick_patch, route, member_src, file_entry):
    out = bytearray(file_entry["output_bytes"])
    for s in file_entry["segments"]:
        ref = member_src[s["ref_offset"]:s["ref_offset"] + s["ref_len"]]
        with open(os.path.join(route, s["patch"]), "rb") as f:
            p = f.read()
        check(len(p) == s["patch_bytes"], f"short blob {s['patch']}")
        check(hashlib.sha256(p).hexdigest() == s["patch_sha256"],
              f"corrupt blob {s['patch']}")
        dec = slick_patch.apply_patch(bytes(ref), p, s["out_len"])
        out[s["out_offset"]:s["out_offset"] + s["out_len"]] = dec
    return bytes(out)


def case_route(slick_patch, workdir, reps):
    route = env("SLICK_BENCH_ROUTE_DIR")
    zip_path = env("SLICK_BENCH_ROUTE_ZIP")
    prefix = env("SLICK_BENCH_ROUTE_PREFIX", "")
    if not (route and zip_path
            and os.path.exists(os.path.join(route, "manifest.json"))
            and os.path.exists(zip_path)):
        return {"case": "route", "skipped": "set SLICK_BENCH_ROUTE_DIR and SLICK_BENCH_ROUTE_ZIP"}
    with open(os.path.join(route, "manifest.json")) as f:
        manifest = json.load(f)
    try:
        route_manifest_bytes = os.path.getsize(os.path.join(route, "manifest.json"))
    except OSError:
        route_manifest_bytes = 0
    z = zipfile.ZipFile(zip_path)
    files = []
    try:
        for f in manifest["files"]:
            path = f["path"]
            v1_bytes = sum(s["patch_bytes"] for s in f["segments"])
            src = z.read(prefix + path)
            tgt = materialize_v1(slick_patch, route, src, f)
            f_old = os.path.join(workdir, "cur.old")
            f_new = os.path.join(workdir, "cur.new")
            with open(f_old, "wb") as fp:
                fp.write(src)
            with open(f_new, "wb") as fp:
                fp.write(tgt)
            t0 = time.perf_counter()
            rg_bytes, _ = v1_regen(slick_patch, src, tgt, LEVEL,
                                   os.path.join(workdir, "rg"))
            rg_time = time.perf_counter() - t0
            hz, sh = hdiff_both(f_old, f_new,
                                os.path.join(workdir, "cur.hdiff"),
                                os.path.join(workdir, "cur.sh.hdiff"),
                                LEVEL, workdir, reps)
            row = {"path": path, "out_bytes": f["output_bytes"],
                   "v1_route": v1_bytes, "v1_regen": rg_bytes,
                   "v1_regen_s": round(rg_time, 1),
                   "hdiff": hz, "hdiff_shipped": sh,
                   "v1_decode": time_decode(slick_patch, f_old, f_new, f,
                                            route, workdir, reps)}
            files.append(row)
            for p in (f_old, f_new, os.path.join(workdir, "cur.hdiff"),
                      os.path.join(workdir, "cur.sh.hdiff")):
                os.remove(p)
            shutil.rmtree(os.path.join(workdir, "rg"), ignore_errors=True)
            print(f"  route {path}: v1={v1_bytes:,} hdiff={hz['bytes']:,} "
                  f"shipped={sh['bytes']:,}", flush=True)
    finally:
        z.close()
    return {"case": "route", "route_manifest_bytes": route_manifest_bytes,
            "files": files,
            "v1_route_sum": sum(f["v1_route"] for f in files),
            "v1_regen_sum": sum(f["v1_regen"] for f in files),
            "hdiff_sum": sum(f["hdiff"]["bytes"] for f in files),
            "hdiff_shipped_sum": sum(f["hdiff_shipped"]["bytes"]
                                     for f in files)}


def case_churn(slick_patch, workdir, reps, full):
    ref_p = env("SLICK_BENCH_CHURN_REF")
    tgt_p = env("SLICK_BENCH_CHURN_TGT")
    if not (ref_p and tgt_p and os.path.exists(ref_p) and os.path.exists(tgt_p)):
        return {"case": "churn", "skipped": "set SLICK_BENCH_CHURN_REF and SLICK_BENCH_CHURN_TGT"}
    with open(ref_p, "rb") as f:
        ref = f.read()
    with open(tgt_p, "rb") as f:
        tgt = f.read()
    t0 = time.perf_counter()
    v1_bytes, v1_man = v1_regen(slick_patch, ref, tgt, LEVEL,
                                os.path.join(workdir, "churn_v1"))
    v1_time = time.perf_counter() - t0
    row = {"case": "churn",
           "out_bytes": os.path.getsize(tgt_p),
           "v1": {"total": v1_bytes, "plan_s": round(v1_time, 1),
                  "decode": time_decode(slick_patch, ref_p, tgt_p, v1_man,
                                        os.path.join(workdir, "churn_v1"),
                                        workdir, reps)}}
    hz, sh = hdiff_both(ref_p, tgt_p,
                        os.path.join(workdir, "churn.hdiff"),
                        os.path.join(workdir, "churn.sh.hdiff"),
                        LEVEL, workdir, reps)
    row["hdiff_z10"] = hz
    row["hdiff_shipped"] = sh
    if full:
        hz20 = gen_hdiff(ref_p, tgt_p, os.path.join(workdir, "churn20.hdiff"),
                         level_flags(20))
        hz20["decode"] = time_hdiff(ref_p, tgt_p,
                                    os.path.join(workdir, "churn20.hdiff"),
                                    workdir, reps)
        row["hdiff_z20"] = hz20
    return row


def render_summary(bundle):
    lines = ["# Benchmark results", ""]
    prov = bundle["provenance"]
    lines += [f"date: {prov['time_utc']}", f"git: {prov['git_rev'][:12]}"
              f"{' DIRTY' if prov['git_dirty'] else ''}",
              f"rustc: {prov['rustc']}",
              f"binding: {prov['binding']}",
              f"hdiff: {prov['hdiff_version']} ({prov['hdiffz']})",
              f"release: {'BUILT-BY-HARNESS' if prov['built_by_harness'] else 'UNVERIFIED — do not ship on these numbers'}",
              f"cpu: {prov['cpu']} x{prov['nproc']}", "",
              "## Size (bytes, smaller wins)", "",
              "| case | v1 | hdiff | h / v1 |",
              "|---|---|---|---|"]
    for c in bundle["cases"]:
        if "skipped" in c:
            lines.append(f"| {c['case']} | skipped | {c['skipped']} | |")
            continue
        if "error" in c:
            lines.append(f"| {c['case']} | error | {c['error']} | |")
            continue
        if c["case"] == "route":
            v1 = c["v1_route_sum"] + c["route_manifest_bytes"]
            hz = c["hdiff_sum"]
            lines.append(f"| route | {v1:,} | {hz:,} | {hz / v1:.4f} |")
            lines.append(f"| route regen | {c['v1_regen_sum']:,} | (same) | "
                         f"{hz / c['v1_regen_sum']:.4f} |")
            sh = c["hdiff_shipped_sum"]
            lines.append(f"| route shipped | {v1:,} | {sh:,} | {sh / v1:.4f} |")
        elif c["case"] == "churn":
            v1, hz = c["v1"]["total"], c["hdiff_z10"]["bytes"]
            lines.append(f"| churn | {v1:,} | {hz:,} | {hz / v1:.4f} |")
            if "hdiff_z20" in c:
                lines.append(f"| churn hdiff20 | — | "
                             f"{c['hdiff_z20']['bytes']:,} | |")
            sh = c["hdiff_shipped"]["bytes"]
            lines.append(f"| churn shipped | {v1:,} | {sh:,} | {sh / v1:.4f} |")
        else:
            v1, hz = c["v1"]["total"], c["hdiff"]["bytes"]
            lines.append(f"| {c['case']} | {v1:,} | {hz:,} | {hz / v1:.4f} |")
            sh = c["hdiff_shipped"]["bytes"]
            lines.append(f"| {c['case']} shipped | {v1:,} | {sh:,} | "
                         f"{sh / v1:.4f} |")
    lines += ["", "## Apply speed (seconds, min / median of reps)", "",
              "| case | v1 | hdiff | h / v1 |",
              "|---|---|---|---|"]
    for c in bundle["cases"]:
        if "skipped" in c or "error" in c or c["case"] == "route":
            continue
        if c["case"] == "churn":
            d1, dh = c["v1"]["decode"], c["hdiff_z10"]["decode"]
        else:
            d1, dh = c["v1"]["decode"], c["hdiff"]["decode"]
        if "skipped" in dh:
            lines.append(f"| {c['case']} | {d1['min_s']} / {d1['median_s']} | "
                         f"skipped | |")
            continue
        lines.append(f"| {c['case']} | {d1['min_s']} / {d1['median_s']} | "
                     f"{dh['min_s']} / {dh['median_s']} | "
                     f"{dh['min_s'] / d1['min_s']:.3f} |")
        ds = c["hdiff_shipped"]["decode"]
        if "skipped" not in ds:
            lines.append(f"| {c['case']} shipped | — | "
                         f"{ds['min_s']} / {ds['median_s']} | "
                         f"{ds['min_s'] / d1['min_s']:.3f} |")
    for c in bundle["cases"]:
        if c["case"] == "route" and "files" in c:
            d1min = sum(f["v1_decode"]["min_s"] for f in c["files"])
            d1med = sum(f["v1_decode"]["median_s"] for f in c["files"])
            dhmin = sum(f["hdiff"]["decode"].get("min_s", 0) for f in c["files"])
            dhmed = sum(f["hdiff"]["decode"].get("median_s", 0) for f in c["files"])
            lines.append(f"| route decode | {d1min:.2f} / {d1med:.2f} | "
                         f"{dhmin:.2f} / {dhmed:.2f} | {dhmin / d1min:.3f} |")
            dsmin = sum(f["hdiff_shipped"]["decode"].get("min_s", 0)
                        for f in c["files"])
            dsmed = sum(f["hdiff_shipped"]["decode"].get("median_s", 0)
                        for f in c["files"])
            lines.append(f"| route shipped | {d1min:.2f} / {d1med:.2f} | "
                         f"{dsmin:.2f} / {dsmed:.2f} | {dsmin / d1min:.3f} |")
    lines += ["", "## Plan (seconds)", "",
              "| case | v1 | hdiff | h / v1 |",
              "|---|---|---|---|"]

    def ratio(a, b):
        return a / b if b else float("inf")

    for c in bundle["cases"]:
        if "skipped" in c or "error" in c:
            continue
        if c["case"] == "route":
            t1 = sum(f["v1_regen_s"] for f in c["files"])
            t2 = sum(f["hdiff"]["gen_s"] for f in c["files"])
            lines.append(f"| route | {t1:.0f} | {t2:.0f} | {ratio(t2, t1):.1f} |")
            t3 = sum(f["hdiff_shipped"]["gen_s"] for f in c["files"])
            lines.append(f"| route shipped | {t1:.0f} | {t3:.0f} | "
                         f"{ratio(t3, t1):.1f} |")
        elif c["case"] == "churn":
            t1, t2 = c["v1"]["plan_s"], c["hdiff_z10"]["gen_s"]
            lines.append(f"| churn | {t1} | {t2} | {ratio(t2, t1):.1f} |")
            t3 = c["hdiff_shipped"]["gen_s"]
            lines.append(f"| churn shipped | {t1} | {t3} | "
                         f"{ratio(t3, t1):.1f} |")
        else:
            t1, t2 = c["v1"]["plan_s"], c["hdiff"]["gen_s"]
            lines.append(f"| {c['case']} | {t1} | {t2} | {ratio(t2, t1):.1f} |")
            t3 = c["hdiff_shipped"]["gen_s"]
            lines.append(f"| {c['case']} shipped | {t1} | {t3} | "
                         f"{ratio(t3, t1):.1f} |")
    lines += ["", "Full data: results.json.",
              "A number is only real if it is in results.json."]
    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser(description="Standardized release benchmark.")
    ap.add_argument("--cases", default=",".join(CASES),
                    help=f"comma list from {','.join(CASES)} (default: all)")
    ap.add_argument("--quick", action="store_true",
                    help="synthetic + pair only")
    ap.add_argument("--pair-ref", default=None,
                    help="reference file for the 'pair' case (overrides SLICK_BENCH_PAIR_REF)")
    ap.add_argument("--pair-tgt", default=None,
                    help="target file for the 'pair' case (overrides SLICK_BENCH_PAIR_TGT)")
    ap.add_argument("--reps", type=int, default=3)
    ap.add_argument("--full", action="store_true",
                    help="include level-20 churn case (slow)")
    ap.add_argument("--no-build", action="store_true",
                    help="skip the release build (marks bundle UNVERIFIED)")
    ap.add_argument("--outdir", default=None)
    args = ap.parse_args()
    if args.quick:
        want = ("synthetic", "pair")
    else:
        want = tuple(c.strip() for c in args.cases.split(",") if c.strip())
        unknown = [c for c in want if c not in CASES]
        if unknown:
            raise SystemExit(f"unknown cases: {unknown}")
    ensure_hdiff()
    built = build_release(args.no_build)
    import slick_patch
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    outdir = args.outdir or os.path.join(OUT_ROOT, stamp)
    workdir = os.path.join(outdir, "work")
    os.makedirs(workdir, exist_ok=True)
    bundle = {"provenance": provenance(built), "cases": []}
    runners = {
        "synthetic": case_synthetic,
        "pair": lambda sp, wd, rp: case_pair(sp, wd, rp, args.pair_ref, args.pair_tgt),
        "route": case_route,
        "churn": lambda sp, wd, rp: case_churn(sp, wd, rp, args.full),
    }
    for name in want:
        print(f"== {name} ==", flush=True)
        t0 = time.perf_counter()
        try:
            row = runners[name](slick_patch, workdir, args.reps)
        except Exception as e:
            row = {"case": name, "error": f"{type(e).__name__}: {e}"}
        row["wall_s"] = round(time.perf_counter() - t0, 1)
        bundle["cases"].append(row)
        with open(os.path.join(outdir, "results.json"), "w") as f:
            json.dump(bundle, f, indent=1)
        print(f"== {name} done in {row['wall_s']}s ==", flush=True)
    with open(os.path.join(outdir, "SUMMARY.md"), "w") as f:
        f.write(render_summary(bundle))
    shutil.rmtree(workdir, ignore_errors=True)
    print(f"results in {outdir}")
    if not built:
        print("WARNING: bundle UNVERIFIED (no harness release build)")


if __name__ == "__main__":
    main()
