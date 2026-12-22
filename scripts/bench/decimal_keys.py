#!/usr/bin/env python3
"""Time matching records by decimal keys and by int64 keys, for one or more builds.

    python3 scripts/bench/decimal_keys.py LABEL=BINARY... [--records N] [--targets N] [--runs N]

Each BINARY is a build of `examples/run.rs` (`cargo build --release --example run`). The
script writes N records (1,000,000 unless given) that look in N target records (100,000
unless given), once with keys such as `17.50` read as decimals and once with keys such as
`17` read as int64. Every record finds one target.

The builds and the keys take turns. The table gives the time of the join phase, which is
`timings_ms.lookups` in the manifest: the best of the runs (5 unless given) and the median.
That phase indexes the target keys and looks up every record. It leaves out reading and
writing the files.
"""
import argparse
import json
import shutil
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

KEYS = {"int64": "", "decimal": ".50"}


def write_inputs(root, kind, ending, records, targets):
    # 7919 is prime, so neighbouring records look up targets that are far apart.
    with (root / "lines.csv").open("w") as file:
        print("id,key", *(f"{i},{i * 7919 % targets}{ending}" for i in range(records)), sep="\n", file=file)
    with (root / "targets.csv").open("w") as file:
        print("key,amount", *(f"{i}{ending},{i % 97}" for i in range(targets)), sep="\n", file=file)

    def source(name, identity, **kinds):
        fields = {field: {"path": field, "data_type": {"kind": kind}} for field, kind in kinds.items()}
        return {"id": name, "identity": [identity], "grain": [identity], "projection": {"fields": fields}}

    amount = {"op": "field", "source": "targets", "field": "amount", "path": ["target"]}
    (root / "recipe.json").write_text(json.dumps({
        "format_version": "0.1", "name": "keys",
        "sources": [source("lines", "id", id="int64", key=kind),
                    source("targets", "key", key=kind, amount="int64")],
        "relationships": [{"id": "target", "from": "lines", "to": "targets", "from_keys": ["key"],
                           "to_keys": ["key"], "cardinality": "many_to_one"}],
        "outputs": [{"id": "o", "anchor": "lines", "columns": [], "group_by": [],
                     "aggregates": [{"name": "found", "expr": amount, "function": "count_non_null"}]}]}))
    (root / "bindings.json").write_text(json.dumps({
        name: {"path": str(root / f"{name}.csv"), "adapter": "csv"} for name in ("lines", "targets")}))
    policy = {"allowed_read_roots": [str(root)], "allowed_output_roots": [str(root)]}
    (root / "policy.json").write_text(json.dumps(policy))


def join_ms(binary, root):
    work = root / "work"
    done = subprocess.run([binary, root / "recipe.json", root / "bindings.json", root / "policy.json", work],
                          capture_output=True, text=True)
    if done.returncode:
        sys.exit(f"{binary}: {done.stdout}{done.stderr}")
    manifest = json.loads((work / "bundle-1" / "manifest.json").read_text())
    if manifest["unresolved_rows"]:
        sys.exit(f"{binary}: {manifest['unresolved_rows']} unresolved rows")
    shutil.rmtree(work)
    return manifest["timings_ms"]["lookups"]


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("builds", nargs="+", metavar="LABEL=BINARY")
    parser.add_argument("--records", type=int, default=1_000_000)
    parser.add_argument("--targets", type=int, default=100_000)
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    builds = [build.split("=", 1) for build in args.builds]
    times = {}
    with tempfile.TemporaryDirectory() as directory:
        for kind, ending in KEYS.items():
            root = Path(directory) / kind
            root.mkdir()
            write_inputs(root, kind, ending, args.records, args.targets)
        for _ in range(args.runs):
            for label, binary in builds:
                for kind in KEYS:
                    times.setdefault((label, kind), []).append(join_ms(binary, Path(directory) / kind))
    print("| Build | int64, best | decimal, best | decimal / int64 | int64, median | decimal, median |")
    print("| --- | ---: | ---: | ---: | ---: | ---: |")
    for label, _ in builds:
        whole, decimal = times[label, "int64"], times[label, "decimal"]
        print(f"| {label} | {min(whole)} | {min(decimal)} | {min(decimal) / min(whole):.2f}"
              f" | {statistics.median(whole):g} | {statistics.median(decimal):g} |")


if __name__ == "__main__":
    main()
