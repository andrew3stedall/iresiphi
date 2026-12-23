#!/usr/bin/env python3
"""Compare Iresiphi with DuckDB and dbt on the same raw files.

    python scripts/bench/tools/compare.py DIR [--runs N] [--sizes NAME...] [--threads N...] [--pause SECONDS]

Install requirements.txt and a release build of Iresiphi in one environment, and run this
with its Python on an otherwise idle machine. In turn it

1. writes the raw files to DIR, where they are missing;
2. runs every tool once on each size and compares the outputs row for row. A difference
   stops the comparison before anything is timed;
3. times each tool from process start, with the peak memory of the process and its
   children, and again as repeated runs in one process that has already run once.

The tools take turns, and a different one goes first in each round. Every tool is pinned to
the same CPUs, one thread for each physical core. Results go to DIR/results.json and are
printed as tables.
"""
import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import threading
import time
from datetime import date
from importlib.metadata import version
from pathlib import Path

import data

HERE = Path(__file__).resolve().parent
TOOLS = ["iresiphi", "duckdb", "duckdb-report", "dbt"]
OUTPUTS = {
    "fpl": {
        "lines": "player_id player team gw reason value points",
        "games": "player_id player team gw minutes points",
        "totals": "player_id player team games points average best",
        "rolling": "player_id player gw points rolling_3",
    },
    "invoice": dict.fromkeys(["a_review", "b_review"],
                             "supplier invoice id currency billed enriched components expected variance"),
}
TEXT = {"player", "team", "reason", "supplier", "invoice", "id", "currency", "_status"}
# The default limits are enough for the smaller size of each workload.
RAISED = {"fpl-100": {"input_bytes": 4 << 30, "retained_bytes": 8 << 30, "output_bytes": 4 << 30,
                      "engine_bytes": 4 << 30, "anchor_rows": 10_000_000, "lookup_rows": 10_000_000,
                      "component_rows": 10_000_000, "candidate_pairs": 100_000_000}}


def cores():
    """One logical CPU of each physical core this process may use."""
    found = {}
    for cpu in sorted(os.sched_getaffinity(0)):
        siblings = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list").read_text()
        found.setdefault(siblings, cpu)
    return list(found.values())


def command(root, tool, size, threads, out):
    cpus = ",".join(map(str, cores()[:threads]))
    limits = json.dumps(RAISED.get(size))
    return ["taskset", "-c", cpus, sys.executable, str(HERE / "job.py"), tool, size.split("-")[0],
            str(root / "raw" / size), str(out), str(threads), limits]


def environment(root, size):
    # dbt keeps what it parsed in its target directory, as it does in daily use.
    return {**os.environ, "DBT_TARGET_PATH": str(root / "dbt" / size), "DBT_LOG_PATH": str(root / "dbt" / size)}


def tree_rss(pid):
    """Resident bytes of a process and everything it started."""
    total, todo = 0, [pid]
    while todo:
        one = todo.pop()
        try:
            total += int(Path(f"/proc/{one}/statm").read_text().split()[1]) * os.sysconf("SC_PAGE_SIZE")
            for task in Path(f"/proc/{one}/task").iterdir():
                todo += map(int, (task / "children").read_text().split())
        except (OSError, ValueError):
            pass   # it has ended
    return total


def high_water(pid):
    """The most the process itself has held. Unlike wait4's figure, it starts afresh with the program."""
    try:
        status = Path(f"/proc/{pid}/status").read_text()
        return int(status.split("VmHWM:")[1].split()[0]) * 1024
    except (OSError, IndexError):
        return 0


