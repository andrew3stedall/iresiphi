#!/usr/bin/env python3
"""Capture installed Python results privately for the packed Node comparison."""
import hashlib
import json
from pathlib import Path
import sys
import tempfile

import iresiphi as rsp
from replay import RECIPES, replay


def capture(root, output):
    replay(root)
    cases = []
    for group, recipe, inputs in [
        ("freight", "freight_review", ["carrier_x.json", "carrier_y.csv", "services.csv", "rates.csv"]),
        ("ops", "support_targets", ["accounts.csv", "calendar.csv", "tickets.ndjson", "targets.csv"]),
    ]:
        saved = f"author/out/{recipe}.iresiphi"
        with rsp.load(root / saved) as handle:
            for number in (1, 2):
                folder = f"author/{group}/delivery-{number}"
                files = {Path(f).stem: getattr(rsp, Path(f).suffix[1:])(root / folder / f) for f in inputs}
                with tempfile.TemporaryDirectory() as tmp:
                    dest = Path(tmp) / "bundle"
                    with rsp.run(handle, files, destination=dest) as result:
                        cases.append(dict(saved=saved, hash=RECIPES[saved], folder=folder,
                                          inputs=inputs, status=result.status, tables=rsp.read_bundle(dest)))
    payload = json.dumps(cases, default=str, sort_keys=True).encode()
    with output.open("xb") as stream:
        stream.write(payload)
    print("Python 0.1.0 baseline", hashlib.sha256(payload).hexdigest())


if __name__ == "__main__":
    try:
        capture(Path(sys.argv[1]).resolve(), Path(sys.argv[2]))
    except Exception:
        sys.exit("Python baseline failed")
