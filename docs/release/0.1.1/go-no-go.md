# 0.1.1 go/no-go

Decision: **go**, by the maintainer on 2026-12-30, for the wheels below. The
maintainer approved the upload to PyPI after TestPyPI held them and they installed from it.

Wheels covered, built from `e44a46940d792a6349fa0b956d6a0836ea826ba4` by [Wheels run 52527898021](https://github.com/andrew3stedall/iresiphi/actions/runs/52527898021):

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.1-cp312-cp312-macosx_11_0_arm64.whl` | `6ec70c0ff359e6c12f2211fc4b931d26d8995c4ddd6040c2968b87cfadc992e6` |
| `iresiphi-0.1.1-cp312-cp312-manylinux_2_28_aarch64.whl` | `1e4a52ee5a58d0a2e80dc2d7bf8d57a617651a9ee10a7b248c77266d4f99920c` |
| `iresiphi-0.1.1-cp312-cp312-manylinux_2_28_x86_64.whl` | `298187fd20e40f80a14b9929692d48b4ae6521551bf59d2b8698003cfeb97ccf` |
| `iresiphi-0.1.1-cp312-cp312-win_amd64.whl` | `866e6d015b299245d85418890fbc8250201cbdc465d18b2220870773f374a6ed` |
| `iresiphi-0.1.1-cp313-cp313-macosx_11_0_arm64.whl` | `cd94ec97f5ebabb91e182a5cea5a0208bb11cdc0267d7923f4c4ae114ea2da3e` |
| `iresiphi-0.1.1-cp313-cp313-manylinux_2_28_aarch64.whl` | `bf453896785a92493fd6978ff0e5b3dfde2d103b60ac98e1ad2d601d1f9457b2` |
| `iresiphi-0.1.1-cp313-cp313-manylinux_2_28_x86_64.whl` | `61aec5ce5e771ef5ef3a24d2a12065bd261abab76bf7ad732c719701073908c2` |
| `iresiphi-0.1.1-cp313-cp313-win_amd64.whl` | `b3e1773f75b27c23b2276b171c982f2fecab234694ce116312cc88cbe9267898` |
| `iresiphi-0.1.1-cp314-cp314-macosx_11_0_arm64.whl` | `b7e35b17ad7cc828f4249b805581c0c15358fd9260a8e8f5a0622dadf69c0a17` |
| `iresiphi-0.1.1-cp314-cp314-manylinux_2_28_aarch64.whl` | `4d2ec835bc8a0f2615d47ad84f19c9df9085dc02f31a8a1b342b838aeb1db5a9` |
| `iresiphi-0.1.1-cp314-cp314-manylinux_2_28_x86_64.whl` | `bd91368db011941053ef88a07a90097d28fc599d29bcab4a593f34703f87e3b3` |
| `iresiphi-0.1.1-cp314-cp314-win_amd64.whl` | `e2bf9781ac1e3854789e1de1d5d80d3f74d3d5b768bbe8b43436fb35afcafca7` |
| `iresiphi-0.1.1-cp315-cp315-macosx_11_0_arm64.whl` | `5055e4290cbf7f723e3ec2effd977e24a71bf4fef53df80e4ecd96f9924ab47c` |
| `iresiphi-0.1.1-cp315-cp315-manylinux_2_28_aarch64.whl` | `6c31128fc9ae00f39742f3d8e5e4d9182f32f7cd7c41684804aa7e3367be922d` |
| `iresiphi-0.1.1-cp315-cp315-manylinux_2_28_x86_64.whl` | `70ae0ffa800467277bab6f909d449632b4a29c7920f754b5b75313f95d1329e1` |
| `iresiphi-0.1.1-cp315-cp315-win_amd64.whl` | `58614b854f8df8b874c0b114094a14d0ca0d611c863c9f6b1907cbcb260414f3` |

The local checks and the rehearsal ran on Linux x86_64 wheels built on another machine from
the same commit. They are different files, listed in
[final-qualification.md](final-qualification.md). They show that the commit passes.

| Gate | Evidence | Status |
| --- | --- | --- |
| Scope recorded | That of 0.1.0: [Decision 14](../../spec/decision-14.md#superseding-resolution-010-python-versions-2026-12-29), last two resolutions | Done |
| Commit qualified: all jobs, audited wheels, clean installs on glibc 2.28, supported sources checked on each local wheel | [final-qualification.md](final-qualification.md): audit, rust, wheels and node pass; 193 installed-wheel tests per wheel, 4 skipped (experimental sources) | Done |
| Quickstart passes on each local wheel | Quickstart column of the final record, and the offline installs of the rehearsal | Done |
| Release rehearsal | [rehearsal.md](rehearsal.md) | Done |
| Every wheel to upload built and tested on its platform | [Wheels run](https://github.com/andrew3stedall/iresiphi/actions/runs/52527898021): the Python suite passed for all 16 | Done |
| A SQLite database with an unfinished write is refused, which 0.1.0 did not do | `test_a_database_that_is_being_written_is_refused` in the Python suite, which passed for all 16 wheels | Done |
| Both workflows replayed on the Linux x86_64 wheels to upload | [replay.md](replay.md): every case passed on all four | Done |
| Release safeguards ([#370](https://github.com/andrew3stedall/iresiphi/issues/370)) checked again | The checks passed on the four Linux x86_64 wheels to upload and on the Node addon of the commit, on Node 22.16.0 and 24.11.1 | Done |
| TestPyPI holds these files, and they install from it | [Publish run 52541115453](https://github.com/andrew3stedall/iresiphi/actions/runs/52541115453): the hashes match, and all 16 install checks passed | Done |
| The release commit changes only release records and install lines since `e44a469` ([step 3](../../release.md#3-go-or-no-go-and-the-release-commit)) | `git diff --stat e44a469`: only `docs/release/0.1.1/` | Done |
| Name `iresiphi` still free on PyPI just before upload | `pypi.org/pypi/iresiphi/json` returned 404 just before the approval | Done |
| PyPI holds these files, and they install from it | [Publish run 52547422710](https://github.com/andrew3stedall/iresiphi/actions/runs/52547422710): the hashes match, and all 16 install checks passed. Three macOS checks needed reruns because GitHub had no runner for them: 3.15 passed on attempt 2, 3.12 on attempt 3 and 3.13 on attempt 5 | Done |

The Linux ARM64, macOS and Windows wheels are experimental. Only the Python suite and the
install check of the publish workflow cover them.
