"""Measure the release runner on raw invoice JSON (Linux, from the repo root)."""

import argparse
import csv
from decimal import Decimal
import hashlib
import json
import os
from pathlib import Path
import shutil
from statistics import median
import tempfile
import time


def run(root, work, label, executable):
    paths = {
        name: root / f"{name}.json"
        for name in ("invoices", "products", "store_states", "rate_card")
    }
    for name in ("sales_lines", "store_groups"):
        paths[name] = paths["invoices"]
        if label == "independent":
            paths[name] = work / f"{name}.json"
            shutil.copyfile(paths["invoices"], paths[name])
    bindings = {
        name: dict(path=str(path), adapter="json", settings={})
        for name, path in paths.items()
    }
    policy = dict(
        allowed_read_roots=[str(root), str(work)],
        allowed_output_roots=[str(work)],
        limits=dict(
            anchor_rows=500_000, candidate_pairs=3_000_000,
            retained_bytes=512_000_000, output_bytes=512_000_000,
        ),
        diagnostic_values=False,
    )
    for name, obj in [("bindings", bindings), ("policy", policy)]:
        (work / name).write_text(json.dumps(obj))
    args = [
        str(executable), "examples/nested_invoices.iresiphi",
        str(work / "bindings"), str(work / "policy"), str(work / "run"),
    ]
    start = time.monotonic()
    pid = os.posix_spawn(args[0], args, os.environ)
    _, status, usage = os.wait4(pid, 0)
    seconds = time.monotonic() - start
    if status:
        raise SystemExit(os.waitstatus_to_exitcode(status))
    bundle = work / "run/bundle-1"
    manifest = json.loads((bundle / "manifest.json").read_text())
    size = sum(p.stat().st_size for p in bundle.rglob("*") if p.is_file())
    print(label, round(seconds, 3),
          usage.ru_maxrss, size, manifest["bytes_read"], flush=True)
    hashes = {}
    for path in bundle.glob("*.csv"):
        with path.open("rb") as file:
            hashes[path.name] = hashlib.file_digest(file, "sha256").hexdigest()
        with path.open(newline="") as file:
            rows = csv.DictReader(file)
            for name in ("header_variance", "store_variance", "variance"):
                if name in rows.fieldnames:
                    print(name, "nonzero", sum(Decimal(r[name]) != 0 for r in rows), flush=True)
    checks = {name: manifest[name] for name in (
        "recipe_hash", "counts", "source_rows", "data_checks", "reconciliation",
        "totals", "resolved_rows", "unresolved_rows", "retained_result_bytes",
    )}
    return (hashes, checks), (seconds, usage.ru_maxrss, size)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("--pairs", type=int, default=3)
    parser.add_argument("--baseline", type=Path,
                        help="Compare a previous release executable using the same shared paths")
    args = parser.parse_args()
    if args.pairs < 1:
        parser.error("--pairs must be positive")
    current = Path("target/release/examples/run")
    cases = [("baseline", args.baseline) if args.baseline else ("independent", current),
             ("shared", current)]
    samples = {label: [] for label, _ in cases}
    previous = None
    for i in range(args.pairs):
        for label, executable in (cases if i % 2 == 0 else reversed(cases)):
            with tempfile.TemporaryDirectory() as directory:
                outcome, measurement = run(args.fixture.resolve(), Path(directory), label, executable)
                if previous is not None and outcome != previous:
                    raise SystemExit("CSV outputs or reconciliation metadata differ")
                previous = outcome
                samples[label].append(measurement)
    for label, runs in samples.items():
        seconds, rss, size = map(median, zip(*runs))
        print(f"{label} median {seconds:.3f} s, {rss / 1024:.1f} MiB RSS, {size:,} bytes")
