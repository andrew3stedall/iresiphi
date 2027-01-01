#!/usr/bin/env python3
"""Summarise one commit's local check evidence as a release qualification record.

    python3 scripts/ci/qualify.py ci-artifacts/local/<commit>

reads what scripts/ci/local.sh kept for that commit and prints a Markdown record:
the commit, the build image digest, each artifact's SHA-256, the auditwheel verdict,
each job's outcome, every skipped or ignored test with its reason, and the workload
results. It fails if a job did not pass or an expected file is missing, so a record is
only written for a complete run. It reads only the evidence directory."""
import advisories
import fnmatch
import hashlib
import json
import re
import sys
from pathlib import Path

ABIS = ("cp312-cp312", "cp313-cp313", "cp314-cp314", "cp315-cp315")

# The installed-wheel tests behind each source in docs/support.md, by name, and the one
# reason for which they may be skipped. Every test of a supported source must pass on
# every wheel, so it has no such reason; an experimental source is recorded.
ADAPTERS = (
    ("JSON, NDJSON, CSV", "supported", "python_files.Files.test_each_file_type*", None),
    ("XLSX", "supported", "python_files.Files.test_an_xlsx_sheet*", None),
    ("SQLite", "supported", "python_sqlite.*", None),
    ("Words of a PDF", "experimental", "python_pdf.*", None),
    ("Parquet, Arrow IPC, arrow_table", "experimental",
     "python_files.Files.test_columnar_sources_produce_the_csv_result",
     "columnar dataframe coverage requires PyArrow"),
    ("arrow_table from pandas", "experimental", "python_files.Files.test_a_pandas_frame_produces_the_csv_result",
     "pandas frame coverage requires PyArrow and pandas"),
    ("arrow_table from Polars", "experimental", "python_files.Files.test_a_polars_frame_produces_the_csv_result",
     "polars frame coverage requires PyArrow and polars"),
    ("PostgreSQL", "experimental", "python_files.Files.test_postgres_rows_match_the_same_csv_recipe",
     "set IRESIPHI_TEST_POSTGRES_SOCKET to the fixture server socket"),
)


def need(path):
    if not path.exists():
        sys.exit(f"missing {path}: run scripts/ci/local.sh for this commit first")
    return path


def summary(evidence):
    lines = need(evidence / "summary.txt").read_text().splitlines()
    commit = next(line.split()[1] for line in lines if line.startswith("commit "))
    if evidence.resolve().name != commit or not re.fullmatch("[0-9a-f]{40}", commit):
        sys.exit("evidence directory and recorded commit differ")
    jobs = {}
    for line in lines:
        parts = line.split()
        if len(parts) == 3 and parts[1] in ("pass", "fail"):
            jobs[parts[0]] = (parts[1], parts[2])
    for job in ("rust", "wheels", "node", "audit"):
        if jobs.get(job, ("missing",))[0] != "pass":
            sys.exit(f"job {job} did not pass: {jobs.get(job)}")
    uname = next((line.split() for line in lines if line.startswith("Linux ")), [])
    # uname -a: kernel, host name, release, ..., machine, OS. The host name is left out.
    host = f"Linux {uname[2]} {uname[-2]}" if len(uname) > 4 else "unknown"
    return commit, jobs, host


