"""Reject incomplete local evidence and mismatched index responses."""
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import advisories
import qualify

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "release"))
import check_index
from check_index import verify


class Release(unittest.TestCase):
    def test_wrong_commit(self):
        with tempfile.TemporaryDirectory() as folder:
            evidence = Path(folder) / ("a" * 40)
            evidence.mkdir()
            (evidence / "summary.txt").write_text("commit " + "b" * 40 + "\n")
            with self.assertRaisesRegex(SystemExit, "commit differ"):
                qualify.summary(evidence)

    def test_quickstart(self):
        for outcomes in ({}, {"python_quickstart.Quickstart.test_the_guide_shows_exactly_what_it_prints": "skipped"}):
            with self.assertRaises(SystemExit):
                qualify.require_quickstart(outcomes, "cp312")

    def test_expiry(self):
        with patch.object(Path, "read_text", return_value="[example]\nuntil=2000-01-01"):
            with self.assertRaisesRegex(SystemExit, "expired"):
                advisories.exceptions(release=True)

    def test_index(self):
        names = [f"iresiphi-{check_index.version()}-{abi}-{abi}-{platform}.whl"
                 for abi in check_index.ABIS for platform in check_index.PLATFORMS]
        files = [{"filename": name, "digests": {"sha256": f"{number:064x}"}} for number, name in enumerate(names)]
        lines = [f"{item['digests']['sha256']}  dist/{item['filename']}" for item in files]
        verify(lines, {"urls": files})
        verify(lines, {"urls": files[:1]}, partial=True)
        verify(lines, {"urls": []}, partial=True)
        extra = files + [dict(files[0], filename="extra")]
        changed = [dict(files[0], digests={"sha256": "f" * 64}), *files[1:]]
        for broken, partial in ((files[:1], False), (extra, False), (changed, False), (extra, True), (changed, True)):
            with self.assertRaises(SystemExit):
                verify(lines, {"urls": broken}, partial)
        with self.assertRaisesRegex(SystemExit, "missing or unexpected wheels"):
            verify(lines[1:], {"urls": files[1:]})


if __name__ == "__main__":
    unittest.main()
