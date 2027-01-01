#!/usr/bin/env python3
"""Check the wheels of a release against their recorded SHA-256: the files beside the
record, or everything that PyPI or TestPyPI lists for the version."""
import argparse
import hashlib
import json
import tomllib
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import urlopen

ABIS = ("cp312", "cp313", "cp314", "cp315")
# One wheel for each ABI and platform. .github/workflows/wheels.yml builds them.
PLATFORMS = ("manylinux_2_28_x86_64", "manylinux_2_28_aarch64", "macosx_11_0_arm64", "win_amd64")
PYPROJECT = Path(__file__).resolve().parents[2] / "pyproject.toml"


def version():
    return tomllib.loads(PYPROJECT.read_text(encoding="utf-8"))["project"]["version"]


def recorded(lines):
    """The recorded digest of every wheel of the release, and of nothing else."""
    expected = {}
    for line in lines:
        digest, path = line.split()
        name = Path(path.lstrip("*")).name
        if name in expected:
            raise SystemExit("duplicate recorded wheel")
        expected[name] = digest
    wheels = {f"iresiphi-{version()}-{abi}-{abi}-{platform}.whl" for abi in ABIS for platform in PLATFORMS}
    if expected.keys() != wheels:
        raise SystemExit(f"missing or unexpected wheels: {sorted(expected.keys() ^ wheels)}")
    return expected


def verify(lines, answer, partial=False):
    """With `partial`, files may still be missing from the index, but none may differ."""
    expected = recorded(lines)
    actual = {item["filename"]: item["digests"]["sha256"] for item in answer["urls"]}
    if partial:
        expected = {name: digest for name, digest in expected.items() if name in actual}
    if actual != expected or len(answer["urls"]) != len(expected):
        raise SystemExit("release files or SHA-256 hashes differ")


def verify_files(record):
    expected = recorded(record.read_text(encoding="utf-8").splitlines())
    actual = {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in (record.parent / "dist").iterdir()}
    if actual != expected:
        raise SystemExit("files or SHA-256 hashes differ from the record")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("where", choices=["files", "test.pypi.org", "pypi.org"])
    parser.add_argument("record", type=Path)
    parser.add_argument("--partial", action="store_true", help="accept an index that lacks some of the wheels")
    args = parser.parse_args()
    if args.where == "files":
        verify_files(args.record)
    else:
        try:
            with urlopen(f"https://{args.where}/pypi/iresiphi/{version()}/json", timeout=30) as response:
                answer = json.load(response)
        except HTTPError as error:
            if error.code != 404 or not args.partial:
                raise SystemExit(f"{args.where} answered {error.code}")
            answer = {"urls": []}
        verify(args.record.read_text(encoding="utf-8").splitlines(), answer, args.partial)
    print(f"The wheels match the record ({args.where})")


if __name__ == "__main__":
    main()
