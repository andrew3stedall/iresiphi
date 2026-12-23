# 0.1.0 go/no-go

Decision: **go on the evidence for the wheels below.** Publishing still waits for the
maintainer to make the release commit and check the name, which are the two
publish-time gates, and to decide to upload. Nothing has been published.

Wheels covered, built from `187775aeee3699bf976b004ffda27653745b9bea`. Every gate below
refers to these hashes:

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl` | `5545edbee055f34c1e24a319087c89dd4d9fad7b038a9639df3d28c3a5030685` |
| `iresiphi-0.1.0-cp313-cp313-manylinux_2_28_x86_64.whl` | `2264066f17ea719b458d61ac55c5e358ab002a9c5d5c04fbf9fe0263c9884422` |

| Gate | Evidence | Status |
| --- | --- | --- |
| Scope recorded before final qualification | [Decision 14, superseding resolution](../../spec/decision-14.md#superseding-resolution-010-distribution-2026-12-19) | Done |
| Final candidate qualified: all jobs, audited wheels, clean installs on glibc 2.28, supported sources checked on each wheel ([#203](https://github.com/andrew3stedall/iresiphi/issues/203)) | [final-qualification.md](final-qualification.md): rust, wheels and node pass; 133 installed-wheel tests per wheel, 2 skipped (experimental) | Done |
| Clean-install quickstart passes on each final wheel ([#204](https://github.com/andrew3stedall/iresiphi/issues/204)) | Quickstart column of the final record: passed on cp312 and cp313; it passed again in the rehearsal's offline installs | Done |
| Two-workflow validation on a qualified wheel, rerun on the final wheel ([#205](https://github.com/andrew3stedall/iresiphi/issues/205)) | [two-workflow-validation.md](two-workflow-validation.md): every output matched on the pilot wheel, and again on the final cp312 wheel, with the same recipe hashes | Done |
| Release rehearsal on the final wheels ([#206](https://github.com/andrew3stedall/iresiphi/issues/206)) | [rehearsal.md](rehearsal.md): upload set, checksums, `twine check`, contents, offline installs and 5 unsupported targets refused | Done |
| Release notes and support matrix match the evidence | [notes.md](notes.md), [support.md](../../support.md) | Needs refresh (code and docs changed since `187775a`; see `notes.md`) |
| The release commit changes nothing that goes into a wheel since `187775a` ([step 3](../../release.md#3-go-or-no-go-and-the-release-commit)) | `git diff --stat` output, at publish time (a new candidate commit must be qualified if shipping post-`187775a` changes) | Open: publish time |
| Name `iresiphi` still free on PyPI just before upload. It was free on 2026-12-19 at 04:44 UTC. | Check output and time | Open: publish time |

Publishing follows [docs/release.md](../../release.md) from step 3.
