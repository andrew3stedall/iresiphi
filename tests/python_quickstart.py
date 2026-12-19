"""docs/quickstart.md, run as written against the installed wheel in an empty directory."""
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import python_support as support

SCRIPT = support.REPO / "examples" / "quickstart" / "quickstart.py"
DOC = support.REPO / "docs" / "quickstart.md"


class Quickstart(unittest.TestCase):
    def run_quickstart(self, environment):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory) / "work"
            done = subprocess.run([sys.executable, str(SCRIPT), str(work)], cwd=directory, env=environment,
                                  capture_output=True, text=True, timeout=300)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            return done.stdout

    def test_every_step_passes_and_prints_what_the_guide_shows(self):
        printed = self.run_quickstart(dict(os.environ))
        guide = DOC.read_text(encoding="utf-8")
        # The guide quotes the printed lines that do not hold a path or a hash.
        for line in printed.splitlines():
            if line.strip() and "hash" not in line and "/" not in line.replace("/lines/", ""):
                self.assertIn(line.rstrip(), guide, "docs/quickstart.md no longer shows this line")

    def test_the_saved_recipe_diff_does_not_need_git(self):
        environment = dict(os.environ, PATH="")
        printed = self.run_quickstart(environment)
        self.assertIn('+            "path": "unit_rate",', printed)


if __name__ == "__main__":
    unittest.main()
