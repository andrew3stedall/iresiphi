"""Measure the release runner on raw invoice JSON (Linux, from the repo root)."""

import argparse
import csv
from decimal import Decimal
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import time


def run(root, work, independent):
    paths = {
        name: root / f"{name}.json"
        for name in ("invoices", "products", "store_states", "rate_card")
    }
    for name in ("sales_lines", "store_groups"):
        paths[name] = paths["invoices"]
        if independent:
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
        "target/release/examples/run", "examples/nested_invoices.iresiphi",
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
    print("independent" if independent else "shared", round(seconds, 3),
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
    return hashes


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", type=Path)
    parser.add_argument("--pairs", type=int, default=3)
    args = parser.parse_args()
    previous = None
    for i in range(args.pairs):
        for independent in (i % 2 == 0, i % 2 != 0):
            with tempfile.TemporaryDirectory() as directory:
                hashes = run(args.fixture.resolve(), Path(directory), independent)
                if previous is not None and hashes != previous:
                    raise SystemExit("CSV outputs differ")
                previous = hashes
