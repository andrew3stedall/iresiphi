# 0.1.0 go/no-go

Decision: **no-go until every gate below passes for the same wheels.** Nothing is
published while any gate is open.

Wheels covered: final candidate not yet frozen. Write their SHA-256 sums here from the
final qualification record. Every gate must name these same hashes.

| Gate | Evidence | Status |
| --- | --- | --- |
| Scope recorded before final qualification | [Decision 14, superseding resolution](../../spec/decision-14.md#superseding-resolution--010-distribution-2026-12-19) | Done |
| Final candidate qualified: all jobs, audited wheels, clean installs on glibc 2.28, supported sources checked on each wheel ([#203](https://github.com/andrew3stedall/iresiphi/issues/203)) | final-qualification.md | Open |
| Clean-install quickstart passes on each final wheel ([#204](https://github.com/andrew3stedall/iresiphi/issues/204)) | Quickstart column of the final record | Open |
| Two-workflow validation on a qualified wheel; rerun if the final candidate changes behavior it covers ([#205](https://github.com/andrew3stedall/iresiphi/issues/205)) | [Two-workflow validation](two-workflow-validation.md), on the pilot wheel; rerun its checks on the final wheel | Open |
| Release rehearsal on the final wheels: upload set, checksums, `twine check`, contents scan, offline installs, unsupported targets refused ([#206](https://github.com/andrew3stedall/iresiphi/issues/206)) | `release-rehearsal/` record | Open |
| The release commit changes nothing that goes into a wheel since the qualified commit ([step 3](../../release.md#3-go-or-no-go-and-the-release-commit)) | `git diff --stat` output | Open |
| Name `iresiphi` still free on PyPI just before upload | Check output and time | Open |
| Release notes and support matrix match the evidence | [notes.md](notes.md), [support.md](../../support.md) | Open |

Publishing follows [docs/release.md](../../release.md) from step 4.
