#!/usr/bin/env python3
"""What each tool says about a delivery that does not fit, without anyone looking for it.

    python scripts/bench/tools/faults.py DIR

Uses the smallest files that compare.py wrote to DIR/raw, changes one thing in a copy, and
runs every tool on it. dbt also runs its tests, as `dbt build` does. Prints how each run
ended, and what the outputs then hold.
"""
import contextlib
import io
import json
import os
import shutil
import sys
from pathlib import Path

import duckdb

import compare
import job


def edit(path, change):
    document = json.loads(path.read_text())
    change(document)
    path.write_text(json.dumps(document))


def renamed(raw):
    def change(document):
        for element in document["elements"]:
            for match in element["explain"]:
                for line in match["stats"]:
                    line["pts"] = line.pop("points")
    for path in raw.glob("*/live/*.json"):
        edit(path, change)


def missing(raw):
    for path in raw.glob("*/bootstrap-static.json"):
        edit(path, lambda document: document["elements"].pop(0))


def repeated(raw):
    def change(document):
        document["elements"].append({**document["elements"][0], "web_name": "Someone else"})
    for path in raw.glob("*/bootstrap-static.json"):
        edit(path, change)


FAULTS = {"the field `points` renamed to `pts`": renamed, "player 1 missing from the players": missing,
          "player 1 twice in the players": repeated}


def main(root):
    os.environ.update(DBT_TARGET_PATH=str(root / "dbt" / "faults"), DBT_LOG_PATH=str(root / "dbt" / "faults"))
    for title, change in FAULTS.items():
        raw, out = root / "faults", root / "out" / "faults"
        shutil.rmtree(raw, ignore_errors=True)
        shutil.copytree(root / "raw" / "fpl-1", raw)
        change(raw)
        print(f"\n## {title}")
        for tool in compare.TOOLS:
            shutil.rmtree(out, ignore_errors=True)
            said, end = io.StringIO(), "succeeded"
            with contextlib.redirect_stdout(said), contextlib.redirect_stderr(said):
                try:
                    if tool == "dbt":
                        job.dbt("build", "fpl", raw, out, 4)
                    else:
                        job.runner(tool, "fpl", raw, 4, None)(out)
                except (Exception, SystemExit) as error:
                    end = f"failed: {str(error).splitlines()[0][:600] if tool != 'dbt' else 'exit 1'}"
            print(f"{tool}: {end}")
            for line in [l for l in said.getvalue().splitlines() if l.strip()][:12]:
                print(f"    {line[:200]}")
            for name in ("lines", "totals"):
                if not (out / "manifest.json").exists() and not (out / f"{name}.csv").exists():
                    print(f"    {name}: not written")
                    continue
                sql = compare.table(tool, out, name, compare.OUTPUTS["fpl"][name].split())
                rows, points, player = duckdb.execute(
                    f"SELECT count(*), sum(points)::BIGINT, count(*) FILTER (player IS NULL) FROM ({sql})").fetchone()
                status = ""
                if tool in ("iresiphi", "duckdb-report"):
                    status = f", {dict(duckdb.execute('SELECT _status, count(*) FROM (' + compare.table(tool, out, name, ['_status']) + ') GROUP BY 1').fetchall())}"
                print(f"    {name}: {rows} rows, {points} points, {player} without a name{status}")
            if (out / "manifest.json").exists():
                manifest = json.loads((out / "manifest.json").read_text())
                print(f"    manifest: {manifest['resolved_rows']} rows resolved, {manifest['unresolved_rows']} not")


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve())
