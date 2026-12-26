#!/usr/bin/env python3
# /// script
# dependencies = ["pyarrow==27.0.0"]
# ///
"""Compare how fast two commits read each format, and with how much memory (Linux).

    uv run scripts/bench/readers.py prepare DIR
    python3 scripts/bench/readers.py build DIR COMMIT...
    python3 scripts/bench/readers.py run DIR BASE HEAD [--only NAME...] [--pairs N] [--pause SECONDS]

`prepare` writes the files once: whole workloads, and 100,000 records in each format. Each
format has its plain file, one with what is rare in it, and one that lacks a required value in
its first and in its last record, because an error also has to be found quickly. `build` makes
the release examples of a commit, with the harness of this checkout.

`run` starts a new process for each run, in pairs that take turns to go first, and compares
the medians of the wall time and of the peak memory. HEAD is too slow from 1.05 times BASE, or
from 1.02 times when it also loses at least 10 of 11 pairs. For memory the first is 1.06. When
a case looks too slow, 20 more pairs decide, of which with the first ones it may lose 22 of 31.
Whole runs only: the timing of one loop moves by more than that when unrelated code changes.

Both builds must give the same status, files and diagnostics. Limits are the same on every
machine, as the defaults depend on its memory. Every sample goes to DIR/results.json.
`--only` takes names of cases or of formats. A case whose times are far apart says nothing and has
to be measured again, on a quiet machine. Exits with 0 when nothing got worse, with 1 when
something did or gave another result, and with 2 when that cannot be told.
"""
import argparse
import hashlib
import json
import os
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tarfile
import time
import zipfile
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import workloads

REPO = Path(__file__).resolve().parents[2]
RECORDS = 100_000
SIZE = 2 << 30
LIMITS = {
    "engine_bytes": SIZE, "file_bytes": SIZE, "input_bytes": SIZE, "xlsx_bytes": 256 << 20,
    "worksheet_cells": 10_000_000, "field_bytes": 1 << 20, "json_depth": 64, "anchor_rows": 1_000_000,
    "component_rows": 10_000_000, "lookup_rows": 1_000_000, "candidate_pairs": 10_000_000,
    "output_bytes": SIZE, "retained_bytes": SIZE, "batch_rows": 8192, "batch_bytes": 16 << 20,
    "transfer_keys": 10_000,
}
SETTINGS = {"xlsx": {"sheet": "Items", "header_row": 1}, "sqlite": {"table": "items"}}
FORMATS = ["csv", "json", "ndjson", "xlsx", "sqlite", "parquet", "arrow", "arrow-stream"]
VARIANTS = ["plain", "rare", "null-first", "null-last"]
WHOLE = ["invoice-100k", "customer-month", "invoice-400k", "store-500k", "store-500k-json"]
MANY = 32
FAILS = {"time": 1.05, "memory": 1.06}
CONSISTENT = 1.02
# On a quiet machine the times of one build are within 6% of their median, by their median distance.
STEADY = 0.10


class Invalid(Exception):
    """What was measured says nothing."""


# ------------------------------------------------------------------------------- files

def records(variant):
    """Pairs of an id and a label, which is None where it is missing."""
    missing = {"null-first": 1, "null-last": RECORDS}.get(variant)
    return [(n, None if n == missing else f"item-{n}") for n in range(1, RECORDS + 1)]


def write_csv(path, rows, rare):
    def label(text):
        return "\\N" if text is None else f'"{text[:5]}\n{text[5:]}"' if rare else text
    path.write_text("id,label\n" + "".join(f"{n},{label(text)}\n" for n, text in rows), newline="")


def write_json(path, rows, rare, lines=False):
    key = '"\\u006cabel"' if rare else '"label"'
    texts = [f'{{"id":{n},{key}:{json.dumps(text)}}}' for n, text in rows]
    path.write_text("\n".join(texts) + "\n" if lines else "[" + ",\n".join(texts) + "]\n")


