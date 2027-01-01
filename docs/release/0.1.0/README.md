# 0.1.0 release candidates

**Withdrawn on 2026-12-29, before PyPI.** These wheels can read a SQLite database in the middle
of a write and give uncommitted values. [0.1.1](../0.1.1/README.md) replaces them.

[Release notes](notes.md) · [Go/no-go](go-no-go.md) · [How to release](../../release.md)

Each candidate is one frozen commit qualified as described in
[Qualifying a release candidate](../../ci.md#qualifying-a-release-candidate). A
record names the exact wheels and checksums that were qualified. Any other build is
a different artifact.

| Candidate | Commit | Record | Use |
| --- | --- | --- | --- |
| Pilot | `4828eaf99b84633bd266e546a4f9592c07d3a64b` | [pilot-qualification.md](pilot-qualification.md) | The wheel for the two-workflow validation ([#205](https://github.com/andrew3stedall/iresiphi/issues/205)) |
| Final | `6bb2c52fb7966a5924f5015fffab247cefeb3fa6` | [final-qualification.md](final-qualification.md), [rehearsal.md](rehearsal.md), [replay.md](replay.md) | The release candidate. [go-no-go.md](go-no-go.md) names the wheels to upload |

An earlier candidate, `187775a`, was qualified on 2026-12-19 and never published. Its records
are in the Git history of these pages.

## History: validation on the pilot wheel

[Two-workflow validation](two-workflow-validation.md): freight line review and
support minutes against regional targets, written by an author from outside the
project and checked against independently computed rows
([#205](https://github.com/andrew3stedall/iresiphi/issues/205)).

## History: pilot handoff

The pilot workflows ran on this wheel, checked against its recorded checksum before
it is installed:

| Wheel | SHA-256 |
| --- | --- |
| `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl` | `018d21d8f9ebda13bc43881ed934c966f38e007c4222595dffd826ae077df6cd` |

The cp313 wheel in the same record is qualified too, but the pilot doesn't use it.
Neither wheel is published. They stay in the local evidence directory
`ci-artifacts/local/4828eaf99b84633bd266e546a4f9592c07d3a64b/dist/`, which is not
committed.

## What the pilot record does not cover

- Parquet, Arrow IPC, `arrow_table` and PostgreSQL are experimental. Their
  installed-wheel checks were skipped and are recorded as skipped.
- The workload timings are single runs on one host, not a benchmark.
- Later changes. The final candidate was qualified on its own commit, and the workflows
  were [replayed](replay.md) on its wheels.