def cold(root, tool, size, threads, out):
    peak, ended = 0, threading.Event()
    start = time.perf_counter()
    process = subprocess.Popen(command(root, tool, size, threads, out), env=environment(root, size),
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def watch():
        nonlocal peak
        while not ended.wait(0.02):
            peak = max(peak, tree_rss(process.pid), high_water(process.pid))
    watcher = threading.Thread(target=watch)
    watcher.start()
    said = process.stdout.read()
    _, status, usage = os.wait4(process.pid, 0)
    seconds = time.perf_counter() - start
    ended.set()
    watcher.join()
    process.returncode = os.waitstatus_to_exitcode(status)
    if process.returncode:
        sys.exit(f"{tool} failed on {size}:\n{said}")
    return {"seconds": seconds, "mib": peak / 2**20,
            "cpu": usage.ru_utime + usage.ru_stime}


class Warm:
    """A process that has already run the job once and waits to be told to run it again."""

    def __init__(self, root, tool, size, threads, out):
        self.out, self.number = out, 0
        self.process = subprocess.Popen([*command(root, tool, size, threads, out), "--serve"],
                                        env=environment(root, size), text=True,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.run()

    def run(self):
        self.process.stdin.write("run\n")
        self.process.stdin.flush()
        for line in self.process.stdout:
            if line.startswith("seconds "):
                shutil.rmtree(f"{self.out}-{self.number}")
                self.number += 1
                return float(line.split()[1])
        sys.exit("a warm process ended early")

    def close(self):
        self.process.stdin.close()
        self.process.wait()


def table(tool, directory, name, columns):
    """SQL that reads one output of one tool with values that compare across tools."""
    path, null = directory / f"{name}.csv", ""
    if tool == "iresiphi":
        path, null = directory / json.loads((directory / "schema.json").read_text())["csv"]["files"][name], "\\N"
    chosen = ", ".join(f'"{c}"' if c in TEXT else f'"{c}"::DECIMAL(38, 6) AS "{c}"' for c in columns)
    return f"SELECT {chosen} FROM read_csv('{path}', all_varchar = true, header = true, nullstr = '{null}')"


def check(root, size):
    """Run every tool once and compare each output with Iresiphi's, as whole rows with their counts."""
    import duckdb
    checked, made = {}, {}
    for tool in TOOLS:
        made[tool] = root / "out" / f"{size}-{tool}"
        shutil.rmtree(made[tool], ignore_errors=True)
        cold(root, tool, size, 4, made[tool])
    with duckdb.connect() as connection:
        for name, columns in OUTPUTS[size.split("-")[0]].items():
            for tool in TOOLS[1:]:
                chosen = columns.split() + (["_status"] if tool == "duckdb-report" else [])
                one, other = (table(t, made[t], name, chosen) for t in ("iresiphi", tool))
                missing, extra, rows = connection.execute(
                    f"SELECT (SELECT count(*) FROM (({one}) EXCEPT ALL ({other}))), "
                    f"(SELECT count(*) FROM (({other}) EXCEPT ALL ({one}))), (SELECT count(*) FROM ({one}))").fetchone()
                print(f"{size} {name}: {rows} rows, {tool} lacks {missing} and adds {extra}", flush=True)
                if missing or extra or not rows:
                    sys.exit("the outputs differ, so nothing is timed")
                checked[name] = rows
            if name in ("a_review", "rolling"):
                found = connection.execute(f"SELECT _status, count(*) FROM ({table('iresiphi', made['iresiphi'], name, ['_status'])}) GROUP BY 1 ORDER BY 1").fetchall()
                print(f"  {dict(found)}", flush=True)
    for directory in made.values():
        shutil.rmtree(directory)
    return checked


def measure(root, size, threads, runs, pause):
    samples = {tool: {"cold": [], "warm": []} for tool in TOOLS}
    out = root / "out"

    def rounds(kind, once):
        for number in range(runs):
            for tool in TOOLS[number % len(TOOLS):] + TOOLS[:number % len(TOOLS)]:
                time.sleep(pause)
                samples[tool][kind].append(once(tool))
        for tool in TOOLS:
            shown = [s["seconds"] if kind == "cold" else s for s in samples[tool][kind]]
            print(f"{size} {threads} thread(s) {kind} {tool}: {' '.join(f'{s:.2f}' for s in shown)}", flush=True)

    def from_start(tool):
        directory = out / f"cold-{tool}"
        shutil.rmtree(directory, ignore_errors=True)
        sample = cold(root, tool, size, threads, directory)
        shutil.rmtree(directory)
        return sample
    rounds("cold", from_start)
    warm = {}
    try:
        for tool in TOOLS:
            warm[tool] = Warm(root, tool, size, threads, out / f"warm-{tool}")
        rounds("warm", lambda tool: warm[tool].run())
    finally:
        for process in warm.values():
            process.close()
    return samples


def machine():
    cpu = next(line.split(":")[1].strip() for line in open("/proc/cpuinfo") if line.startswith("model name"))
    memory = int(open("/proc/meminfo").readline().split()[1]) // 2**20
    commit = subprocess.run(["git", "-C", str(HERE), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    return {"date": date.today().isoformat(), "cpu": cpu, "memory_gib": memory, "kernel": platform.release(),
            "python": platform.python_version(), "commit": commit, "load_before": os.getloadavg()[0],
            **{name: version(name) for name in ("iresiphi", "duckdb", "dbt-core", "dbt-duckdb")}}


def report(results):
    def cell(values, digits):
        return f"{statistics.median(values):.{digits}f} ({min(values):.{digits}f}–{max(values):.{digits}f})"
    print(json.dumps(results["machine"], indent=1))
    for key, tools in results["times"].items():
        print(f"\n{key}\n| Tool | From process start, s | Warm process, s | Peak memory, MiB | CPU, s |\n| --- | ---: | ---: | ---: | ---: |")
        for tool, samples in tools.items():
            print(f"| {tool} | {cell([s['seconds'] for s in samples['cold']], 2)} | {cell(samples['warm'], 2)} | "
                  f"{cell([s['mib'] for s in samples['cold']], 0)} | {statistics.median(s['cpu'] for s in samples['cold']):.2f} |")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("directory", type=lambda text: Path(text).resolve())
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--sizes", nargs="+", choices=data.SIZES, default=list(data.SIZES))
    parser.add_argument("--threads", nargs="+", type=int, default=[1, 4])
    parser.add_argument("--pause", type=float, default=2)
    args = parser.parse_args()
    root = args.directory
    (root / "out").mkdir(parents=True, exist_ok=True)
    import duckdb
    duckdb.execute("INSTALL excel")   # downloads DuckDB's reader for .xlsx once
    results = {"machine": machine(), "rows": {}, "times": {}}
    for size in args.sizes:
        if not (root / "raw" / size).exists():
            data.SIZES[size](root / "raw" / size)
    for size in args.sizes:
        results["rows"][size] = check(root, size)
    for size in args.sizes:
        for threads in args.threads:
            results["times"][f"{size}, {threads} thread(s)"] = measure(root, size, threads, args.runs, args.pause)
            (root / "results.json").write_text(json.dumps(results, indent=1))
    report(results)


if __name__ == "__main__":
    main()