def artifacts(evidence):
    dist = need(evidence / "dist")
    recorded = {}
    for line in need(evidence / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split(maxsplit=1)
        recorded[Path(name).name] = digest
    rows = []
    for path in sorted(dist.iterdir()):
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        if recorded.get(path.name) != digest:
            sys.exit(f"{path.name}: SHA-256 {digest} does not match SHA256SUMS")
        rows.append((path.name, digest, path.stat().st_size))
    expected = {f"iresiphi-0.1.1-{abi}-manylinux_2_28_x86_64.whl" for abi in ABIS}
    expected.add("iresiphi-0.1.1.tar.gz")
    if recorded.keys() != expected or {name for name, _, _ in rows} != expected:
        sys.exit("missing or unexpected artifact")
    return rows


def audit(evidence, abi):
    text = need(evidence / "audit" / f"{abi}-show.txt").read_text()
    tag = re.search(r'consistent\s+with the following platform tag: "([^"]+)"', text)
    if not tag or tag.group(1) != "manylinux_2_28_x86_64":
        sys.exit(f"{abi}: auditwheel does not report manylinux_2_28_x86_64")
    return tag.group(1)


def python_tests(evidence, abi):
    text = need(evidence / f"{abi}-clean-install.txt").read_text()
    ran = re.search(r"^Ran (\d+) tests", text, re.M)
    verdict = re.search(r"^(OK.*|FAILED.*)$", text, re.M)
    if not ran or not verdict or not verdict.group(1).startswith("OK"):
        sys.exit(f"{abi}: the installed-wheel suite did not pass")
    outcomes = {case: outcome for case, outcome in
                re.findall(r"^\S+ \((\S+)\) \.\.\. (ok|FAIL|ERROR|skipped '.*')$", text, re.M)}
    skipped = [(case, outcome[len("skipped '"):-1]) for case, outcome in outcomes.items()
               if outcome.startswith("skipped")]
    # A skip that is written in another way, as that of a part of a test is, is counted only here.
    counted = re.fullmatch(r"OK(?: \(skipped=(\d+)\))?", verdict.group(1))
    if not counted or int(counted.group(1) or 0) != len(skipped):
        sys.exit(f"{abi}: the installed-wheel suite ended with {verdict.group(1)}, but shows {len(skipped)} skipped tests")
    libc = re.search(r"\('glibc', '([\d.]+)'\)", text)
    return int(ran.group(1)), verdict.group(1), skipped, libc.group(1) if libc else "unknown", outcomes


def adapter_checks(outcomes, abi):
    """One row per source: how its tests ended on this wheel."""
    rows = []
    for source, status, tests, _ in ADAPTERS:
        found = [outcome for case, outcome in outcomes.items() if fnmatch.fnmatchcase(case, tests)]
        if not found:
            sys.exit(f"{abi}: no installed-wheel test checks {source}")
        if all(outcome == "ok" for outcome in found):
            result = f"passed ({len(found)})"
        elif all(outcome.startswith("skipped") for outcome in found):
            result = "skipped"
        else:
            result = "failed"
        if status == "supported" and not result.startswith("passed"):
            sys.exit(f"{abi}: {source} is supported but its checks {result}")
        rows.append((source, status, result))
    return rows


def rust_tests(evidence):
    text = need(evidence / "rust.log").read_text()
    passed = sum(int(n) for n in re.findall(r"test result: ok\. (\d+) passed", text))
    ignored = sorted(set(re.findall(r"^test (\S+) \.\.\. ignored", text, re.M)))
    if "test result: FAILED" in text:
        sys.exit("the Rust suite failed")
    return passed, ignored


def node_tests(evidence):
    """Each Node version's pass and skip counts. Node 22 reports as TAP (`# pass`)
    and Node 24 with `ℹ pass`, so both forms are read."""
    text = need(evidence / "node.log").read_text()
    sections = re.split(r"^== Node (\S+)$", text, flags=re.M)[1:]
    if not sections:
        sys.exit("node.log names no Node version")
    results = []
    for version, body in zip(sections[::2], sections[1::2]):
        count = lambda word: [int(n) for n in re.findall(rf"^(?:ℹ|#) {word} (\d+)", body, re.M)]
        passed, failed, skipped = count("pass"), count("fail"), count("skipped")
        if not passed or any(failed):
            sys.exit(f"the Node {version} suite did not pass")
        results.append((version, sum(passed), sum(skipped)))
    return results


def workload(evidence, name):
    path = evidence / name / "run.json"
    if not path.exists():
        return None
    run = json.loads(path.read_text())
    return run


def require_quickstart(outcomes, abi):
    names = ("test_the_guide_shows_exactly_what_it_prints",
             "test_it_prints_the_same_without_git_or_with_unusual_git_settings")
    cases = {case: result for case, result in outcomes.items() if case.startswith("python_quickstart.")}
    if any(cases.get("python_quickstart.Quickstart." + name) != "ok" for name in names) or any(
            result != "ok" for result in cases.values()):
        sys.exit(f"{abi}: missing, skipped or failed quickstart")
    return f"passed ({len(cases)})"


def main(evidence):
    evidence = Path(evidence)
    commit, jobs, host = summary(evidence)
    accepted = advisories.exceptions(release=True)
    for name in ("core", "node"):
        advisories.check(json.loads(need(evidence / "advisories" / f"{name}.json").read_text()), accepted)
    image = json.loads(need(evidence / "build-image.json").read_text())
    digests = image[0]["RepoDigests"] if isinstance(image, list) else image["RepoDigests"]
    out = [f"# Qualification of {commit}", ""]
    out += ["Generated by `scripts/ci/qualify.py` from `ci-artifacts/local/" + commit + "/`.", ""]
    out += [f"- Host: `{host}`", f"- Build image: `{digests[0]}`"]
    out += ["", "## Jobs", "", "| Job | Outcome | Seconds |", "| --- | --- | --- |"]
    out += [f"| {job} | {outcome} | {seconds.rstrip('s')} |" for job, (outcome, seconds) in jobs.items()]
    out += ["", "## Artifacts", "", "| File | SHA-256 | Bytes |", "| --- | --- | --- |"]
    out += [f"| `{name}` | `{digest}` | {size} |" for name, digest, size in artifacts(evidence)]
    out += ["", "Each wheel's dependency and notice inventory is in `inventory/`.", ""]
    out += ["## Installed wheels", "", "| Wheel | auditwheel | Clean install glibc | Tests | Result | Quickstart |",
            "| --- | --- | --- | --- | --- | --- |"]
    skipped_all = {}
    adapters = {}
    for abi in ABIS:
        tag = audit(evidence, abi)
        ran, verdict, skipped, libc, outcomes = python_tests(evidence, abi)
        shown = require_quickstart(outcomes, abi)
        if "Installed notices match the release inventory" not in (evidence / f"{abi}-clean-install.txt").read_text():
            sys.exit(f"{abi}: missing installed notices check")
        for case, reason in skipped:
            if not any(case == test and reason == accepted for _, _, test, accepted in ADAPTERS):
                sys.exit(f"{abi}: unexplained or unsupported skip: {case}")
        out.append(f"| {abi} | {tag} | {libc} | {ran} | {verdict} | {shown} |")
        for case, reason in skipped:
            skipped_all.setdefault((case, reason), []).append(abi)
        for source, status, result in adapter_checks(outcomes, abi):
            adapters.setdefault((source, status), []).append(result)
    out += ["", "## Source adapter checks on each installed wheel", "",
            "| Source | Status | " + " | ".join(ABIS) + " |", "| --- | --- |" + " --- |" * len(ABIS)]
    out += [f"| {source} | {status} | " + " | ".join(results) + " |"
            for (source, status), results in adapters.items()]
    out += ["", "## Skipped and ignored tests", ""]
    if skipped_all:
        out += ["| Test | Wheels | Reason |", "| --- | --- | --- |"]
        out += [f"| `{case}` | {', '.join(abis)} | {reason} |" for (case, reason), abis in sorted(skipped_all.items())]
    else:
        out.append("No installed-wheel test was skipped.")
    passed, ignored = rust_tests(evidence)
    out += ["", f"- Rust: {passed} tests passed. Ignored by design (benchmarks run on request): "
            + (", ".join(f"`{name}`" for name in ignored) if ignored else "none") + "."]
    for version, passed_node, skipped_node in node_tests(evidence):
        out.append(f"- Node {version}: {passed_node} tests passed, {skipped_node or 'none'} skipped.")
    out += ["", "## Workloads", "", "Single runs on the host above; timings are one observation, not a benchmark.", "",
            "| Workload | Status | Run wall time | Peak RSS | Cancellation |", "| --- | --- | --- | --- | --- |"]
    for name, label in (("workload", "100,000 freight lines"), ("customer-month", "customer/month")):
        run = workload(evidence, name)
        if run is None:
            sys.exit(f"missing {name}/run.json: the rust job did not record the workload")
        cancel_path = evidence / name / "cancellation.json"
        if cancel_path.exists():
            cancel = json.loads(cancel_path.read_text())
            cancelled = f"returned {cancel['cancel_to_return_us'] / 1000:.1f} ms after cancel at {cancel['cancel_after_ms']} ms"
        else:
            cancelled = "not measured"
        out.append(f"| {label} (`{name}/`) | `{run['status']}` | {run['run_bundle_wall_us'] / 1e6:.2f} s | "
                   f"{run['peak_rss_after_delivery_bytes'] / 2**20:.0f} MiB | {cancelled} |")
    print("\n".join(out))


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
