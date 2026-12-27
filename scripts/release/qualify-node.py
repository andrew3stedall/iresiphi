#!/usr/bin/env python3
"""Install a pinned archive outside the checkout and compare with a pinned Python baseline."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from replay import INVENTORY, require

IMAGE = "quay.io/pypa/manylinux_2_28_x86_64@sha256:9555ba6c479fa69a2aa80ad1dc57154a60d562b19df159361d9379a02beb1e36"
TEST = """
set -eu
export PATH=/node/bin:$PATH
cp -r /consumer /tmp/suite
cd /tmp/suite/bindings/node
node -e "require('assert').strictEqual(process.versions.node, process.env.VERSION)"
npm ci --offline --cache /tmp/suite/cache --ignore-scripts --engine-strict --no-audit --no-fund
node --input-type=module <<'JS'
import rsp from '@iresiphi/node';
import assert from 'node:assert/strict';
assert.equal(process.report.getReport().header.glibcVersionRuntime, '2.28');
assert.equal(import.meta.resolve('@iresiphi/node'), 'file://' + process.cwd() + '/node_modules/@iresiphi/node/index.js');
assert.equal(typeof rsp.run, 'function');
JS
node_modules/.bin/tsc -p tsconfig.json
node_modules/.bin/tsc -p tsconfig.examples.json
node --test test/*.test.js
node consumer.cjs
"""


def stage(root):
    source = Path("bindings/node")
    dest = root / source
    dest.mkdir(parents=True)
    shutil.copy("README.md", root)
    shutil.copytree("tests/fixtures", root / "tests/fixtures")
    for folder in ("test", "examples"):
        shutil.copytree(source / folder, dest / folder)
    for name in ("tsconfig.json", "tsconfig.examples.json", "package.json", "package-lock.json"):
        shutil.copy(source / name, dest)
    for name in ("package.json", "package-lock.json"):
        path = dest / name
        data = json.loads(path.read_text())
        data["name"] = "consumer"
        if "packages" in data:
            data["packages"][""]["name"] = "consumer"
        data.pop("exports", None)
        path.write_text(json.dumps(data))
    for path in (dest / "test").glob("*.*s"):
        source = path.read_text().replace("'..'", "'@iresiphi/node'")
        source = source.replace("fs.symlinkSync(process.cwd(),", "fs.symlinkSync(path.dirname(require.resolve('@iresiphi/node')),")
        path.write_text(source)
    shutil.copy("scripts/release/consumer.cjs", dest)


def prepare(root, archive, node):
    # Only the locked public dependencies need network access. Keep the data
    # and baseline out of this step, then run both consumers offline.
    dest = root / "bindings/node"
    shutil.copy(archive, dest / "archive.tgz")
    env = dict(os.environ, PATH=f"{node}/bin:" + os.environ["PATH"])
    for command in (["install", "./archive.tgz"], ["ci"]):
        subprocess.run(["npm", *command, "--cache", root / "cache", "--no-audit",
                        "--no-fund", "--ignore-scripts", "--engine-strict"],
                       cwd=dest, env=env, check=True)
    shutil.rmtree(dest / "node_modules")


def qualify(args):
    archive = args.archive.resolve()
    record = json.loads((archive.parent / "pack.json").read_text())
    require(record["filename"] == archive.name and record["id"] == "@iresiphi/node@0.1.0")
    payload = archive.read_bytes()
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(payload).digest()).decode()
    require(hashlib.sha256(payload).hexdigest() == args.sha256 == record["sha256"])
    require(integrity == record["integrity"])
    require(hashlib.sha256(args.baseline.read_bytes()).hexdigest() == args.baseline_sha256)
    inventory = (args.data / "SHA256SUMS").read_bytes()
    require(hashlib.sha256(inventory).hexdigest() == INVENTORY)
    for line in inventory.decode().splitlines():
        digest, name = line.split(maxsplit=1)
        require(hashlib.sha256((args.data / name).read_bytes()).hexdigest() == digest)
    print("DRY RUN" if args.dry_run else "Release check", args.sha256, integrity, args.baseline_sha256, IMAGE, flush=True)
    cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")) / "iresiphi-ci/node"
    with tempfile.TemporaryDirectory() as tmp:
        stage(Path(tmp))
        prepare(Path(tmp), archive, cache / "node-v22.16.0-linux-x64")
        for version in ("22.16.0", "24.11.1"):
            node = cache / f"node-v{version}-linux-x64"
            print("Node", version, flush=True)
            subprocess.run(["docker", "run", "--rm", "--network", "none", "-e", f"VERSION={version}",
                            "-v", f"{node}:/node:ro", "-v", f"{tmp}:/consumer:ro",
                            "-v", f"{args.data.resolve()}:{args.data.resolve()}:ro", "-e", f"DATA={args.data.resolve()}",
                            "-v", f"{args.baseline.resolve()}:/baseline.json:ro",
                            IMAGE, "bash", "-c", TEST], check=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("archive", type=Path)
    parser.add_argument("sha256")
    parser.add_argument("data", type=Path)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("baseline_sha256")
    parser.add_argument("--dry-run", action="store_true")
    qualify(parser.parse_args())
