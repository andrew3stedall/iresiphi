#!/usr/bin/env python3
"""Time whole bundle runs of builds of `examples/workload.rs`, one run at a time.

    python3 scripts/bench/workloads.py prepare DIR
    python3 scripts/bench/workloads.py run DIR LABEL=WORKLOAD_BINARY... [--runs N] [--only NAME...]

`prepare` writes the fixtures once: the 100k invoice review at its default
policy, the customer/month workload at its defaults, and a 400k invoice review
with raised row and byte limits. `run` rotates through the binaries (base, A,
B, ..., base, A, ...) for each fixture, so load drifts on the machine fall on
every build alike. Each run records `run_bundle` wall time, the child's user
and system CPU time and its peak RSS, and checks the run's status. Results go
to DIR/results.json and a median and spread table is printed.
"""
import json
import os
import resource
import shutil
import statistics
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
RAISED = {
    "anchor_rows": 1_000_000,
    "lookup_rows": 1_000_000,
    "component_rows": 4_000_000,
    "worksheet_cells": 10_000_000,
    "candidate_pairs": 10_000_000,
    "output_bytes": 2 << 30,
    "retained_bytes": 2 << 30,
}
FIXTURES = {
    "invoice-100k": (["--lines", "100000"], {}, "succeeded_with_unresolved"),
    "customer-month": (["--workload", "customer-month"], {}, "succeeded"),
    "invoice-400k": (["--lines", "400000"], RAISED, "succeeded_with_unresolved"),
}


def prepare(root):
    root.mkdir(parents=True, exist_ok=True)
    for name, (args, limits, _) in FIXTURES.items():
        target = root / name
        if target.exists():
            continue
        subprocess.run([sys.executable, str(REPO / "scripts" / "generate_fixture.py"), str(target), *args],
                       check=True, stdout=subprocess.DEVNULL)
        policy = json.loads((target / "policy.json").read_text())
        policy["limits"].update(limits)
        (target / "policy.json").write_text(json.dumps(policy))


def once(binary, fixture):
    bundle = fixture / "bundle"
    shutil.rmtree(bundle, ignore_errors=True)
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    out = subprocess.run([binary, str(fixture / "recipe.iresiphi"), str(fixture / "bindings.json"),
                          str(fixture / "policy.json"), str(bundle)],
                         check=True, capture_output=True, text=True).stdout
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    shutil.rmtree(bundle, ignore_errors=True)
    report = json.loads(out)
    return {
        "status": report["status"],
        "wall_ms": report["run_bundle_wall_us"] / 1000,
        "user_ms": (after.ru_utime - before.ru_utime) * 1000,
        "sys_ms": (after.ru_stime - before.ru_stime) * 1000,
        "peak_rss_mib": report["peak_rss_after_delivery_bytes"] / 2**20,
        "resolved": report["manifest"]["resolved_rows"],
        "unresolved": report["manifest"]["unresolved_rows"],
    }


def run(root, builds, runs, only):
    results = {}
    for name, (_, _, status) in FIXTURES.items():
        if only and name not in only:
            continue
        fixture = root / name
        for _ in range(runs):
            for label, binary in builds:
                sample = once(binary, fixture)
                assert sample["status"] == status, (name, label, sample)
                results.setdefault(name, {}).setdefault(label, []).append(sample)
                print(f"{name} {label} {sample['wall_ms']:.0f} ms wall, "
                      f"{sample['user_ms']:.0f} ms user, {sample['peak_rss_mib']:.0f} MiB", flush=True)
        rows = {(s["resolved"], s["unresolved"]) for samples in results[name].values() for s in samples}
        assert len(rows) == 1, (name, rows)
    (root / "results.json").write_text(json.dumps(results, indent=1))
    for name, labels in results.items():
        base = statistics.median(s["wall_ms"] for s in next(iter(labels.values())))
        print(f"\n{name}\n| Build | Median wall | Spread | vs first | Median user | Peak RSS |")
        print("| --- | ---: | ---: | ---: | ---: | ---: |")
        for label, samples in labels.items():
            walls = [s["wall_ms"] for s in samples]
            median = statistics.median(walls)
            print(f"| {label} | {median:.0f} ms | {min(walls):.0f}-{max(walls):.0f} | "
                  f"{(median / base - 1) * 100:+.1f}% | "
                  f"{statistics.median(s['user_ms'] for s in samples):.0f} ms | "
                  f"{max(s['peak_rss_mib'] for s in samples):.0f} MiB |")


def main(argv):
    if len(argv) >= 2 and argv[0] == "prepare":
        prepare(Path(argv[1]))
        return
    if len(argv) < 3 or argv[0] != "run":
        sys.exit(__doc__)
    root = Path(argv[1])
    builds, runs, only, rest = [], 5, [], argv[2:]
    while rest:
        arg = rest.pop(0)
        if arg == "--runs":
            runs = int(rest.pop(0))
        elif arg == "--only":
            while rest and not rest[0].startswith("--"):
                only.append(rest.pop(0))
        else:
            label, _, binary = arg.partition("=")
            builds.append((label, os.path.abspath(binary)))
    run(root, builds, runs, only)


if __name__ == "__main__":
    main(sys.argv[1:])
