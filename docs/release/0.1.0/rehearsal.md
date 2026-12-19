# 0.1.0 release rehearsal

`scripts/release/rehearse.sh` ran on the final candidate,
`187775aeee3699bf976b004ffda27653745b9bea` ([final record](final-qualification.md)).
Nothing was uploaded. The record is in
`ci-artifacts/local/187775aeee3699bf976b004ffda27653745b9bea/release-rehearsal/`, which
is not committed.

| Step | Result |
| --- | --- |
| Upload set | Exactly the two wheels. The sdist is left out. |
| Checksums | `SHA256SUMS` lists exactly the upload set, and `sha256sum -c --strict` passes for both wheels. |
| `twine check --strict` 6.2.0 | Passed for both wheels. |
| Contents | 14 files in each wheel: the package's Python files and type stub, one native module, `METADATA`, `WHEEL`, `RECORD`, `LICENSE`, `THIRD_PARTY_NOTICES.md` and the CycloneDX SBOM. No unexpected file, home-directory path, key or credential. The description has no relative links. |
| Offline install from a local index, CPython 3.12 and 3.13, pinned manylinux_2_28 image | Installed 0.1.0. The quickstart from the candidate commit printed `status succeeded`. |
| CPython 3.11, CPython 3.14, free-threaded 3.14, PyPy 3.12, musl (Alpine) | Each found no matching distribution, as intended. |

The wheels it covers:

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl` | `5545edbee055f34c1e24a319087c89dd4d9fad7b038a9639df3d28c3a5030685` |
| `iresiphi-0.1.0-cp313-cp313-manylinux_2_28_x86_64.whl` | `2264066f17ea719b458d61ac55c5e358ab002a9c5d5c04fbf9fe0263c9884422` |
