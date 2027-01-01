"""scripts/ci/qualify.py writes a record only for complete, passing evidence."""
import hashlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
import tomllib
from pathlib import Path

import python_support as support

SCRIPT = support.REPO / "scripts" / "ci" / "qualify.py"
ABIS = ("cp312-cp312", "cp313-cp313", "cp314-cp314", "cp315-cp315")
PANDAS, POLARS = (f"python_files.Files.test_a_{name}_frame_produces_the_csv_result" for name in ("pandas", "polars"))
NO_ARROW = "columnar dataframe coverage requires PyArrow"
NO_PANDAS, NO_POLARS = (f"{name} frame coverage requires PyArrow and {name}" for name in ("pandas", "polars"))
NO_SERVER = "set IRESIPHI_TEST_POSTGRES_SOCKET to the fixture server socket"
TESTS = ["python_files.Files.test_each_file_type", "python_files.Files.test_an_xlsx_sheet",
         "python_sqlite.Sqlite.test_a_table", "python_pdf.Pdf.test_words_parity",
         "python_quickstart.Quickstart.test_the_guide_shows_exactly_what_it_prints",
         "python_quickstart.Quickstart.test_it_prints_the_same_without_git_or_with_unusual_git_settings"]


def evidence(root: Path) -> Path:
    """The smallest evidence directory of a passing run."""
    sha = "0" * 40
    out = root / sha
    (out / "dist").mkdir(parents=True)
    (out / "audit").mkdir()
    (out / "summary.txt").write_text(f"commit {sha}\njobs rust wheels node audit\n"
                                     "Linux somehost 7.0.0 #1 SMP x86_64 GNU/Linux\n"
                                     "rust pass 1s\nwheels pass 2s\nnode pass 3s\naudit pass 4s\n")
    (out / "build-image.json").write_text(json.dumps([{"RepoDigests": ["image@sha256:1"]}]))
    (out / "advisories").mkdir()
    entries = tomllib.loads(SCRIPT.with_name("advisories.toml").read_text())
    findings = [{"package": {"name": name, "version": entry["version"]}, "advisory": {"id": code}}
                for name, entry in entries.items() for code in entry["ids"]]
    for graph in ("core", "node"):
        (out / "advisories" / f"{graph}.json").write_text(json.dumps({
            "vulnerabilities": {"count": len(findings), "list": findings}, "warnings": {}}))
    source = out / "dist" / "iresiphi-0.1.1.tar.gz"
    source.write_bytes(b"source")
    sums = [f"{hashlib.sha256(source.read_bytes()).hexdigest()}  ci-artifacts/dist/{source.name}"]
    for abi in ABIS:
        wheel = out / "dist" / f"iresiphi-0.1.1-{abi}-manylinux_2_28_x86_64.whl"
        wheel.write_bytes(abi.encode())
        sums.append(f"{hashlib.sha256(wheel.read_bytes()).hexdigest()}  ci-artifacts/dist/{wheel.name}")
        (out / "audit" / f"{abi}-show.txt").write_text(
            'is consistent with the following platform tag: "manylinux_2_28_x86_64"\n')
        lines = [f"{case.rsplit('.', 1)[1]} ({case}) ... ok" for case in TESTS]
        lines += ["Installed notices match the release inventory",
                  f"test_x (python_files.Files.test_columnar_sources_produce_the_csv_result) ... skipped '{NO_ARROW}'",
                  f"test_p ({PANDAS}) ... skipped '{NO_PANDAS}'",
                  f"test_z ({POLARS}) ... skipped '{NO_POLARS}'",
                  f"test_y (python_files.Files.test_postgres_rows_match_the_same_csv_recipe) ... skipped '{NO_SERVER}'",
                  "('glibc', '2.28')", f"Ran {len(TESTS) + 4} tests in 1s", "OK (skipped=4)"]
        (out / f"{abi}-clean-install.txt").write_text("\n".join(lines) + "\n")
    (out / "SHA256SUMS").write_text("\n".join(sums) + "\n")
    (out / "rust.log").write_text("test result: ok. 5 passed; 0 failed\ntest bench_a ... ignored\n")
    (out / "node.log").write_text("== Node 22.16.0\n# pass 4\n# fail 0\n== Node 24.11.1\nℹ pass 4\nℹ fail 0\n")
    for name in ("workload", "customer-month"):
        (out / name).mkdir()
        (out / name / "run.json").write_text(json.dumps(
            {"status": "succeeded", "run_bundle_wall_us": 1000000, "peak_rss_after_delivery_bytes": 2**20}))
    return out


def qualify(path):
    return subprocess.run([sys.executable, str(SCRIPT), str(path)], capture_output=True, text=True)


