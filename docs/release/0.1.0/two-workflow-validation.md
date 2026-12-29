# Two-workflow validation (0.1.0 pilot)

This is history: it covers the pilot wheel and an earlier candidate. The
[replay](replay.md) covers the wheels of the release.

This is the record for [#205](https://github.com/andrew3stedall/iresiphi/issues/205).
Two reporting workflows were written by someone outside the project, using only the
public documentation. They ran on the qualified pilot wheel and were checked against
results that were worked out separately.

## Setup

| | |
| --- | --- |
| Wheel | `iresiphi-0.1.0-cp312-cp312-manylinux_2_28_x86_64.whl`, SHA-256 `018d21d8f9ebda13bc43881ed934c966f38e007c4222595dffd826ae077df6cd`, from the [pilot record](pilot-qualification.md) (commit `4828eaf`), checked before it was installed |
| Environment | A fresh CPython 3.12 virtual environment holding only the wheel and DuckDB 2.0.1 |
| Author | An AI agent on a different model and provider from the maintainers' agent (Gemini Neon). It was given `README.md` and `docs/` from the qualified commit, the data and a written brief. It was told not to read the library's source, the examples, the expected results, or the generator that made them. |
| Reviewer | A second AI agent on another model (Claude Sonnet). It had the change diffs, `explain` output and the delivery, and was told not to run the recipe. |
| Data | Synthetic deliveries made for this check. The expected rows were computed from the brief's rules in plain Python without Iresiphi, and the author never saw them. The data and expected rows are kept outside the repository. |

The author and the reviewer were agents, not people. Their minutes measure how fast an
agent works and say nothing about how long the same work takes a person. What they
show is whether the public documentation is enough to finish the work, and where it
falls short.

## Workflows

**Freight line review.** Carrier X sends nested JSON (invoices holding lines). Carrier
Y sends a flat CSV that has no carrier column. A service mapping and dated rates
complete the inputs. The outputs are `lines`, one row per invoice line from both
carriers, and `carrier_period`, one row per carrier and month. The author made each
carrier its own output and stacked the two into `lines`.

**Support minutes against regional targets.** The inputs are tickets (NDJSON),
accounts, regional monthly targets and a calendar that is bound separately. The
outputs are `account_month`, one row for every account in every calendar month
including months with no tickets, with the region's target split across its accounts
by seats and the leftover cents assigned so the shares add up exactly; and `monthly`.
The calendar moves forward one month in delivery 2.

## Results

Each saved recipe was reopened and run again on the qualified wheel, and every row was
compared with the expected rows. Each output matched on identity, grain, values and
status.

| Workflow | Delivery | Recipe hash | Status | Matches expected rows |
| --- | --- | --- | --- | --- |
| Freight | 1 (November) | `eafd32400d18…` | `succeeded_with_unresolved` | Yes: 7 lines, 2 unpriced, each with its reason |
| Freight | 2 (December, new rate) | `eafd32400d18…` (same) | `succeeded` | Yes |
| Freight | 3 (carrier X moved `charge`) | `eafd32400d18…` | Failed, `NULL_REQUIRED` | Nothing was published |
| Freight | 3, after repair | `06563446c72b…` (new) | `succeeded` | Yes |
| Support | 1 | `3ec0c547651d…` | `succeeded` | Yes, including allocation and 2 unmatched tickets |
| Support | 2 (calendar advanced) | `3ec0c547651d…` (same) | `succeeded` | Yes, 0 unmatched tickets |

- **Rebinding:** both compatible deliveries ran with the same recipe hash in each
  workflow, and the recipe was not edited between them.
- **No staging:** every run read the files as they were delivered. Neither workflow
  wrote a file for a later step to read.
- **Allocation conservation:** the shares add up to each region's target in every
  month, as the expected `monthly` totals show, for example 133.33 + 266.67 = 400.00.
- **Tracing:** for an unpriced line, the author found the cause in the run's evidence.
  Carrier X line `X-1101/3` has service code `OVN`, which has no mapping. Carrier Y line
  `Y-78/1` has no rate for `standard` on `PER-ADL`. Each answer names the source file,
  the record's location and the relationship that failed.

### A delivery that no longer fits

In delivery 3, carrier X moved `charge` to `amounts.charge`. The saved recipe failed
before anything was written:

```text
NULL_REQUIRED | /invoices/0/lines/0, field charge: the record has nothing at /charge, and
the field is not nullable; 2 records failed | If the file now holds the value under another
key or at another depth, give the field that JSON pointer as its path in the recipe ...
```

Afterwards the destination's directory held nothing: no bundle and no staging. The
author repaired the field's path. The saved recipe's diff is one line,
`"path": "/charge"` → `"path": "/amounts/charge"`, and the recipe got a new hash. In
the default mode, `validate` doesn't read JSON records, so it passed this delivery;
`data_checks="full"` and the run both find the problem. The [authoring guide](../../authoring.md)
already says so. The author still didn't expect it (friction 4 below).

### Reviewing a rule change

The shared rule edit added a 10.00 minimum expected charge per line to the repaired
freight recipe (new hash `99d16b3f4cc5…`). The reviewer predicted its effect from the
authoring diff, the saved-recipe diff and `explain`, before anything was rerun.

The prediction matched the rerun exactly. The reviewer named the same four changed
outputs, the same two changed lines and two changed summary rows, and the same old
and new values. They worked these out by hand from the delivery files and rates, and
named every unchanged column and row count correctly too. They also asked whether the
minimum could give an expected charge to a line that has no rate. A rerun of
delivery 1 showed it doesn't: `X-1101/3` and `Y-78/1` stay `unmatched`, with no
expected charge, because a null condition in `case` gives `otherwise`. The
authoring guide didn't say that, so the line was added.

The reviewer found the authoring diff easiest to read, at 14 lines, but it doesn't
show the effect on the summary. `explain` was the most useful view of what changes:
it states each column's formula in words. The saved-recipe diff was hard to review on
its own. The rule appears in full at each column that uses it, which makes about
13 KB of JSON trees, and the diff alignment made an unchanged column look as if it
had moved. The reviewer estimated their review took about 5 minutes.

The actual rerun on delivery 3:

| Output | Changed rows (old → new) |
| --- | --- |
| `x_lines` | `X-1301/2`: expected 8.25 → 10.00, variance 0.75 → −1.00 |
| `y_lines` | `Y-80/1`: expected 6.00 → 10.00, variance 0.00 → −4.00 |
| `lines` | Both rows above |
| `carrier_period` | X 2026-12: expected 26.25 → 28.00, variance 0.75 → −1.00. Y 2026-12: expected 6.00 → 10.00, variance 0.00 → −4.00 |

To go back, check out the previous saved recipe from version control and run it on the
same files: `git show HEAD:freight_review.iresiphi > previous.iresiphi`, then
`rsp.run(rsp.load("previous.iresiphi"), files, destination=...)`. It ran with its
original hash, `06563446c72b…`.

## Compared with plain DuckDB SQL

The author also wrote both workflows as parameterised DuckDB SQL over the same files.
Its results matched Iresiphi's row for row on deliveries 1 and 2 of each workflow.

| | Iresiphi | DuckDB |
| --- | --- | --- |
| Author's time (agent minutes) | 1.8 (freight), 0.6 (support) | 1.5 for both |
| Errors on the way | 2: a fixed lookup key, a missing destination directory | 2: decimal division silently became floating point |
| Allocation with exact cents | One `allocate` call | About 40 lines of integer arithmetic and tie-breaking |
| Lookups that match several rows | Reported as `ambiguous` with evidence | A `COUNT(*) = 1` guard at each lookup, written by hand |
| Evidence, unmatched counts, recipe hash | Recorded by every run | Not available |
| Moved JSON field (delivery 3) | Names the record, the JSON pointer and the repair | `Binder Error: Could not find key "charge" in struct` |
| Comparing each line with its period average | Not possible in one recipe (below) | A window function |

As noted above, agent minutes don't say how long a person would take, so this table
supports no claim about speed or effort.

### A chain the library does not support

The brief asked the author to compare each freight line with its carrier's average
charge per kg for the period. That means looking up a value in an output the recipe
already produces. Iresiphi 0.1.0 can't do this. A later output can read another
output by anchoring at it, but a lookup or relationship can't target an output, and
there are no window functions. The author tried eight approaches, and the library
refused each with a diagnostic. Doing it would need a second recipe that reads the
first one's bundle, which is the manual staging this release is meant to avoid.
Neither required workflow needs it.

## Friction, and what changed

| # | Friction | Change |
| --- | --- | --- |
| 1 | A lookup key can't be a fixed value. Carrier Y's file has no carrier column, so `on={"carrier": "Y"}` was refused. The way around it, a calculated key with `join_text` on both sides, was documented only in the low-level builder reference. | The writing reference and the authoring guide now show how to match a fixed value. |
| 2 | A lookup can't read an output; see the chain above. | Not changed in 0.1.0. Recorded here as a limit. |
| 3 | A destination inside a missing directory failed with `OUTPUT_IO: No such file or directory`, and the generic remediation didn't name the directory. | The error now names the missing directory and says to create it (`tests/bundles.rs`). |
| 4 | In the default mode, `validate` passed a delivery whose JSON records had moved a field. | Not changed; documented behaviour. Default validation reads only headers, and `data_checks="full"` reads records. |
| 5 | The documentation links to examples that weren't in the docs-only copy the author had, and for a stacked output the raw fields are found in evidence under each part's own output. | Not changed. Those links work in the repository and in the source release. |
| 6 | The saved recipe writes a shared calculation out in full at each column that uses it, so changing one rule produced a 440-line saved diff. | Not changed. `explain` states each column's formula in words and is the better view for review. |
| 7 | The authoring guide didn't say how `case` treats a null condition. | It does now. |

## Limits of this evidence

- The author and the reviewer were AI agents. The issue asks for a person who doesn't
  maintain the project; agents on other models stood in for one, and no person took
  part. A supervised pilot with a real user would add evidence this record can't.
- The data is synthetic and small: 7 freight lines and 6 tickets per delivery. It
  exercises the rules, not scale. Scale evidence is in the workload rows of the
  [qualification records](README.md).
- The checks first ran on the pilot wheel. The author's saved recipes were then rerun
  on the cp312 wheel of an earlier candidate (`5545edbe…`, from `187775a`). Every recipe kept its hash,
  and every output matched the expected rows again.
