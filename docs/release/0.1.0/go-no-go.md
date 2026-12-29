# 0.1.0 go/no-go

**Withdrawn on 2026-12-29, before PyPI.** These wheels can read a SQLite database in the middle
of a write and give uncommitted values. [0.1.1](../0.1.1/README.md) replaces them.

The decision below was made before that was found.

Decision: **go on the evidence for the wheels below.** The maintainer approves the upload
on GitHub. The wheels are on TestPyPI. Nothing is on PyPI.

Wheels covered, built from `6bb2c52fb7966a5924f5015fffab247cefeb3fa6` by [Wheels run 52427092352](https://github.com/andrew3stedall/iresiphi/actions/runs/52427092352):

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.0-cp312-cp312-macosx_11_0_arm64.whl` | `1b13ddc445ccf7bf943c2abe1c7dedb2d0b10b245ccb57c1e04ae7c2ab9ef387` |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_aarch64.whl` | `c08cf3efbc4de89184577be5f7d501e223a8a2ee0e686f7547b041d1693a2e93` |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl` | `e3c4ee403f1a4d3937c93fbe321c0f1e47ae9591b88baed66b42f801cf99056c` |
| `iresiphi-0.1.0-cp312-cp312-win_amd64.whl` | `4cf7388ab159cc4f8c10c10b6535346ad9ec19c994adce5e5a2911d1a0cfaeba` |
| `iresiphi-0.1.0-cp313-cp313-macosx_11_0_arm64.whl` | `ae4fd9bc406e189518bb7a0d98572444ce3578b54fe05e829b11f49d808b8179` |
| `iresiphi-0.1.0-cp313-cp313-manylinux_2_28_aarch64.whl` | `e56bd48576b0b27c9896a3dc12a553e16260dc5a36b6c660cc9a9663be756505` |
| `iresiphi-0.1.0-cp313-cp313-manylinux_2_28_x86_64.whl` | `c3976d8f7700234f0f9e0216c038249966438da60d77ff593c9f3401d6bacd7d` |
| `iresiphi-0.1.0-cp313-cp313-win_amd64.whl` | `db683ef6055397bc5b303d0824aa12804bc222f44c9ce02aad5f5a1219894f4f` |
| `iresiphi-0.1.0-cp314-cp314-macosx_11_0_arm64.whl` | `e9be2b508a50de7d2c86f1fc25184f7abb97c016b9268c80de5c15a2f63b2ad7` |
| `iresiphi-0.1.0-cp314-cp314-manylinux_2_28_aarch64.whl` | `b57eef91a605a808a4e0832986107c40b125eb7753a8357db4b9590c5758bcd8` |
| `iresiphi-0.1.0-cp314-cp314-manylinux_2_28_x86_64.whl` | `c0a20c128a4ab07fd6040b549976e7a5d9df126c6738675446d10e77f06913c3` |
| `iresiphi-0.1.0-cp314-cp314-win_amd64.whl` | `7c8496eaa6ff4d3f1b48579c44a7b516a1b6237f595c25113eb68ff81bcd5b50` |
| `iresiphi-0.1.0-cp315-cp315-macosx_11_0_arm64.whl` | `f0e386ac4b69fc0889e3a0c34cff5ebc9624f06caf45b1c685809ef78816e532` |
| `iresiphi-0.1.0-cp315-cp315-manylinux_2_28_aarch64.whl` | `b2d75cf4fb770ad40f520386ac2da0a78c2f903ed6ef235c68084cbbed662a58` |
| `iresiphi-0.1.0-cp315-cp315-manylinux_2_28_x86_64.whl` | `c7daa6124eaaa7d3a2e09a705e9c16ef50d6d797743855ad170329bf5076b6ac` |
| `iresiphi-0.1.0-cp315-cp315-win_amd64.whl` | `9ff3a48270250b09903eaccb59f5cf423ca170832bc9661eb016fb8c02e560d8` |

The local checks and the rehearsal ran on Linux x86_64 wheels built on another machine from
the same commit. They are different files, listed in
[final-qualification.md](final-qualification.md). They show that the commit passes. The
other gates below name the wheels above.

| Gate | Evidence | Status |
| --- | --- | --- |
| Scope recorded | [Decision 14](../../spec/decision-14.md#superseding-resolution-010-python-versions-2026-12-29), last two resolutions | Done |
| Commit qualified: all jobs, audited wheels, clean installs on glibc 2.28, supported sources checked on each local wheel | [final-qualification.md](final-qualification.md): audit, rust, wheels and node pass; 192 installed-wheel tests per wheel, 4 skipped (experimental sources) | Done |
| Quickstart passes on each local wheel | Quickstart column of the final record, and the offline installs of the rehearsal | Done |
| Release rehearsal | [rehearsal.md](rehearsal.md): upload set, checksums, `twine check`, contents, offline installs, and 5 unsupported targets refused | Done |
| Every wheel to upload built and tested on its platform | [Wheels run](https://github.com/andrew3stedall/iresiphi/actions/runs/52427092352): the Python suite passed for all 16. The macOS job ran in a second attempt, because no machine was free for the first | Done |
| Both workflows replayed on the Linux x86_64 wheels to upload | [replay.md](replay.md): every case passed on all four | Done |
| Release safeguards ([#370](https://github.com/andrew3stedall/iresiphi/issues/370)) checked again | The checks passed on the four Linux x86_64 wheels to upload and on the Node addon of the commit, on Node 22.16.0 and 24.11.1 | Done |
| TestPyPI holds these files, and they install from it | [Publish run](https://github.com/andrew3stedall/iresiphi/actions/runs/52447809651): hashes match, and the monthly files script ran on all four platforms with each Python version | Done |
| Every release blocker of [#371](https://github.com/andrew3stedall/iresiphi/issues/371) closed | [#370](https://github.com/andrew3stedall/iresiphi/issues/370) was the last one, closed on 2026-12-29 | Done |
| The release commit changes only release records and install lines since `6bb2c52` ([step 3](../../release.md#3-go-or-no-go-and-the-release-commit)) | `git diff --stat 6bb2c52`: only `docs/release/0.1.0/`, `README.md` and `docs/quickstart.md` | Done |
| Name `iresiphi` still free on PyPI just before upload | It returned 404 on 2026-12-29 at 05:38 UTC | Done |

The Linux ARM64, macOS and Windows wheels are experimental. Only the Python suite and the
install check ran on them.

Publishing follows [docs/release.md](../../release.md) from step 4.
