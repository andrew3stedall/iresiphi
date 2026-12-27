"""Stage only the release files and verify the resulting npm archive."""
import base64
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

FILES = set("""package.json README.md LICENSE THIRD_PARTY_NOTICES.md index.js runtime.js
iresiphi.node index.d.ts runtime.d.ts document.d.ts dist/authoring.js dist/authoring.d.ts
dist/files.js dist/files.d.ts""".split())


def check_binary(binary):
    text = subprocess.check_output(["readelf", "-dV", binary], text=True)
    print(text)
    needed = set(re.findall(r"Shared library: \[(.*?)\]", text))
    if not needed or needed - {"libc.so.6", "libgcc_s.so.1", "libm.so.6", "libpthread.so.0",
                               "libdl.so.2", "librt.so.1", "ld-linux-x86-64.so.2"}:
        sys.exit("unexpected shared libraries")
    versions = [tuple(map(int, v.split("."))) for v in re.findall(r"GLIBC_([0-9.]+)", text)]
    if not versions or max(versions) > (2, 28):
        sys.exit("unsupported glibc imports")


def pack(folder):
    source = Path("bindings/node")
    check_binary(folder / "iresiphi.node")
    manifest = json.loads((source / "package.json").read_text())
    if (manifest["name"] != "@iresiphi/node" or manifest["version"] != "0.1.0"
            or manifest["dependencies"] != {"lossless-json": "4.3.0"}
            or manifest["publishConfig"] != {"access": "public", "tag": "next"}
            or manifest["engines"]["node"] != "22.x || 24.x"
            or (manifest["os"], manifest["cpu"], manifest["libc"]) != (["linux"], ["x64"], ["glibc"])
            or set(manifest["scripts"]) - {"test", "typecheck", "build"}
            or set(manifest["files"]) != FILES - {"package.json"}):
        sys.exit("unexpected package contract")
    if (source / "LICENSE").read_bytes() != Path("LICENSE").read_bytes():
        sys.exit("licence mismatch")
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        (stage / "dist").mkdir()
        for name in FILES:
            shutil.copyfile((folder if name == "iresiphi.node" else source) / name, stage / name)
        result = subprocess.check_output(["npm", "pack", "--json", "--ignore-scripts",
                                          "--pack-destination", folder], cwd=stage)
        record, = json.loads(result)
        archive = folder / record["filename"]
        with tarfile.open(archive) as tar:
            if sorted(tar.getnames()) != sorted("package/" + name for name in FILES):
                sys.exit("unexpected archive contents")
            for entry in tar:
                if not entry.isfile() or tar.extractfile(entry).read() != (stage / entry.name[8:]).read_bytes():
                    sys.exit("archive differs from staged files")
        payload = archive.read_bytes()
        if record["integrity"] != "sha512-" + base64.b64encode(hashlib.sha512(payload).digest()).decode():
            sys.exit("npm integrity mismatch")
        record["sha256"] = hashlib.sha256(payload).hexdigest()
        record["binary_bytes"] = (folder / "iresiphi.node").stat().st_size
        (folder / "pack.json").write_text(json.dumps(record, indent=2) + "\n")
        print(record["sha256"], record["integrity"])


if __name__ == "__main__":
    pack(Path(sys.argv[1]).resolve())