class Qualify(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.out = evidence(self.root)

    def refused(self, needle):
        done = qualify(self.out)
        self.assertNotEqual(done.returncode, 0)
        self.assertEqual(done.stdout, "")
        self.assertIn(needle, done.stderr)

    def test_a_complete_run_is_recorded_without_the_host_name(self):
        done = qualify(self.out)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertNotIn("somehost", done.stdout)
        self.assertIn("| SQLite | supported |" + " passed (1) |" * len(ABIS), done.stdout)
        self.assertIn("| PostgreSQL | experimental |" + " skipped |" * len(ABIS), done.stdout)
        self.assertIn("- Node 22.16.0: 4 tests passed", done.stdout)
        self.assertIn("- Node 24.11.1: 4 tests passed", done.stdout)

    def test_each_dataframe_library_is_recorded_by_itself(self):
        for abi in ABIS:
            log = self.out / f"{abi}-clean-install.txt"
            text = log.read_text()
            for reason in (NO_ARROW, NO_PANDAS):
                text = text.replace(f"skipped '{reason}'", "ok")
            log.write_text(text.replace("(skipped=4)", "(skipped=2)"))
        done = qualify(self.out)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("| Parquet, Arrow IPC, arrow_table | experimental |" + " passed (1) |" * len(ABIS), done.stdout)
        self.assertIn("| arrow_table from pandas | experimental |" + " passed (1) |" * len(ABIS), done.stdout)
        self.assertIn("| arrow_table from Polars | experimental |" + " skipped |" * len(ABIS), done.stdout)
        self.assertIn(f"| `{POLARS}` | {', '.join(ABIS)} | {NO_POLARS} |", done.stdout)
        self.assertNotIn(f"`{PANDAS}`", done.stdout)

    def test_a_frame_test_that_is_gone_or_skipped_for_another_reason_is_not_recorded(self):
        log = self.out / "cp313-cp313-clean-install.txt"
        text = log.read_text()
        for reason in ("", "disabled after a regression", NO_POLARS):
            log.write_text(text.replace(NO_PANDAS, reason))
            self.refused(f"unexplained or unsupported skip: {PANDAS}")
        log.write_text(text.replace(PANDAS, PANDAS + "_unrelated"))
        self.refused(f"unexplained or unsupported skip: {PANDAS}_unrelated")
        log.write_text(text.replace(PANDAS, PANDAS + "_unrelated").replace(f"skipped '{NO_PANDAS}'", "ok")
                       .replace("(skipped=4)", "(skipped=3)"))
        self.refused("no installed-wheel test checks arrow_table from pandas")

    def test_a_skip_that_is_not_listed_as_a_whole_test_is_not_recorded(self):
        class Skips(unittest.TestCase):
            def test_quoted(self):
                self.skipTest("can't load the fixture")

            def test_part(self):
                with self.subTest(source="csv"):
                    self.skipTest("disabled")
        log = self.out / "cp312-cp312-clean-install.txt"
        text = log.read_text()
        for name in ("test_quoted", "test_part"):
            shown = io.StringIO()
            unittest.TextTestRunner(shown, verbosity=2).run(Skips(name))
            [line] = [line for line in shown.getvalue().splitlines() if "... skipped" in line]
            log.write_text(line + "\n" + text.replace("(skipped=4)", "(skipped=5)"))
            self.refused("ended with OK (skipped=5), but shows 4 skipped tests")
        log.write_text(text.replace("(skipped=4)", "(skipped=4, expected failures=1)"))
        self.refused("expected failures=1")

    def test_a_failed_job_is_not_recorded(self):
        summary = self.out / "summary.txt"
        summary.write_text(summary.read_text().replace("node pass", "node fail"))
        self.refused("job node did not pass")

    def test_a_changed_wheel_is_not_recorded(self):
        (self.out / "dist" / "iresiphi-0.1.1-cp313-cp313-manylinux_2_28_x86_64.whl").write_bytes(b"rebuilt")
        self.refused("does not match SHA256SUMS")

    def test_a_supported_source_that_was_skipped_is_not_recorded(self):
        log = self.out / "cp312-cp312-clean-install.txt"
        log.write_text(log.read_text().replace("(python_files.Files.test_an_xlsx_sheet) ... ok",
                                               "(python_files.Files.test_an_xlsx_sheet) ... skipped 'no'")
                       .replace("(skipped=4)", "(skipped=5)"))
        self.refused("unexplained or unsupported skip: python_files.Files.test_an_xlsx_sheet")

    def test_a_failing_node_version_is_not_recorded(self):
        (self.out / "node.log").write_text("== Node 22.16.0\n# pass 3\n# fail 1\n== Node 24.11.1\nℹ pass 4\n")
        self.refused("the Node 22.16.0 suite did not pass")


if __name__ == "__main__":
    unittest.main()
