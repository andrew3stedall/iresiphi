"""scripts/ci/qualify.py writes a record only for complete, passing evidence."""
import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import python_support as support

SCRIPT = support.REPO / "scripts" / "ci" / "qualify.py"
ABIS = ("cp312-cp312", "cp313-cp313")
TESTS = ["python_files.Files.test_each_file_type", "python_files.Files.test_an_xlsx_sheet",
         "python_sqlite.Sqlite.test_a_table", "python_quickstart.Quickstart.test_it_runs"]


def evidence(root: Path) -> Path:
    """The smallest evidence directory of a passing run."""
    sha = "0" * 40
    out = root / sha
    (out / "dist").mkdir(parents=True)
    (out / "audit").mkdir()
    (out / "summary.txt").write_text(f"commit {sha}\njobs rust wheels node\n"
                                     "Linux somehost 7.0.0 #1 SMP x86_64 GNU/Linux\n"
                                     "rust pass 1s\nwheels pass 2s\nnode pass 3s\n")
    (out / "build-image.json").write_text(json.dumps([{"RepoDigests": ["image@sha256:1"]}]))
    sums = []
    for abi in ABIS:
        wheel = out / "dist" / f"iresiphi-0.1.0-{abi}-manylinux_2_28_x86_64.whl"
        wheel.write_bytes(abi.encode())
        sums.append(f"{hashlib.sha256(wheel.read_bytes()).hexdigest()}  ci-artifacts/dist/{wheel.name}")
        (out / "audit" / f"{abi}-show.txt").write_text(
            'is consistent with the following platform tag: "manylinux_2_28_x86_64"\n')
        lines = [f"{case.rsplit('.', 1)[1]} ({case}) ... ok" for case in TESTS]
        lines += ["test_x (python_files.Files.test_columnar_sources_produce_the_csv_result) ... skipped 'needs PyArrow'",
                  "test_y (python_files.Files.test_postgres_rows_match_the_same_csv_recipe) ... skipped 'needs a server'",
                  "('glibc', '2.28')", f"Ran {len(TESTS) + 2} tests in 1s", "OK (skipped=2)"]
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
        self.assertIn("| SQLite | supported | passed (1) | passed (1) |", done.stdout)
        self.assertIn("| PostgreSQL | experimental | skipped | skipped |", done.stdout)
        self.assertIn("- Node 22.16.0: 4 tests passed", done.stdout)
        self.assertIn("- Node 24.11.1: 4 tests passed", done.stdout)

    def test_a_failed_job_is_not_recorded(self):
        summary = self.out / "summary.txt"
        summary.write_text(summary.read_text().replace("node pass", "node fail"))
        self.refused("job node did not pass")

    def test_a_changed_wheel_is_not_recorded(self):
        (self.out / "dist" / "iresiphi-0.1.0-cp313-cp313-manylinux_2_28_x86_64.whl").write_bytes(b"rebuilt")
        self.refused("does not match SHA256SUMS")

    def test_a_supported_source_that_was_skipped_is_not_recorded(self):
        log = self.out / "cp312-cp312-clean-install.txt"
        log.write_text(log.read_text().replace("(python_files.Files.test_an_xlsx_sheet) ... ok",
                                               "(python_files.Files.test_an_xlsx_sheet) ... skipped 'no'"))
        self.refused("XLSX is supported but its checks skipped")

    def test_a_failing_node_version_is_not_recorded(self):
        (self.out / "node.log").write_text("== Node 22.16.0\n# pass 3\n# fail 1\n== Node 24.11.1\nℹ pass 4\n")
        self.refused("the Node 22.16.0 suite did not pass")


if __name__ == "__main__":
    unittest.main()