def write_xlsx(path, rows, rare):
    base = "http://schemas.openxmlformats.org"
    main, office = f"{base}/spreadsheetml/2006/main", f"{base}/officeDocument/2006/relationships"
    kind = "application/vnd.openxmlformats-officedocument.spreadsheetml"
    shared = [text for _, text in rows if text is not None] if rare else []
    places = {text: at for at, text in enumerate(shared)}

    def cell(place, text):
        if text is None:
            return ""
        if text in places:
            return f'<c r="{place}" t="s"><v>{places[text]}</v></c>'
        return f'<c r="{place}" t="inlineStr"><is><t>{text}</t></is></c>'
    body = f'<row r="1">{cell("A1", "id")}{cell("B1", "label")}</row>' + "".join(
        f'<row r="{n + 1}"><c r="A{n + 1}"><v>{n}</v></c>{cell(f"B{n + 1}", text)}</row>' for n, text in rows)
    parts = {
        "[Content_Types].xml": f'<Types xmlns="{base}/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        f'<Override PartName="/xl/workbook.xml" ContentType="{kind}.sheet.main+xml"/>'
        f'<Override PartName="/xl/worksheets/sheet1.xml" ContentType="{kind}.worksheet+xml"/>'
        f'<Override PartName="/xl/sharedStrings.xml" ContentType="{kind}.sharedStrings+xml"/></Types>',
        "_rels/.rels": f'<Relationships xmlns="{base}/package/2006/relationships"><Relationship Id="rId1" '
        f'Type="{office}/officeDocument" Target="xl/workbook.xml"/></Relationships>',
        "xl/workbook.xml": f'<workbook xmlns="{main}" xmlns:r="{office}"><sheets>'
        '<sheet name="Items" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels": f'<Relationships xmlns="{base}/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{office}/worksheet" Target="worksheets/sheet1.xml"/>'
        f'<Relationship Id="rId2" Type="{office}/sharedStrings" Target="sharedStrings.xml"/></Relationships>',
        "xl/worksheets/sheet1.xml": f'<worksheet xmlns="{main}"><dimension ref="A1:B{len(rows) + 1}"/>'
        f"<sheetData>{body}</sheetData></worksheet>",
        "xl/sharedStrings.xml": f'<sst xmlns="{main}" count="{len(shared)}" uniqueCount="{len(shared)}">'
        + "".join(f"<si><t>{text}</t></si>" for text in shared) + "</sst>",
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as book:
        for name, text in parts.items():
            book.writestr(zipfile.ZipInfo(name), text, zipfile.ZIP_DEFLATED)


def write_sqlite(path, rows, rare):
    if rare:
        rows = [*rows[:-1], (rows[-1][0], "x" * 4096)]
    with sqlite3.connect(path) as made:
        made.execute(f"PRAGMA page_size = {512 if rare else 4096}")
        made.execute("CREATE TABLE items (id INTEGER, label TEXT)")
        made.executemany("INSERT INTO items VALUES (?, ?)", rows)
    made.close()


def write_arrow(path, rows, rare, form):
    import pyarrow
    from pyarrow import parquet
    ids, labels = zip(*rows)
    labels = pyarrow.array(labels, pyarrow.string())
    table = pyarrow.table({"id": pyarrow.array(ids, pyarrow.int64()),
                           "label": labels.dictionary_encode() if rare else labels})
    if form == "parquet":
        parquet.write_table(table, path, row_group_size=10_000, compression="snappy", use_dictionary=rare)
        return
    opened = pyarrow.ipc.new_file if form == "arrow" else pyarrow.ipc.new_stream
    with opened(str(path), table.schema) as writer:
        writer.write_table(table, max_chunksize=10_000)


def write(form, path, rows, rare):
    match form:
        case "csv": write_csv(path, rows, rare)
        case "json" | "ndjson": write_json(path, rows, rare, form == "ndjson")
        case "xlsx": write_xlsx(path, rows, rare)
        case "sqlite": write_sqlite(path, rows, rare)
        case _: write_arrow(path, rows, rare, form)


def recipe(sources, form):
    """One line for each source, with the sum of the ids and how many labels there are."""
    pointer = "/" if "json" in form else ""

    def source(name):
        fields = {"id": {"path": f"{pointer}id", "data_type": {"kind": "int64"}},
                  "label": {"path": f"{pointer}label", "data_type": {"kind": "string"}}}
        array = {"array": ""} if pointer else {}
        return {"id": name, "identity": ["id"], "grain": ["id"], "projection": {"fields": fields, **array}}

    def output(name):
        def own(field):
            return {"op": "field", "source": name, "field": field}
        return {"id": f"{name}_total", "anchor": name, "group_by": ["all"],
                "columns": [{"name": "all", "expr": {"op": "literal", "value": {"kind": "string", "value": "all"}}}],
                "aggregates": [{"name": "ids", "function": "sum", "expr": own("id")},
                               {"name": "labels", "function": "count_distinct", "expr": own("label")}]}
    return {"format_version": "0.1", "name": "readers", "sources": [source(name) for name in sources],
            "outputs": [output(name) for name in sources]}


def policy(folder, given=None):
    given = given or {"allowed_read_roots": [str(folder)], "allowed_output_roots": [str(folder)],
                      "diagnostic_values": False}
    given["limits"] = {**LIMITS, **given.get("limits", {})}
    (folder / "policy.json").write_text(json.dumps(given))


def small(folder, form, parts):
    """The case of the `parts`, which have the records of one source each."""
    adapter = form.split("-")[0]
    bindings = {}
    for name, (rows, rare) in parts.items():
        path = folder / f"{name}.{adapter}"
        write(form, path, rows, rare)
        bindings[name] = {"path": str(path), "adapter": adapter, "settings": SETTINGS.get(form, {})}
    (folder / "binding.json").write_text(json.dumps(next(iter(bindings.values()))))
    (folder / "bindings.json").write_text(json.dumps(bindings))
    (folder / "recipe.iresiphi").write_text(json.dumps(recipe(parts, form)))
    policy(folder)


def whole(folder, name, files):
    """One of the workloads that are generated for other measurements too."""
    def generate(script, *args):
        subprocess.run([sys.executable, str(REPO / "scripts" / script), *map(str, args)],
                       check=True, stdout=subprocess.DEVNULL)
    if name == "store-500k":
        generate("generate_store_invoice_fixture.py", folder, "--stores", 500, "--products", 100,
                 "--lines-per-store", 1000)
    elif name == "store-500k-json":
        generate("generate_nested_store_invoice_fixture.py", files / "store-500k", folder)
        shutil.copyfile(REPO / "examples" / "nested_invoices.iresiphi", folder / "recipe.iresiphi")
    else:
        args, _, _ = workloads.FIXTURES[name]
        generate("generate_fixture.py", folder, *args)
    given = json.loads((folder / "policy.json").read_text())
    if name in workloads.FIXTURES:
        given["limits"].update(workloads.FIXTURES[name][1])
    policy(folder, given)


def sums(files):
    """A digest of each file that a run reads."""
    found = {}
    for path in sorted(path for path in files.rglob("*") if path.is_file() and "bundle" not in path.parts):
        with path.open("rb") as file:
            found[str(path.relative_to(files))] = hashlib.file_digest(file, "sha256").hexdigest()
    return found


def fill(files, name):
    """Write the files of one case."""
    folder = files / name
    folder.mkdir()
    if name in WHOLE:
        return whole(folder, name, files)
    if name == "many-csv":
        return small(folder, "csv", {f"part_{n}": (records("plain")[:10_000], False) for n in range(MANY)})
    form = next(form for form in FORMATS if name.removeprefix(f"{form}-") in VARIANTS)
    variant = name.removeprefix(f"{form}-")
    return small(folder, form, {"items": (records(variant), variant == "rare")})


def prepare(root):
    files = root / "files"
    if (root / "files.json").exists():
        raise Invalid(f"{root} has its files already")
    shutil.rmtree(files, ignore_errors=True)
    files.mkdir(parents=True)
    first = [*WHOLE[:-1], "many-csv", *(f"{form}-{variant}" for form in FORMATS for variant in VARIANTS)]
    # The last of WHOLE is made from the one before it.
    for names in (first, WHOLE[-1:]):
        with ProcessPoolExecutor(4) as pool:
            list(pool.map(fill, [files] * len(names), names))
    (root / "files.json").write_text(json.dumps(sums(files), indent=1))


# ------------------------------------------------------------------------------ builds

def commit_of(name):
    found = subprocess.run(["git", "-C", str(REPO), "rev-parse", "--verify", f"{name}^{{commit}}"],
                           capture_output=True, text=True)
    if found.returncode:
        raise Invalid(f"no commit {name}")
    return found.stdout.strip()


def build(root, commit):
    """The examples of `commit`, each made from its own folder and with the same dependencies."""
    target = root / "builds" / commit
    if target.exists():
        return
    source = root / "sources" / commit
    shutil.rmtree(source, ignore_errors=True)
    source.mkdir(parents=True)
    archive = subprocess.Popen(["git", "-C", str(REPO), "archive", commit], stdout=subprocess.PIPE)
    with tarfile.open(fileobj=archive.stdout, mode="r|") as packed:
        packed.extractall(source, filter="data")
    if archive.wait():
        raise Invalid(f"no files of {commit}")
    # Unpacked files have the date of their commit, and cargo takes older ones for built already.
    for path in source.rglob("*"):
        os.utime(path)
    examples = ["workload", "inspect"]
    for name in examples:
        shutil.copyfile(REPO / "examples" / f"{name}.rs", source / "examples" / f"{name}.rs")
    named = [word for name in examples for word in ("--example", name)]
    environment = {**os.environ, "CARGO_TARGET_DIR": str(root / "target")}
    made = subprocess.run(["cargo", "build", "--locked", "--release", *named], cwd=source, env=environment)
    if made.returncode:
        raise Invalid(f"{commit} does not build")
    target.mkdir(parents=True)
    for name in examples:
        shutil.copy2(root / "target" / "release" / "examples" / name, target / name)
    shutil.rmtree(source)


# -------------------------------------------------------------------------------- runs

def cases():
    """The folder of each case, and the columns of its key when it is an inspection."""
    found = {name: (name, None) for name in WHOLE}
    for form in FORMATS:
        found |= {f"{form}-{variant}": (f"{form}-{variant}", None) for variant in VARIANTS}
        key = "/id" if "json" in form else "id"
        found |= {f"{form}-inspect": (f"{form}-plain", []), f"{form}-inspect-key": (f"{form}-plain", [key])}
    return found | {"many-csv": ("many-csv", None)}


def chosen(only):
    found = cases()
    if not only:
        return found
    unknown = [name for name in only if name not in found and name not in FORMATS]
    if unknown:
        raise Invalid(f"no case {', '.join(unknown)}")
    forms = {f"{form}-{kind}" for form in only if form in FORMATS
             for kind in (*VARIANTS, "inspect", "inspect-key")}
    return {name: spec for name, spec in found.items() if name in only or name in forms}


def once(binaries, folder, key):
    """The time and memory of one run, and what it gave."""
    bundle = folder / "bundle"
    shutil.rmtree(bundle, ignore_errors=True)
    if key is None:
        args = [binaries / "workload", *(folder / name for name in ("recipe.iresiphi", "bindings.json",
                                                                    "policy.json", "bundle"))]
    else:
        args = [binaries / "inspect", folder / "binding.json", folder / "policy.json", *key]
    ran = subprocess.run([str(arg) for arg in args], capture_output=True, text=True)
    try:
        report = json.loads(ran.stdout)
    except ValueError:
        return None, {"exit": ran.returncode, "said": ran.stderr[-2000:]}
    if key is not None:
        measured = {"time": report["wall_us"] / 1000, "memory": report["peak_rss_bytes"] / 2**20}
        return measured, {"found": report["found"], "error": report["error"]}
    # This counts the manifest too, with timings that have more digits in one run than in another.
    (report["manifest"] or {}).pop("bytes_written", None)
    gave = {"exit": ran.returncode, "status": report["status"], "diagnostics": report["diagnostics"],
            "manifest": workloads.stable(report["manifest"]), "files": workloads.digests(bundle)}
    shutil.rmtree(bundle, ignore_errors=True)
    return {"time": report["run_bundle_wall_us"] / 1000,
            "memory": report["peak_rss_after_delivery_bytes"] / 2**20}, gave


def verdict(samples, metric):
    """The ratio of the medians, how often HEAD was worse, and whether that is too much."""
    base, head = ([sample[metric] for sample in samples[build]] for build in ("base", "head"))
    ratio = statistics.median(head) / statistics.median(base)
    worse = sum(after > before for before, after in zip(base, head))
    often = worse >= (10 / 11 if len(base) <= 11 else 23 / 31) * len(base)
    return ratio, worse, ratio > FAILS[metric] or (often and ratio >= CONSISTENT)


def spread(samples):
    """How far the times of BASE are from their median, as a part of it."""
    times = [sample["time"] for sample in samples["base"]]
    median = statistics.median(times)
    return statistics.median(abs(time - median) for time in times) / median


def expected(name, gave):
    """Whether BASE gave what this case is there to measure."""
    if "error" in gave:
        return gave["error"] is None and gave["found"]["tables"][-1]["rows"] == RECORDS
    if "null" in name:
        return gave["exit"] == 1 and [d["code"] for d in gave["diagnostics"]] == ["NULL_REQUIRED"]
    return gave["exit"] == 0 and gave["status"].startswith("succeeded")


def busy():
    """How much of the processors others use, over two seconds."""
    def read():
        times = [int(word) for word in Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]]
        return sum(times), times[3] + times[4]
    (all_before, idle_before), _, (all_after, idle_after) = read(), time.sleep(2), read()
    return 1 - (idle_after - idle_before) / (all_after - all_before)


