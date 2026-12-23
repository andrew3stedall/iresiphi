"""Run a SQL file over a directory of raw files and write each output as CSV."""
from pathlib import Path

import duckdb

OUTPUTS = {"fpl": ["lines", "games", "totals", "rolling"], "invoice": ["a_review", "b_review"]}


def run(workload, raw, out, threads, report=False):
    sql = Path(__file__).with_name(f"{workload}{'_report' if report else ''}.sql").read_text()
    out.mkdir()
    with duckdb.connect(config={"threads": threads}) as connection:
        if workload == "invoice":
            connection.execute("LOAD excel")
        connection.execute("SET VARIABLE raw = $1", [str(raw)])
        connection.execute(sql)
        for name in OUTPUTS[workload]:
            connection.table(name).write_csv(str(out / f"{name}.csv"))
