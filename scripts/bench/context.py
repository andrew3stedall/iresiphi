#!/usr/bin/env python3
"""Time the check that a context measure has one value in its group, for one or more builds.

    python3 scripts/bench/context.py LABEL=BINARY... [--values N] [--runs N]

Each BINARY is a build of `examples/run.rs` (`cargo build --release --example run`). The
script writes N lines (16,000 unless given) in one group, each with its own customer and
budget, to a temporary directory. It then times two runs of the binary:

- count: `count_non_null(budget)`, which has no check;
- context: `max(budget)` with `context`, which fails with the number of different values.

The builds take turns. The best of the runs (5 unless given) is printed in seconds. A time
is that of the whole process, so the check takes less than all of `context`. The difference
from `count` is only an estimate, because the run that fails does not write its result.
"""
import argparse
import json
import subprocess
import sys
import tempfile
import time
from pathlib import Path

MEASURES = {"count": {"function": "count_non_null"}, "context": {"function": "max", "context": True}}


def write_inputs(root, values):
    with (root / "lines.csv").open("w") as file:
        print("id,customer", *(f"L{i},C{i}" for i in range(values)), sep="\n", file=file)
    with (root / "customers.csv").open("w") as file:
        print("id,budget", *(f"C{i},{i}.25" for i in range(values)), sep="\n", file=file)

    def source(name, **kinds):
        fields = {field: {"path": field, "data_type": {"kind": kind}} for field, kind in kinds.items()}
        return {"id": name, "identity": ["id"], "grain": ["id"], "projection": {"fields": fields}}

    for name, measure in MEASURES.items():
        budget = {"op": "field", "source": "customers", "field": "budget", "path": ["customer"]}
        (root / f"{name}.json").write_text(json.dumps({
            "format_version": "0.1", "name": "context",
            "sources": [source("lines", id="string", customer="string"),
                        source("customers", id="string", budget="decimal")],
            "relationships": [{"id": "customer", "from": "lines", "to": "customers", "from_keys": ["customer"],
                               "to_keys": ["id"], "cardinality": "many_to_one"}],
            "outputs": [{"id": "o", "anchor": "lines", "columns": [], "group_by": [],
                         "aggregates": [{"name": "budget", "expr": budget, **measure}]}]}))
    (root / "bindings.json").write_text(json.dumps({
        name: {"path": str(root / f"{name}.csv"), "adapter": "csv"} for name in ("lines", "customers")}))
    policy = {"allowed_read_roots": [str(root)], "allowed_output_roots": [str(root)]}
    (root / "policy.json").write_text(json.dumps(policy))


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("builds", nargs="+", metavar="LABEL=BINARY")
    parser.add_argument("--values", type=int, default=16_000)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    builds = [build.split("=", 1) for build in args.builds]
    best = {}
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        write_inputs(root, args.values)
        for turn in range(args.runs):
            for label, binary in builds:
                for name in MEASURES:
                    work = root / f"work-{turn}-{label}-{name}"
                    started = time.perf_counter()
                    done = subprocess.run([binary, root / f"{name}.json", root / "bindings.json",
                                           root / "policy.json", work], capture_output=True, text=True)
                    seconds = time.perf_counter() - started
                    expected = f"found {args.values} different values" if name == "context" else None
                    if (expected not in done.stderr) if expected else done.returncode:
                        sys.exit(f"{label}, {name}: {done.stdout}{done.stderr}")
                    best[label, name] = min(seconds, best.get((label, name), seconds))
    print("| Build | count | context | difference |")
    print("| --- | ---: | ---: | ---: |")
    for label, _ in builds:
        count, context = best[label, "count"], best[label, "context"]
        print(f"| {label} | {count:.3f} | {context:.3f} | {context - count:.3f} |")


if __name__ == "__main__":
    main()
