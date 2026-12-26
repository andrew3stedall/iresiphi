"""examples/quickstart/fpl.py on invented responses, without the network, and the pages that show it."""
import contextlib
import io
import json
import re
import runpy
import tempfile
import unittest
from decimal import Decimal
from unittest import mock
from urllib.error import URLError

import iresiphi as rsp

import python_support as support

SCRIPT = support.REPO / "examples" / "quickstart" / "fpl.py"
FPL = json.loads((support.REPO / "tests" / "fixtures" / "fpl.json").read_text(encoding="utf-8"))
ROOT = "https://fantasy.premierleague.com/api/"


def answer(responses=FPL["responses"]):
    """In place of ``urlopen``: the invented response of each endpoint."""
    def urlopen(url, timeout):
        assert url.startswith(ROOT) and url.endswith("/") and timeout
        return io.BytesIO(json.dumps(responses[url[len(ROOT):-1]]).encode())
    return mock.patch("urllib.request.urlopen", urlopen)


def printed(program):
    """What ``program`` prints, run in an empty directory where it leaves nothing."""
    out = io.StringIO()
    with tempfile.TemporaryDirectory() as folder, contextlib.chdir(folder), answer(), contextlib.redirect_stdout(out):
        program()
        assert not list(support.Path(folder).iterdir())
    return out.getvalue()


def block(page, language):
    return re.findall(rf"^```{language}\n(.*?)^```", (support.REPO / page).read_text(encoding="utf-8"), re.S | re.M)


class Fpl(unittest.TestCase):
    def script(self, responses=FPL["responses"]):
        with answer(responses):
            module = runpy.run_path(str(SCRIPT))
            return module["recipe"], module["fetch_all"]()

    def test_totals_and_rolling_averages_are_those_worked_out_by_hand(self):
        recipe, files = self.script()
        self.assertEqual(recipe.hash, FPL["hash"])
        with rsp.run(recipe, files) as result:
            totals = [[r["player"], r["team"], r["games"], r["points"], str(r["average"]), r["best"]]
                      for r in sorted(result.rows("totals"), key=lambda r: -r["points"])]
            rolling = sorted([r["player"], r["gw"], r["points"], r["rolling_3"], r["_status"]] for r in result.rows("rolling"))
        self.assertEqual(totals, FPL["expected"]["totals"])
        self.assertEqual(rolling, [[*row[:3], row[3] and Decimal(row[3]), row[4]] for row in FPL["expected"]["rolling"]])

    def test_points_equal_the_totals_the_api_states_beside_them(self):
        stated = {}
        for endpoint, response in FPL["responses"].items():
            for player in response["elements"] if endpoint.startswith("event/") else ():
                stated[player["id"]] = stated.get(player["id"], 0) + player["stats"]["total_points"]
        recipe, files = self.script()
        with rsp.run(recipe, files) as result:
            found = {row["player_id"]: row["points"] for row in result.rows("totals")}
        self.assertEqual({3: 0, **found}, stated)

    def test_the_script_and_the_pages_print_the_same(self):
        readme_program, = block("README.md", "python")
        readme_output, = block("README.md", "text")
        self.assertEqual(readme_program, SCRIPT.read_text(encoding="utf-8"))
        shown = printed(lambda: runpy.run_path(str(SCRIPT), run_name="__main__"))
        self.assertEqual(shown, readme_output)
        self.assertEqual(shown, block("docs/quickstart.md", "text")[0])

    def test_the_guide_shows_the_script(self):
        source = SCRIPT.read_text(encoding="utf-8")
        shown = block("docs/quickstart.md", "python")
        self.assertGreater(len(shown), 4)
        for part in shown:
            self.assertIn(part, source)

    def test_it_says_why_there_is_nothing_to_show(self):
        def stopped():
            with self.assertRaises(SystemExit) as raised:
                runpy.run_path(str(SCRIPT), run_name="__main__")
            return str(raised.exception)
        start = json.loads(json.dumps(FPL["responses"]))
        for event in start["bootstrap-static"]["events"]:
            event["finished"] = False
        with answer(start):
            self.assertIn("No gameweek of this season has finished yet", stopped())
        for error in (URLError("no route to host"), TimeoutError("timed out")):
            with mock.patch("urllib.request.urlopen", side_effect=error):
                self.assertRegex(stopped(), "Cannot reach the FPL API: .*(no route|timed out)")


if __name__ == "__main__":
    unittest.main()