def machine():
    def said(*args):
        return subprocess.run(args, capture_output=True, text=True, cwd=REPO).stdout.strip()
    model = [line.split(":")[1].strip() for line in Path("/proc/cpuinfo").read_text().split("\n")
             if line.startswith("model name")]
    return {"compiler": said("rustc", "-V"), "cpu": model[0] if model else None, "system": os.uname().release,
            "cpus": sorted(os.sched_getaffinity(0)), "load": os.getloadavg()}


def compare(name, spec, builds, pairs, pause):
    folder, key = spec
    samples = {"base": [], "head": []}
    first = {}

    def measure(build, keep=True):
        time.sleep(pause)
        measured, gave = once(builds[build], folder, key)
        if not first:
            if measured is None or not expected(name, gave):
                raise Invalid(f"{name}: the base does not give what is measured: {json.dumps(gave)[:2000]}")
            first.update(gave)
        if gave != first:
            other = [part for part in {**gave, **first} if gave.get(part) != first.get(part)]
            return f"{build} gives another result: {', '.join(other)}"
        if keep:
            samples[build].append(measured)
        return None

    def go(order, count):
        for _ in range(count):
            for build in order:
                if wrong := measure(build):
                    return wrong
            order = order[::-1]
        return None
    wrong = measure("base", False) or measure("head", False) or go(["base", "head"], pairs)
    if not wrong and any(verdict(samples, metric)[2] for metric in FAILS):
        wrong = go(["head", "base"], 20)
    found = {"samples": samples, "wrong": wrong, "worse": bool(wrong)}
    for metric in FAILS if not wrong else ():
        ratio, losses, fails = verdict(samples, metric)
        found[metric] = {"ratio": round(ratio, 4), "losses": losses, "fails": fails}
        found["worse"] |= fails
    # Then something else ran as well, and the ratios say nothing.
    found["unsteady"] = not wrong and spread(samples) > STEADY
    found["worse"] &= not found["unsteady"]
    return found


