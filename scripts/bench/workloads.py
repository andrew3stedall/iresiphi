#!/usr/bin/env python3
"""Time whole bundle runs of builds of `examples/workload.rs`, one run at a time.

    python3 scripts/bench/workloads.py prepare DIR
    python3 scripts/bench/workloads.py run DIR LABEL=WORKLOAD_BINARY... [--runs N] [--only NAME...] [--cpus LIST] [--pause SECONDS]

`prepare` writes the fixtures once: the 100k invoice review at its default
policy, the customer/month workload at its defaults, and a 400k invoice review
with raised row and byte limits. `run` rotates through the binaries (base, A,
B, ..., base, A, ...) for each fixture, so load drifts on the machine fall on
every build alike. `--only` also selects the extra shapes in EXTRA (full
evidence, small batches, spilled targets, one dominant source), and `--cpus`
pins every run to those CPUs with taskset. Each run records `run_bundle` wall time, the child's user
and system CPU time and its peak RSS, and checks the run's status. Every build must
write the same files, apart from the timings and memory figures in the manifest.
`--pause` is the rest before each run, 5 seconds unless given, so that a machine
warmed by one run does not slow the next. Results go to DIR/results.json and a
median and spread table is printed.
"""
import hashlib
import json
import os
import resource
import shutil
import statistics
import subprocess
import sys
import time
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
# Shapes that stress one path each; run with --only.
EXTRA = {
    "invoice-100k-full": (["--lines", "100000", "--evidence", "full", "--byte-limit", str(1 << 30)], {},
                          "succeeded_with_unresolved"),
    "invoice-100k-batch256": (["--lines", "100000"], {"batch_rows": 256}, "succeeded_with_unresolved"),
    "customer-month-spilled": (["--workload", "customer-month"], {"target_bytes": 1 << 20}, "succeeded"),
    "customer-month-dominant": (["--workload", "customer-month", "--customers", "2000", "--transactions", "800000"],
                                {"target_bytes": 1 << 20, "retained_bytes": 2 << 30}, "succeeded"),
}


def prepare(root):
    root.mkdir(parents=True, exist_ok=True)
    for name, (args, limits, _) in {**FIXTURES, **EXTRA}.items():
        target = root / name
        if target.exists():
            continue
        subprocess.run([sys.executable, str(REPO / "scripts" / "generate_fixture.py"), str(target), *args],
                       check=True, stdout=subprocess.DEVNULL)
        policy = json.loads((target / "policy.json").read_text())
        policy["limits"].update(limits)
        (target / "policy.json").write_text(json.dumps(policy))


# Manifest entries that differ between two runs of one build, as in
# tests/support/generated.rs.
VOLATILE = {"run_id", "bundle", "cleanup", "elapsed_ms", "peak_rss", "phases_us", "timings_ms",
            "engine_peak_reservation", "admission"}


def stable(value):
    if isinstance(value, dict):
        return {k: stable(v) for k, v in value.items() if k not in VOLATILE and not k.endswith("_us")}
    return [stable(v) for v in value] if isinstance(value, list) else value


def digests(bundle):
    """SHA-256 of each file of a bundle, the manifest without its volatile entries."""
    found = {}
    for path in sorted(p for p in bundle.rglob("*") if p.is_file()):
        if path.name == "manifest.json":
            text = json.dumps(stable(json.loads(path.read_text())), sort_keys=True)
            digest = hashlib.sha256(text.encode())
        else:
            with path.open("rb") as file:
                digest = hashlib.file_digest(file, "sha256")
        found[str(path.relative_to(bundle))] = digest.hexdigest()
    return found


def once(binary, fixture, cpus):
    bundle = fixture / "bundle"
    shutil.rmtree(bundle, ignore_errors=True)
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    pin = ["taskset", "-c", cpus] if cpus else []
    out = subprocess.run([*pin, binary, str(fixture / "recipe.iresiphi"), str(fixture / "bindings.json"),
                          str(fixture / "policy.json"), str(bundle)],
                         check=True, capture_output=True, text=True).stdout
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    files = digests(bundle)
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
        "files": files,
    }


def run(root, builds, runs, only, cpus, pause):
    results = {}
    chosen = {name: spec for name, spec in {**FIXTURES, **EXTRA}.items()
              if (name in only if only else name in FIXTURES)}
    for name, (_, _, status) in chosen.items():
        fixture = root / name
        written = None
        for _ in range(runs):
            for label, binary in builds:
                time.sleep(pause)
                sample = once(binary, fixture, cpus)
                assert sample["status"] == status, (name, label, sample)
                files = sample.pop("files")
                written = written or files
                assert files and files == written, (
                    name, label, [f for f in {**files, **written} if files.get(f) != written.get(f)])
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
    builds, runs, only, cpus, pause, rest = [], 5, [], None, 5.0, argv[2:]
    while rest:
        arg = rest.pop(0)
        if arg == "--runs":
            runs = int(rest.pop(0))
        elif arg == "--cpus":
            cpus = rest.pop(0)
        elif arg == "--pause":
            pause = float(rest.pop(0))
        elif arg == "--only":
            while rest and not rest[0].startswith("--"):
                only.append(rest.pop(0))
        else:
            label, _, binary = arg.partition("=")
            builds.append((label, os.path.abspath(binary)))
    run(root, builds, runs, only, cpus, pause)


if __name__ == "__main__":
    main(sys.argv[1:])
