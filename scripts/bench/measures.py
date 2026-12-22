#!/usr/bin/env python3
"""Time grouped outputs with more and more measures, for one or more built packages.

    python3 scripts/bench/measures.py LABEL=PYTHON... [--runs N]

Each PYTHON is an interpreter that has a build of the package installed. The script
writes a file of 200,000 lines in 100 groups, with 8 decimal fields, to a temporary
directory. It then times three outputs of it, with k = 1, 4 and 8:

- detail: k columns `a_i * 2`;
- source: k measures `sum(a_i * 2)`;
- columns: k columns `c_i = a_i * 2` and k measures `sum(c_i)` where `0 < c_i`.

The interpreters take turns, so that load on the machine falls on each alike. A time is
that of `rsp.run` with the result in memory. The best of N runs (3 unless given) is
printed in seconds. Every interpreter must give the same rows.
"""
import argparse
import hashlib
import json
import subprocess
import sys
import tempfile
import time
from pathlib import Path

LINES, GROUPS, FIELDS = 200_000, 100, 8
COUNTS = (1, 4, 8)
SHAPES = ("detail", "source", "columns")


def write_lines(path):
    with path.open("w") as file:
        print("id,g", *(f"a{i}" for i in range(FIELDS)), sep=",", file=file)
        for line in range(LINES):
            amounts = (f"{(line * (i + 7)) % 9973}.{(line + i) % 100:02}" for i in range(FIELDS))
            print(line, f"g{line % GROUPS}", *amounts, sep=",", file=file)


def document(shape, k):
    def field(source, name):
        return {"op": "field", "source": source, "field": name}

    def decimal(value):
        return {"op": "literal", "value": {"kind": "decimal", "value": value}}

    def twice(i):
        return {"op": "multiply", "left": field("lines", f"a{i}"), "right": decimal("2")}

    kinds = {"id": "string", "g": "string", **{f"a{i}": "decimal" for i in range(FIELDS)}}
    fields = {name: {"path": name, "data_type": {"kind": kind}} for name, kind in kinds.items()}
    columns = [{"name": "g", "expr": field("lines", "g")}]
    if shape != "source":
        columns += [{"name": f"c{i}", "expr": twice(i)} for i in range(k)]
    output = {"id": "o", "anchor": "lines", "columns": columns}
    if shape != "detail":
        output["group_by"] = ["g"]
        output["aggregates"] = [{"name": f"m{i}", "function": "sum", "expr": twice(i)} for i in range(k)]
    if shape == "columns":
        for i, measure in enumerate(output["aggregates"]):
            own = field("o", f"c{i}")
            measure.update(expr=own, filter={"op": "less", "left": decimal("0"), "right": own})
    return {"format_version": "0.1", "name": "measures", "relationships": [], "features": [],
            "sources": [{"id": "lines", "identity": ["id"], "grain": ["id"], "projection": {"fields": fields}}],
            "outputs": [output]}


def measure(path):
    """Time each shape once, in this interpreter. The rows are read after the clock stops."""
    import iresiphi as rsp
    policy = rsp.policy(limits={"anchor_rows": 1_000_000, "retained_bytes": 2 << 30, "output_bytes": 2 << 30})
    for shape in SHAPES:
        for k in COUNTS:
            recipe = rsp.Recipe.from_json(json.dumps(document(shape, k)))
            started = time.perf_counter()
            with rsp.run(recipe, {"lines": rsp.csv(path)}, policy) as result:
                seconds = time.perf_counter() - started
                digest = hashlib.sha256()
                for row in result.rows("o"):
                    digest.update(repr(row).encode())
            print(json.dumps([shape, k, seconds, digest.hexdigest()]), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("builds", nargs="+", metavar="LABEL=PYTHON")
    parser.add_argument("--runs", type=int, default=3)
    args = parser.parse_args()
    builds = [build.split("=", 1) for build in args.builds]
    best, rows = {}, {}
    with tempfile.TemporaryDirectory() as root:
        path = Path(root) / "lines.csv"
        write_lines(path)
        for _ in range(args.runs):
            for label, python in builds:
                out = subprocess.run([python, __file__, "--measure", str(path)],
                                     check=True, stdout=subprocess.PIPE, text=True).stdout
                for shape, k, seconds, digest in map(json.loads, out.splitlines()):
                    if rows.setdefault((shape, k), digest) != digest:
                        sys.exit(f"{label} gives other rows for {shape}, k = {k}")
                    key = label, shape, k
                    best[key] = min(seconds, best.get(key, seconds))
    print("| Build | Output |", *(f"k = {k} |" for k in COUNTS))
    print("| --- | --- |", *("---: |" for _ in COUNTS))
    for label, _ in builds:
        for shape in SHAPES:
            print(f"| {label} | {shape} |", *(f"{best[label, shape, k]:.2f} |" for k in COUNTS))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--measure"]:
        measure(sys.argv[2])
    else:
        main()
