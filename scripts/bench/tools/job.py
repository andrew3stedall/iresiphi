"""Run one tool on one workload, once from process start or repeatedly in one process.

    python job.py TOOL WORKLOAD RAW OUT THREADS LIMITS          one run, writing to OUT
    python job.py TOOL WORKLOAD RAW OUT THREADS LIMITS --serve  a run for every line on stdin

TOOL is iresiphi, duckdb, duckdb-report or dbt. LIMITS is a JSON object of Iresiphi policy
limits, or null for the defaults; the other tools ignore it. Serving, each run writes to a
new directory OUT-N and answers with its seconds.
"""
import importlib.util
import json
import os
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent


def module(path):
    spec = importlib.util.spec_from_file_location("comparison_" + path.stem, path)
    loaded = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(loaded)
    return loaded


def dbt(command, workload, raw, out, threads):
    from dbt.cli.main import dbtRunner
    out.mkdir()
    os.environ.update(RAW=str(raw), OUT=str(out), THREADS=str(threads), WORKLOAD=workload)
    done = dbtRunner().invoke(["--quiet", command, "--project-dir", str(HERE / "dbt"),
                               "--profiles-dir", str(HERE / "dbt"), "--select", workload])
    if not done.success:
        raise SystemExit(f"dbt failed: {done.exception or done.result}")


def runner(tool, workload, raw, threads, limits):
    if tool == "dbt":
        return lambda out: dbt("run", workload, raw, out, threads)
    if tool == "iresiphi":   # it takes its thread count from the CPUs the process may use
        job = module(HERE / "iresiphi" / f"{workload}.py")
        return lambda out: job.run(raw, out, limits and {"limits": limits})
    job = module(HERE / "duckdb" / "run.py")
    return lambda out: job.run(workload, raw, out, threads, report=tool == "duckdb-report")


def main(tool, workload, raw, out, threads, limits, serve=None):
    run = runner(tool, workload, Path(raw), int(threads), json.loads(limits))
    if not serve:
        run(Path(out))
        return
    for number, _ in enumerate(sys.stdin):
        start = time.perf_counter()
        run(Path(f"{out}-{number}"))
        print(f"seconds {time.perf_counter() - start}", flush=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
