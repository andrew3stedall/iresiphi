#!/usr/bin/env python3
"""Replay the reviewed deliveries with an installed wheel, emitting verdicts only."""
import hashlib
import subprocess
import sys
import tempfile
from importlib.metadata import distribution
from pathlib import Path

# Pin the independent checkers, inputs and expected results together.
INVENTORY = "f873e3d4a971ee1ee6ccf0e7852dca65a88ee9ed497ed41c87f128ffbc50411d"
EDIT = "4a7c53348e1c78d0abc09e567f04f9c4ddc32535084a930addd8d485df6d9615"
RECIPES = {
    "author/out/freight_review.iresiphi": "eafd32400d18aec11a572098588434143fb85f33da1331ca94c26c1b72533db6",
    "author/out/freight_review_v2.iresiphi": "06563446c72bbc2155d076c5bf88088073fd0ac85bd2fe3c5df9da64c803f645",
    "author/out/support_targets.iresiphi": "3ec0c547651d29425a55d6e48474b3d93a60768e7eeef86980ba41e582d505be",
    "rerun/minimum.iresiphi": "99d16b3f4cc51961a753dbdb2bf56a869d7222ae686b1910a1ca4ace71ea4022",
}


def require(ok):
    if not ok:
        raise ValueError()


def replay(root):
    import iresiphi as rsp

    dist = distribution("iresiphi")
    require(Path(rsp.__file__).resolve() == dist.locate_file("iresiphi/__init__.py").resolve())
    require(Path(rsp.__file__).is_relative_to(sys.prefix) and dist.version == "0.1.1")
    inventory = (root / "SHA256SUMS").read_bytes()
    require(hashlib.sha256(inventory).hexdigest() == INVENTORY)
    for line in inventory.decode().splitlines():
        digest, name = line.split(maxsplit=1)
        require(hashlib.sha256((root / name).read_bytes()).hexdigest() == digest)
    for name, expected in RECIPES.items():
        with rsp.load(root / name) as recipe:
            require(recipe.hash == expected)
    print("Four saved recipes passed")

    def run(script, *args):
        return subprocess.run([sys.executable, "-I", root / script, *args], check=True,
                              capture_output=True, cwd=root).stdout

    result = run("check.py", root / "author", root / "gen3/expected")
    require(result.strip().endswith(b"ALL MATCH"))
    for case in ("freight-1", "freight-2", "freight-3", "ops-1", "ops-2"):
        require(sum(line.startswith(case.encode() + b" ") for line in result.splitlines()) == 1)
        print(case, "passed")

    folder = root / "gen3/freight/delivery-3"
    files = {name: rsp.csv(folder / f"{name}.csv") for name in ("carrier_y", "services", "rates")}
    files["carrier_x"] = rsp.json(folder / "carrier_x.json")
    with rsp.load(root / "author/out/freight_review.iresiphi") as recipe, tempfile.TemporaryDirectory() as temp:
        report = recipe.validate(files, data_checks="full")
        require(not report["valid"])
        errors = [c["diagnostic"]["code"] for c in report["checks"] if c["diagnostic"]]
        require(errors and errors[0] == "NULL_REQUIRED")
        try:
            rsp.run(recipe, files, destination=Path(temp) / "bundle")
        except rsp.IresiphiError as error:
            require(error.code == "NULL_REQUIRED" and not any(Path(temp).iterdir()))
        else:
            raise ValueError()
    print("Broken delivery refused in validation and execution")
    require(hashlib.sha256(run("check_rule_change.py", root)).hexdigest() == EDIT)
    print("Minimum charge edit passed")


if __name__ == "__main__":
    try:
        replay(Path(sys.argv[1]).resolve())
    except Exception:
        sys.exit("Replay failed")