def run(root, base, head, only, pairs, pause):
    if not (root / "files.json").exists():
        raise Invalid(f"{root} has no files; prepare them first")
    if json.loads((root / "files.json").read_text()) != sums(root / "files"):
        raise Invalid("the files are not those that were prepared")
    measured = chosen(only)
    commits = {"base": commit_of(base), "head": commit_of(head)}
    builds = {name: root / "builds" / commit for name, commit in commits.items()}
    for name, path in builds.items():
        if not path.exists():
            raise Invalid(f"no build of {commits[name]}; build it first")
    programs = {name: sums(path) for name, path in builds.items()}
    if commits["base"] != commits["head"] and programs["base"] == programs["head"]:
        raise Invalid("both commits build the same programs")
    if (used := busy()) > 0.15:
        raise Invalid(f"other programs use {used:.0%} of the processors")
    results = {"commits": commits, "programs": programs, "pairs": pairs, "pause": pause, "limits": LIMITS, "machine": machine(),
               "files": json.loads((root / "files.json").read_text()), "cases": {}}
    print(f"{'case':22} {'time ms':>17} {'ratio':>6} {'lost':>6} {'memory MiB':>15} {'ratio':>6} {'lost':>6}")
    for name, (folder, key) in measured.items():
        found = compare(name, (root / "files" / folder, key), builds, pairs, pause)
        found["load"] = os.getloadavg()
        results["cases"][name] = found
        (root / "results.json").write_text(json.dumps(results, indent=1))
        if found["wrong"]:
            print(f"{name:22} WRONG: {found['wrong']}", flush=True)
            continue
        line = f"{name:22}"
        for metric, width in (("time", 17), ("memory", 15)):
            medians = [statistics.median(s[metric] for s in found["samples"][build]) for build in ("base", "head")]
            lost = f"{found[metric]['losses']}/{len(found['samples']['base'])}"
            line += f" {f'{medians[0]:.1f} {medians[1]:.1f}':>{width}} {found[metric]['ratio']:6.3f} {lost:>6}"
        print(line + ("  WORSE" if found["worse"] else "  UNSTEADY" if found["unsteady"] else ""), flush=True)
    if any(found["worse"] for found in results["cases"].values()):
        return 1
    if unsteady := [name for name, found in results["cases"].items() if found["unsteady"]]:
        raise Invalid(f"something else ran as well; measure again: {' '.join(unsteady)}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("prepare").add_argument("dir", type=Path)
    building = commands.add_parser("build")
    building.add_argument("dir", type=Path)
    building.add_argument("commits", nargs="+")
    running = commands.add_parser("run")
    running.add_argument("dir", type=Path)
    running.add_argument("base")
    running.add_argument("head")
    running.add_argument("--only", nargs="+", default=[])
    running.add_argument("--pairs", type=int, default=11)
    running.add_argument("--pause", type=float, default=0.5)
    args = parser.parse_args()
    root = args.dir.resolve()
    if args.command == "prepare":
        prepare(root)
    elif args.command == "build":
        for commit in args.commits:
            build(root, commit_of(commit))
    else:
        sys.exit(run(root, args.base, args.head, args.only, args.pairs, args.pause))


if __name__ == "__main__":
    try:
        main()
    except (Invalid, OSError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        sys.exit(2)
