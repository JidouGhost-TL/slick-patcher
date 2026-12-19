# Standardized benchmark

One script, one methodology, release builds only. Every number it prints
also lands in the run's `results.json` so benchmark figures are always
reproducible and persisted.

```bash
# Full standard run (default cases, release build first):
.venv/bin/python bench/bench.py

# Quick subset (synthetic + external pair if configured):
.venv/bin/python bench/bench.py --quick

# Include slow level-20 churn case (when SLICK_BENCH_CHURN_* are set):
.venv/bin/python bench/bench.py --full

# 5 decode reps, custom cases:
.venv/bin/python bench/bench.py --reps 5 --cases synthetic,pair
```

Results land in `bench/results/<utc-stamp>/` (`results.json` + `SUMMARY.md`,
never overwritten). External corpora must be supplied explicitly via
`SLICK_BENCH_*` environment variables (see the module docstring in
`bench/bench.py`); missing corpora skip their case with a recorded reason,
and the generated `synthetic` case always runs so the harness self-validates
anywhere.
