"""The PyPI description (python/README.md): its example runs, and every link is absolute."""
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import python_support as support

DESCRIPTION = support.REPO / "python" / "README.md"


class PypiDescription(unittest.TestCase):
    def test_every_link_is_absolute(self):
        links = re.findall(r"\]\(([^)]+)\)", DESCRIPTION.read_text(encoding="utf-8"))
        self.assertTrue(links)
        self.assertEqual([link for link in links if not link.startswith("https://")], [])

    def test_the_example_runs(self):
        example = re.search(r"```python\n(.*?)```", DESCRIPTION.read_text(encoding="utf-8"), re.S).group(1)
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            (folder / "november").mkdir()
            (folder / "november" / "lines.csv").write_text(
                "invoice,line,service,weight,charge\nA1,1,EXP,10,25.00\nA1,2,STD,4,5.00\n")
            (folder / "november" / "rates.csv").write_text("service,per_kg\nEXP,2.50\nSTD,1.20\n")
            (folder / "example.py").write_text(example)
            done = subprocess.run([sys.executable, "example.py"], cwd=folder, capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertIn("'variance': Decimal('0.20')", done.stdout)
            self.assertTrue((folder / "review.iresiphi").exists())


if __name__ == "__main__":
    unittest.main()
