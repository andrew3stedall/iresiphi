# 0.1.0 release rehearsal

`scripts/release/rehearse.sh` ran on the final candidate, `6bb2c52fb7966a5924f5015fffab247cefeb3fa6`
([final record](final-qualification.md)). It uploaded nothing. The record is in
`ci-artifacts/local/6bb2c52fb7966a5924f5015fffab247cefeb3fa6/release-rehearsal/`, which is not committed.

| Step | Result |
| --- | --- |
| Upload set | Exactly the four Linux x86_64 wheels. The sdist is left out. |
| Checksums | `SHA256SUMS` lists exactly the upload set, and `sha256sum -c --strict` passes for all four wheels. |
| `twine check --strict` 6.2.0 | Passed for all four wheels. |
| Contents | 14 files in each wheel: the package's Python files and type stub, one native module, `METADATA`, `WHEEL`, `RECORD`, `LICENSE`, `THIRD_PARTY_NOTICES.md` and the CycloneDX SBOM. No unexpected file, home-directory path, key or credential. The description has no relative links. |
| Offline install from a local index, CPython 3.12 to 3.15, pinned manylinux_2_28 image | Installed 0.1.0. The monthly files script from the candidate commit printed `status succeeded`. |
| CPython 3.11, free-threaded 3.14, free-threaded 3.15, PyPy 3.12, musl (Alpine) | Each found no matching distribution, as intended. |

The wheels it covers were built locally. The [go/no-go record](go-no-go.md) names the ones to upload.

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl` | `05dfa3909b86381118b596943be79f79c65605235cd12f52a0e960c8180e8301` |
| `iresiphi-0.1.0-cp313-cp313-manylinux_2_28_x86_64.whl` | `39ae5c053162989e70c575bd62e34dd306f8e919d6e8aa418c0ae943e302706e` |
| `iresiphi-0.1.0-cp314-cp314-manylinux_2_28_x86_64.whl` | `00c817eb0bd544f6005812ea534f618de7dcf1eaf244156067bbce21205549d7` |
| `iresiphi-0.1.0-cp315-cp315-manylinux_2_28_x86_64.whl` | `b3dcd1193998896c5c0b07b75225b1a7957c3a51770a702dfb298c6594def62b` |
