#!/usr/bin/env python3
"""Collect complete licence texts of everything the release artifacts link, offline."""
import tomllib
import argparse
import json
import subprocess
from pathlib import Path

# Every wheel carries the same notices, so they cover all platforms that have one
# (.github/workflows/wheels.yml). The Node addon is built for Linux x86-64 only.
NODE_TARGETS = {"x86_64-unknown-linux-gnu": "Linux x86-64"}
WHEEL_TARGETS = NODE_TARGETS | {"aarch64-unknown-linux-gnu": "Linux ARM64", "aarch64-apple-darwin": "macOS ARM64",
                                "x86_64-pc-windows-msvc": "Windows x86-64"}


def metadata(extra, targets):
    platforms = [argument for target in targets for argument in ("--filter-platform", target)]
    command = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1", *platforms, *extra]
    return json.loads(subprocess.run(command, check=True, capture_output=True, text=True).stdout)


def proc_macro(package):
    return any("proc-macro" in target["kind"] for target in package["targets"])


def walk(meta):
    """Package ids reachable from the root, with how each is needed."""
    by_id = {p["id"]: p for p in meta["packages"]}
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    root = meta["resolve"]["root"]
    kinds = {}
    stack = [(root, "normal")]
    while stack:
        package, kind = stack.pop()
        previous = kinds.get(package)
        if previous == "normal" or previous == kind:
            continue
        kinds[package] = "normal" if "normal" in (previous, kind) else kind
        for dep in nodes[package]["deps"]:
            dep_kinds = {k["kind"] or "normal" for k in dep["dep_kinds"]}
            dep_kinds.discard("dev")
            for dep_kind in dep_kinds:
                # Anything only a build script or proc macro needs is build-time.
                compile_time = "build" in (dep_kind, kinds[package]) or proc_macro(by_id[dep["pkg"]])
                stack.append((dep["pkg"], "build" if compile_time else "normal"))
    kinds.pop(root)
    return kinds


PREFIXES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "UNLICENSE", "NOTICE")


def generate(node):
    root = Path("bindings/node") if node else Path(".")
    targets = NODE_TARGETS if node else WHEEL_TARGETS
    features = [] if node else ["--features", "python,pdf"]
    meta = metadata(["--manifest-path", str(root / "Cargo.toml"), *features], targets)
    locked = tomllib.loads((root / "Cargo.lock").read_text())["package"]
    checksums = {(p["name"], p["version"]): p.get("checksum") for p in locked}
    usage = walk(meta)
    sources = json.loads(Path("third_party/sources.json").read_text())
    local = Path("third_party/licenses")
    listed = {name for name, item in sources.items() if item["source"].startswith("https://")}
    if {p.name for p in local.iterdir()} != listed:
        raise SystemExit("missing or unexpected third-party licence")
    texts = {}
    missing = []

    def include(label, content):
        if not content.strip():
            raise SystemExit(f"empty licence: {label}")
        texts.setdefault(content, []).append(label)

    lines = ["# Third-party notices", "", f"Linked dependencies for {', '.join(targets.values())}.", "",
             "For MIT OR Apache-2.0 we use Apache-2.0. For other alternatives we use",
             "the first with a complete text. All supplied texts follow.", ""]
    for package in sorted(meta["packages"], key=lambda p: (p["name"], p["version"])):
        if usage.get(package["id"]) != "normal" or package["name"] == "iresiphi":
            continue
        name, version = package["name"], package["version"]
        label = f"{name} {version}"
        folder = Path(package["manifest_path"]).parent
        files = {p for p in folder.iterdir() if p.is_file() and p.name.upper().startswith(PREFIXES)}
        if package["license_file"]:
            files.add(folder / package["license_file"])
        lines.append(f"- {label} — {package['license'] or package['license_file']}")
        if name in sources:
            item = sources[name]
            if (item["version"], item["checksum"]) != (version, checksums[name, version]):
                raise SystemExit(f"review licence source for {label}")
            source = item["source"]
            lines.append(f"  Source: {source}")
            if name == "libsqlite3-sys":
                # SQLite's public-domain dedication is embedded in the amalgamation.
                notice = (folder / source).read_bytes().split(b"Begin file sqliteInt.h", 1)[1]
                notice = notice[notice.index(b"/*\n"):]
                include(label + " SQLite", notice[:notice.index(b"*/\n")+2])
            else:
                files.add(local / name if name in listed else folder / source)
        if not files:
            missing.append(label)
        for path in sorted(files):
            include(f"{label} ({path.name})", path.read_bytes())
    if missing:
        raise SystemExit(f"missing licences: {missing}")
    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
    include("Rust standard library (COPYRIGHT-library.html)",
            (sysroot / "share/doc/rust/COPYRIGHT-library.html").read_bytes())
    content = bytearray(("\n".join(lines) + "\n").encode())
    for body, owners in texts.items():
        content.extend(("\n## " + ", ".join(owners) + "\n\n````text\n").encode())
        content.extend(body)
        content.extend(b"\n````\n")
    return bytes(content)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    folder = Path("bindings/node") if args.node else Path(".")
    output = args.output or folder / "THIRD_PARTY_NOTICES.md"
    result = generate(args.node)
    if args.check:
        if output.read_bytes() != result:
            raise SystemExit(f"{output} is out of date")
    else:
        output.write_bytes(result)


if __name__ == "__main__":
    main()
