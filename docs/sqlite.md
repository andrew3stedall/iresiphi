# SQLite sources and source placement

A source can be a table in a SQLite database file, and an output's eligibility predicate can run inside SQLite instead of in the local executor. The recipe does not change for either: the adapter is named in the binding, and placement is set in the policy. The normative contracts are [slice 3](spec/slice-3.md), [slice 4](spec/slice-4.md) and [slice 5](spec/slice-5.md). This page describes what the library does.

## Binding a table

```python
import iresiphi as rsp

bindings = {
    "orders": rsp.sqlite("/data/sales.db", table="orders"),
    "customers": rsp.csv("/data/customers.csv"),
}
```

In TypeScript, write `rsp.sqlite('/data/sales.db', {table: 'orders'})`. With the low-level dictionary builders, write `iresiphi.build.binding("/data/sales.db", "sqlite", table="orders")`.

`settings.table` names one ordinary table, matched exactly. Views, virtual tables, `WITHOUT ROWID` tables and SQL text are rejected with `INVALID_BINDING`. A field's `path` is its column name. A missing column fails with `INVALID_PROJECTION`, and bound validation finds it without reading a record.

The run reads the file once, under the same read roots and byte limits as any other source, and holds one image of it in memory. Every connection of the run queries that image read-only and in place, so SQLite keeps no copy of its own. The fingerprint in the manifest is therefore the fingerprint of exactly what the query saw. A file that is not a database fails with `INVALID_SQLITE`. So does a database in WAL mode, which SQLite cannot open from a copy; switch it to a rollback journal first.

Each record's reference location is `rowid:<n>`, and records are read in ascending rowid order.

## How a table is read

