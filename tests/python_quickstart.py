"""docs/monthly-files.md, run as written against the installed wheel in an empty directory."""
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import python_support as support

SCRIPT = support.REPO / "examples" / "quickstart" / "quickstart.py"
DOC = support.REPO / "docs" / "monthly-files.md"


def shown():
    """The lines of every ```text block of the guide, in order."""
    blocks = re.findall(r"^```text\n(.*?)^```$", DOC.read_text(encoding="utf-8"), re.M | re.S)
    return [line for block in blocks for line in block.splitlines() if line.strip()]


class Quickstart(unittest.TestCase):
    def run_quickstart(self, environment):
        with tempfile.TemporaryDirectory() as directory:
            done = subprocess.run([sys.executable, str(SCRIPT), "work"], cwd=directory, env=environment,
                                  capture_output=True, text=True, timeout=300)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            return [line for line in done.stdout.splitlines() if line.strip()]

    def test_the_guide_shows_exactly_what_it_prints(self):
        self.assertEqual(shown(), self.run_quickstart(dict(os.environ)))

    def test_it_prints_the_same_without_git_or_with_unusual_git_settings(self):
        expected = shown()
        self.assertEqual(self.run_quickstart(dict(os.environ, PATH="")), expected)
        with tempfile.TemporaryDirectory() as home:
            settings = Path(home) / "gitconfig"
            settings.write_text("[commit]\n\tgpgsign = true\n[color]\n\tdiff = always\n"
                                "[diff]\n\texternal = false\n", encoding="utf-8")
            environment = dict(os.environ, GIT_CONFIG_GLOBAL=str(settings))
            self.assertEqual(self.run_quickstart(environment), expected)


if __name__ == "__main__":
    unittest.main()
