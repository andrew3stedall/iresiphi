"""The quickstart recipe over saved responses."""
import sys
from pathlib import Path

import iresiphi as rsp

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / "examples" / "quickstart"))
from fpl import recipe  # noqa: E402


def run(raw, out, policy=None):
    def responses(pattern):
        return rsp.json(sorted(raw.glob(pattern)))
    bootstrap = responses("*/bootstrap-static.json")
    rsp.run(recipe, {"players": bootstrap, "teams": bootstrap, "fixtures": responses("*/fixtures.json"),
                     "scores": responses("*/live/*.json")}, policy, destination=out)