SQLite opens the database and says where the table starts in the file and which columns it has. The run then reads the records out of the pages of the file itself, on all threads, [by column](preview.md#support-and-deferral-matrix). This is much faster than a query, which gives one record after another.

SQLite reads the table with a query instead when:

- a filter, a reduction or a key transfer runs in the database, as described below;
- the table has a generated column, or the database is not in UTF-8;
- a record has a negative rowid, or lacks a column that was added later with a default other than null;
- a value that a field reads is a float or a blob, a whole number in a column that SQLite converts to floats, or of a type that the field does not accept;
- anything in the file is damaged.

When SQLite reads one table of a file, it reads every table that the run takes from that file. The records, values and errors are the same either way. The manifest says which way it was: a source that was read out of the pages has a `by_column` entry.

## Types

SQLite stores each value with its own storage class, whatever the column was declared as. The reader converts by that class and never through a float.

| Declared type | Accepted storage |
| --- | --- |
| `int64` | INTEGER |
| `boolean` | INTEGER 0 or 1 |
| `string` | TEXT |
| `date` | TEXT as `YYYY-MM-DD` |
| `timestamp` | TEXT as RFC 3339 (or offset-free timestamp with `timezone` in the binding) |
| `decimal` | TEXT holding a decimal number, or INTEGER |

REAL is never accepted, including for `decimal`: a float has no exact decimal value. Store amounts as text or as integers. NULL is null for a nullable field and `NULL_REQUIRED` otherwise. Anything else is `INVALID_VALUE`. Failures are counted across the whole scan and reported with record references.

## Placement

The policy's `placement` says where operations may run.

| Value | Meaning |
| --- | --- |
| `local` (default) | Everything runs in the local executor. Results are what they were before this setting existed. |
| `prefer_source` | An eligibility predicate runs at its source when the rules below allow it, and locally otherwise. |
| `require_source` | An eligibility predicate on a source that can filter must run there. Recipe/binding infeasibility fails with `PLACEMENT_INFEASIBLE` before opening sources. Encoding infeasibility is detected when bound validation or run opens the database; explain opens nothing. |

```python
policy = rsp.policy(["/data"], placement="prefer_source")
print(recipe.explain(bindings, policy)["bound"]["placement"])
```

An output's anchor `eligibility` can run as a filter on the anchor source's scan. It is pushed when all of these hold:

- The anchor is bound to `sqlite` (experimental `postgres` bindings also support anchor eligibility pushdown under the same predicate rules).
- The source declares no `unique` business-key checks and has no other use in the recipe. It is not a relationship target, another output's anchor, a detail output's parent, a population's recipient or period source, or an allocation's quantity source. Outgoing one-to-one and one-to-many relationships also keep the filter local for shared-target ambiguity and detail-parent checks. Those need the records the filter would drop.
- The predicate reads only the anchor's own fields and literals, through `equal`, `less`, `less_equal`, `and`, `or`, `not` and `is_null`.
- Every compared value is `int64`, `string`, `date` or `boolean`. SQLite compares these as the local executor does: integers numerically, text and ISO dates bytewise, and a null comparison is unknown. The generated SQL removes each column's declared affinity and collation, so a `NOCASE` column still compares bytewise.
- No comparison involves a `decimal` or `timestamp`, and the source's identity has no `decimal` or `timestamp` field. SQLite would compare decimal text bytewise (`"120.50" < "50.00"`) or through a float, and timestamp instants can have differing offsets.

Explain lists each eligibility with its placement and, when it stays local, the reason. It opens no source.

## What a pushed predicate changes

Output rows, values, evidence records and output counts are the same under either placement. `tests/sqlite.rs` runs 22 predicates both ways and compares them. Three things differ, and the manifest states each:

- **Records scanned.** `sources.<id>.rows` is still the table's record count. `scanned_rows` is how many crossed into the executor. Row limits apply to scanned records, so a table larger than `limits.anchor_rows` can run when its eligible records fit.
- **Text format checks.** Decimal and date formats, and valid UTF-8, are checked for scanned records only. Invalid UTF-8 in a dropped record fails locally but may pass under source placement.
- **Lookup checks.** Unmatched, ambiguous and strict-cardinality checks cover scanned anchor records only. A closed order with an unknown customer raises `LOOKUP_UNMATCHED` under local placement and nothing under source placement.

Before a pushed scan, SQLite checks every record of the table: identity present and unique, required columns not null, each value's storage class acceptable for its declared type, and every projected TEXT value within `limits.field_bytes`. If any record fails, the run reads the whole table locally and reports the same diagnostic local placement would. A database whose text encoding is not UTF-8 also falls back locally under `prefer_source`; `require_source` refuses it with `PLACEMENT_INFEASIBLE`.

Bytes read do not change. The whole file is read and fingerprinted under either placement, so this slice saves decoding and row budget, not I/O.

Static validation rejects expressions deeper than 18, including feature references, before recursive typing. Predicates with more than 500 bound literals stay local (or fail under `require_source`).

## Same-database lookup target reduction

Bindings using `sqlite` with byte-for-byte equal declared path spellings share
one immutable in-memory image under every placement, and every connection reads
it in place. Every binding is
independently admitted against its settings and read policy. The bytes are read,
fingerprinted and charged to `input_bytes` once. Each manifest source reports the
file's full `bytes_read`, the common fingerprint, and the other source IDs in
`shared_read`. Different path spellings, including `./`, do not share a read or
qualify for reduction, even when they refer to the same file.

Under `prefer_source` and `require_source`, a many-to-one relationship between
distinct co-located bindings can reduce its target scan to keys in the records
delivered by its from scan. A pushed eligibility is included in that selection.
The keys must be direct (non-calculated) fields of the from source, with types `int64`, `string`,
`date` or `boolean`. Decimal and timestamp keys stay local because different
spellings or offsets can be equal in the executor while unequal as SQLite text.
Validity, range-key, and period qualification stay local. The target must have no
`decimal` or `timestamp` identity, no `unique` checks, and no other use: another
output anchor, relationship target or from source, population recipient or period
source, or allocation quantity source.

SQLite returns target records in rowid order using a materialized key membership condition; it
preserves duplicate keys and compares without declared affinity or collation.
Null key components match nothing. Matching, ambiguity, strict cardinality,
candidates and evidence remain in the executor. For the same delivered from
records, reduction preserves all lookup outcomes and evidence.

Whole-table identity, nullability, storage-class, Boolean and `field_bytes`
checks finish on the connected candidate group before any filtered records are
delivered. A failure disables every pushed scan in the group, including sibling
targets, for local diagnostics. Non-UTF-8 database encoding falls back under
`prefer_source` and fails with `PLACEMENT_INFEASIBLE` under `require_source`.
Date text, decimal text and valid UTF-8 checks on reduced targets cover scanned
records only. An invalid date on an unused customer can therefore fail locally
and pass with reduction; the target placement entry discloses this coverage.
Target row, decoded batch and retention limits apply to delivered records;
whole-file byte limits and whole-table `field_bytes` checks still apply.

Explain opens nothing and names `relationship:<id>/target` for each candidate,
with its placement and first unsupported reason. `require_source` rejects an
unsupported candidate before opening any source. A relationship between files
with different declared path spellings is not a candidate and imposes no such
requirement. Encoding infeasibility is detectable only after opening a snapshot.
SQLite progress callbacks interrupt scans and source checks even when no record
is delivered; cancellation remains `CANCELLED`. Snapshots are opened before
per-record decoding, so admission or schema failures can precede errors in an
earlier-declared source. Error precedence across independent faults is not
preserved from slice 3.
Capabilities declare `relationship_target_reduction` and equal-path co-location.
Placement does not alter canonical recipe JSON or its hash.

## Key transfer to a lookup target

When a many-to-one lookup's target is a SQLite table and its other end is somewhere else (a CSV, JSON or XLSX file, or a table in a different SQLite file), the two sides do not share a source. The executor can still reduce the target scan by sending it the keys of the records it holds. That is a transfer, and it is off unless the policy permits it:

```python
policy = rsp.policy(["/data"], placement="prefer_source", transfers="keys")
```

| `transfers` | Meaning |
| --- | --- |
| `none` (default) | Nothing moves from one source to another. The target is read in full. |
| `keys` | The executor may send lookup key values of the records it holds to the lookup target's source. |

With `transfers="keys"` and a placement other than `local`, the target scan returns only the records whose key equals a transferred key. The keys are the distinct keys, with no null component, of the `from` records the executor received: every record of a file source, eligible or not, or the scanned records of a SQLite source with a pushed eligibility. They are bound as query parameters on the target's read-only in-memory copy. Nothing is written or staged, no temporary table is created, and nothing leaves the process.

The relationship and its target must meet the same conditions as same-database reduction: many-to-one with no validity, range-key, or period qualification, direct (non-calculated) `from` fields as keys, `int64`, `string`, `date` or `boolean` keys, and a target with no `unique` checks, no other use, and no `decimal` or `timestamp` identity. Same-file SQLite bindings use same-database reduction instead and need no transfer permission. Experimental PostgreSQL targets also accept key transfers under the same rules.

`limits.transfer_keys` (default 10,000, never more than 32,766) bounds the key values one transfer sends: distinct keys times key columns. The run stops collecting keys as soon as they pass the limit. Then `prefer_source` reads the target in full and records the reason; `require_source` fails with `PLACEMENT_INFEASIBLE`.

A transfer changes no output row, lookup outcome, diagnostic or evidence record. `tests/transfer.rs` compares each case with the local run. It changes what a reduced scan always changes: the target's `scanned_rows`, the records its row limits count, and the coverage of date text, decimal text and valid UTF-8 checks, which apply to scanned records only. Whole-table checks run first; a failure reads the target in full locally and gives the local diagnostic. A transfer target is read after every other source, so when two sources each have a fault, the one reported can differ from a run without a transfer.

Explain opens nothing and lists each planned transfer under `bound.transfers`: its ID `relationship:<id>/keys`, both sources, the key fields, the mechanism and the limit. When a target stays local because transfers are not permitted, its placement entry says so and names the setting. `require_source` demands a transfer only when `transfers` is `keys`; with `none` the target is local and the run is feasible. The manifest's placement record for a reduced target adds `reduction: transferred_keys` and the number of keys sent, never their values.

## Not included

SQL bindings, pushdown of aggregation, joined rows or output filters, transfers of anything but keys, co-located target reduction on non-SQLite databases, and remote staging are deferred. For experimental remote database bindings (`postgres` and `snowflake`), see the [preview guide](preview.md#postgresql-sources) and [snowflake.md](snowflake.md).
