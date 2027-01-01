# 0.1.1 release rehearsal

`scripts/release/rehearse.sh` ran on the final candidate, `e44a46940d792a6349fa0b956d6a0836ea826ba4`
([final record](final-qualification.md)). It uploaded nothing. The record is in
`ci-artifacts/local/e44a46940d792a6349fa0b956d6a0836ea826ba4/release-rehearsal/`, which is not committed.

| Step | Result |
| --- | --- |
| Upload set | Exactly the four Linux x86_64 wheels. The sdist is left out. |
| Checksums | `SHA256SUMS` lists exactly the upload set, and `sha256sum -c --strict` passes for all four wheels. |
| `twine check --strict` 6.2.0 | Passed for all four wheels. |
| Contents | 14 files in each wheel: the package's Python files and type stub, one native module, `METADATA`, `WHEEL`, `RECORD`, `LICENSE`, `THIRD_PARTY_NOTICES.md` and the CycloneDX SBOM. No unexpected file, home-directory path, key or credential. The description has no relative links. |
| Offline install from a local index, CPython 3.12 to 3.15, pinned manylinux_2_28 image | Installed 0.1.1. The monthly files script from the candidate commit printed `status succeeded`. |
| CPython 3.11, free-threaded 3.14, free-threaded 3.15, PyPy 3.12, musl (Alpine) | Each found no matching distribution, as intended. |

The wheels it covers were built locally. The [go/no-go record](go-no-go.md) names the ones to upload.

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.1-cp312-cp312-manylinux_2_28_x86_64.whl` | `3ff3fdc7e013a41dffead0a784221724b89106862d462ba92e23fe056d467a3c` |
| `iresiphi-0.1.1-cp313-cp313-manylinux_2_28_x86_64.whl` | `f3ce09595cf4fca15506f41dac00c841468414074fe178d2a133c4f8dd9c9eba` |
| `iresiphi-0.1.1-cp314-cp314-manylinux_2_28_x86_64.whl` | `6d24c39f46a887a1a9aa30ca91dbf100b9fbf0ba8b7d79f4f2b8d322c5d5af37` |
| `iresiphi-0.1.1-cp315-cp315-manylinux_2_28_x86_64.whl` | `8e361d92a522b443ea4211c7aa0993428fac4e5d902447ed23fe478db4811425` |
