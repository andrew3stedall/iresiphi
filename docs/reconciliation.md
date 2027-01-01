# Trace a result back to its inputs

Run a local invoice review, then trace a charge from the supplier's raw line through its mapping and rate. The example generates a three-line fixture and runs on Iresiphi 0.1.1.

You need Rust 1.94.0 (pinned in `rust-toolchain.toml`) to run the Rust example and `python3` (or `uv`) to generate the fixture. The Python example and bundle reader run on CPython 3.12 to 3.15 directly via `uv run` (fetching `iresiphi` from PyPI), in an environment with `iresiphi` installed, or with `PYTHONPATH=python` against an in-tree build.

## 1. Run the checked-in example

From the repository root, generate the two-supplier fixture in a temporary directory. Use the same terminal for the commands that follow.

```sh
demo="$(mktemp -d)"
python3 scripts/generate_fixture.py "$demo"
```

The script writes these files into `$demo`.

- `a.json` and `b.json` hold two supplier invoices with different JSON layouts
- `mapping.csv` maps each supplier's raw item text to a shared contracted item code
- `rates.csv` holds contracted unit rates with effective date windows
- `components.csv` holds finer observed component rows linked to invoice lines
- `enrichment.xlsx` holds per-line enrichment amounts in the `Review` sheet
- `recipe.iresiphi` holds the portable recipe declaration
- `bindings.json` maps each logical source ID to its file path, adapter, and adapter settings
- `policy.json` lists allowed read roots, allowed output roots, and resource limits
- `fixture-manifest.json` holds SHA-256 digests and expected totals for the fixture

Create a second rate file where supplier A's unit rate increases from `50` to `52`.

```sh
printf 'id,supplier,item,rate,start,end\nr1,A,shared,52,2026-01-01,2030-01-01\nr2,B,shared,45,2026-01-01,2030-01-01\n' \
  > "$demo/rates-2027.csv"
```

Run the Rust example. It creates `walkthrough-rs` under the allowed output root in `policy.json`. To rerun it, choose a fresh working directory.

```sh
cargo run --example run -- \
  "$demo/recipe.iresiphi" \
  "$demo/bindings.json" \
  "$demo/policy.json" \
  "$demo/walkthrough-rs" \
  rates="$demo/rates-2027.csv"
```

`examples/run.rs` performs five steps.

1. Loads `recipe.iresiphi`, saves a copy to `walkthrough-rs/saved.iresiphi`, reopens it, and checks that its semantic SHA-256 hash matches.
2. Runs static validation on the recipe and bound validation against `bindings.json` and `policy.json`.
3. Runs `explain_bound` to list logical nodes and check feasibility without reading row data.
4. Executes the recipe into `walkthrough-rs/bundle-1` using `rates.csv`.
5. Rebinds `rates` to `rates-2027.csv` and runs the unchanged recipe into `walkthrough-rs/bundle-2`.

The first run reports two resolved lines and one unresolved line. Those two
resolved lines total `160` billed and `145.00` expected, for a variance of
`15.00`. The second run reports `149.00` expected and `11.00` variance.
The unresolved line accounts for `20` billed on both runs.

Run the same workflow from Python (using `uv run` to fetch `iresiphi` from PyPI, or `python` in an environment where it is already installed):

```sh
uv run examples/run.py \
  "$demo/recipe.iresiphi" \
  "$demo/bindings.json" \
  "$demo/policy.json" \
  "$demo/walkthrough-py" \
  rates="$demo/rates-2027.csv"
```

The Python script prints the same totals and diagnostics, plus the first two rows of `a_review` with exact `decimal.Decimal` values.

## 2. Raw field mapping and value mappings

Each supplier keeps its native JSON layout. Supplier A stores lines under `/lines` with `/supplier`, `/date`, `/id`, `/item`, `/quantity`, and `/billed`.

```json
{"supplier":"A","date":"2026-11-12","currency":"AUD","lines":[
  {"invoice":"A1","id":"1","item":"service A","quantity":"2","billed":"110"},
  {"invoice":"A1","id":"3","item":"unknown","quantity":"1","billed":"20"}
]}
```

Supplier B stores lines under `/details` with `/vendor`, `/issued`, `/position`, `/description`, `/units`, and `/charge`.

```json
{"vendor":"B","issued":"2026-11-12","currency":"AUD","details":[
  {"invoice":"B1","position":"2","description":"service B","units":"1","charge":"50"}
]}
```

### Record projections

In `recipe.iresiphi`, each source declares a `projection` that maps raw paths onto typed recipe fields.

- `projection.array` points to the repeating JSON array (`/lines` for source `a`, `/details` for source `b`).
- Each entry in `projection.fields` gives a raw `path`, a `data_type` (`string`, `date`, `decimal`, `int64`, or `boolean`), and optional `header` and `nullable` flags.
- Setting `"header": true` copies a document-level JSON field (such as `/supplier`, `/vendor`, `/date`, `/issued`, or `/currency`) onto every projected line.

For NDJSON, CSV, XLSX, and SQLite sources, `projection.array` is omitted and each field's `path` is the key, column header or column name.

### Separating recipes, bindings, and policy

A saved `.iresiphi` document holds zero file paths, data, or secrets. At run time you pass two separate JSON documents.

- `bindings.json` associates each logical source ID with a `path`, an `adapter` (`json`, `ndjson`, `csv`, `xlsx`, or `sqlite` in the supported preview; `pdf`, `parquet`, `arrow`, `postgres`, and `snowflake` experimentally), and adapter `settings` (for example `{"sheet": "Review", "header_row": 1}` on `enrichment.xlsx`). Rebinding `rates` in the walkthrough swapped `rates.csv` for `rates-2027.csv` and kept the recipe hash identical.
- `policy.json` restricts file access through `allowed_read_roots` and `allowed_output_roots`, selects `evidence` level (`"problems"` by default, `"full"`, or `"full_compact"`), and configures resource `limits`.

### Value mappings, multi-hop keys, and validity windows

Supplier A bills `"service A"` and supplier B bills `"service B"`. Both map to `"shared"` in `rates.csv`. The recipe bridges raw descriptions to rates in two declared relationships.

1. `a_mapping` (`many_to_one` from `a` to `mapping`) matches `["supplier", "raw"]` against `["supplier", "raw"]` to select the canonical `item`.
2. `a_rate` (`many_to_one` from `a` to `rates`) matches `["supplier", "a_mapping.item"]` against `["supplier", "item"]`. The dotted key `a_mapping.item` follows the `a_mapping` relationship from each invoice line and reads `item` from the selected mapping record.

`a_rate` also declares a `validity` window:

```json
"validity": {"date": "date", "valid_from": "start", "valid_to": "end"}
```

A rate row qualifies when `start <= date < end`. A null `end` acts as an open upper bound. Relationships can also add numeric `range_keys` (`half_open`, `inclusive`, `upper_inclusive`, or `exclusive`, with null bounds open-ended) when rates depend on weight breaks or price bands.

## 3. Keep one output row per invoice line

Every source declares its `identity`, the fields that uniquely identify one record, and its `grain`, what one record represents.

| Source | Identity and grain | Role in the recipe |
| --- | --- | --- |
| `a`, `b` | `["supplier", "invoice", "id"]` | Invoice line anchors |
| `mapping` | `["id"]` | Value mapping lookup table |
| `rates` | `["id"]` | Date-effective contracted rate table |
| `enrichment` | `["supplier", "id"]` | Per-line XLSX enrichment lookup |
| `components` | `["id"]` | Finer observed detail linked via `one_to_many` |

Each primary output (`a_review` and `b_review`) declares an `anchor` (`a` or `b`). The anchor sets which lines appear in the output.

- Every eligible anchor line appears once in its output table. Lookups and detail tables never drop an unmatched line and never multiply a line into duplicates (`output.population` check).
- Reading a field from a `many_to_one` or `one_to_one` target (such as `rates.rate` through `["a_rate"]`) broadcasts that lookup value onto the anchor line.
- Combining finer `one_to_many` records (such as `components`) into an anchor output requires an explicit `aggregate` expression (`sum`, `count_records`, `count_non_null`, `count_distinct`, `min`, `max`, `median`, or `percentile`), a `graduated` tier schedule, or a separate output with `"detail": true`. This prevents fan-out double counting of parent invoice amounts.
- Adding `"unique": [{"id": "...", "keys": [...]}]` on a source checks business-key uniqueness across its records. Clashing lines keep their matched lookup values, receive `_status = "duplicate"`, stay excluded from comparable totals, and emit a `DUPLICATE_BUSINESS_KEY` warning. Each clashing group is recorded once in the `_duplicate_evidence` table.

## 4. Expected and actual charges

In `recipe.iresiphi`, each supplier output calculates the expected charge from the unit rate and quantity, then quantizes it to cents.

```json
{
  "name": "expected",
  "expr": {
    "op": "quantize",
    "expr": {
      "op": "multiply",
      "left": {"op": "field", "source": "a", "field": "quantity", "path": []},
      "right": {"op": "field", "source": "rates", "field": "rate", "path": ["a_rate"]}
    },
    "scale": 2,
    "rounding": "half_even"
  }
}
```

The `variance` expression subtracts this expected charge from the billed amount. A positive variance means the invoice charged more than the rate calculation.

The recipe uses these decimal rules.

- Decimal fields declare `{"kind": "decimal"}` with no precision or scale parameters. Iresiphi stores each value as an exact decimal holding up to 38 significant digits and scale 0 to 38, and keeps written trailing zeros.
- `multiply` keeps the full product scale. `add`, `subtract`, and `sum` keep the larger scale of their inputs.
- `quantize` rounds explicitly to a target scale (`0` to `38`) using `half_even`, `toward_zero`, `ceiling`, `away_from_zero`, or `half_away_from_zero`. Ordinary commercial rounding is `half_away_from_zero`; `away_from_zero` moves every inexact value, so `0.121` becomes `0.13`.
- Currency is a regular string field in the raw data. Project it onto output columns or include it in `group_by` when reconciling multi-currency invoices.

The resulting rows in `bundle-1` show how the calculation depends on the mapping.

- Line `A1 / 1`: `quantity = 2`, `rate = 50`, `expected = 100.00`, `billed = 110`, `variance = 10.00`.
- Line `B1 / 2`: `quantity = 1`, `rate = 45`, `expected = 45.00`, `billed = 50`, `variance = 5.00`.
- Line `A1 / 3`: raw item `"unknown"` has no entry in `mapping.csv`, so `a_mapping` and `a_rate` are unmatched. `billed` stays `20` and `enriched` stays `7.00`. `expected` and `variance` are `null`.

## 5. Missing, ambiguous, and duplicate matches

Iresiphi counts all qualified candidates before resolving a lookup. Here is how a `many_to_one` lookup contributes to the line's status.

| Qualified candidates | Lookup outcome | Dependent values | Diagnostic warning |
| --- | --- | --- | --- |
| 1 | `matched` | Computed | None |
| 0 | `unmatched` | `null` | `LOOKUP_UNMATCHED` |
| 2 or more, disagreeing on any read field | `ambiguous` | `null` | `LOOKUP_AMBIGUOUS` |
| 2 or more, agreeing on every read field | `matched` | Computed | `LOOKUP_DUPLICATE_CANDIDATES` |

Other cases can affect the line's status.

- A missing upstream hop propagates downstream. In `bundle-1`, line `A1 / 3` fails `a_mapping`, so `a_rate` records `a_rate unmatched: requires a_mapping (a_mapping unmatched: no candidate with an equal key)`.
- A null key component, an invoice date outside `[valid_from, valid_to)`, or a value outside every numeric range band produces zero qualified candidates (`unmatched`).
- Setting `"strict": true` on a relationship turns any multi-candidate match into a run failure with code `CARDINALITY_VIOLATION` and publishes nothing.
- A `one_to_one` lookup is also ambiguous if two invoice lines share a target.
- A row's `_status` priority is `duplicate`, then `ambiguous`, then `unmatched`, then `matched`. Independent columns (such as `billed` and `enriched`) stay populated on unresolved lines. Any run with at least one unresolved line finishes with status `succeeded_with_unresolved`.

### Try an ambiguous rate match

Write a rate table with two conflicting active rates (`50` and `55`) for supplier A on `2026-11-12` and rebind `rates`.

```sh
printf 'id,supplier,item,rate,start,end\nr1,A,shared,50,2026-01-01,2030-01-01\nr1b,A,shared,55,2026-01-01,2030-01-01\nr2,B,shared,45,2026-01-01,2030-01-01\n' \
  > "$demo/rates-ambiguous.csv"

cargo run --example run -- \
  "$demo/recipe.iresiphi" \
  "$demo/bindings.json" \
  "$demo/policy.json" \
  "$demo/ambiguous-rs" \
  rates="$demo/rates-ambiguous.csv"
```

In `ambiguous-rs/bundle-2`, the engine quarantines line `A1 / 1` as `ambiguous` with `_reason` `"a_rate ambiguous: 2 qualified candidates"`. Its `expected` and `variance` become `null`, comparable `billed` drops from `160` to `50` (supplier B alone), unresolved `billed` rises to `130`, and diagnostics report both warnings.

```text
  billed: full "180", comparable "50", unresolved "130"
  enriched: full "22.00", comparable "8.00", unresolved "14.00"
  expected: full null, comparable "45.00", unresolved null
  variance: full null, comparable "5.00", unresolved null
  warning LOOKUP_UNMATCHED relationship:a_mapping: 1 records
  warning LOOKUP_AMBIGUOUS relationship:a_rate: 1 records
```

### Try agreeing duplicate candidates

If two overlapping rate rows give the exact same `rate` value (`50`), Iresiphi resolves the line as `matched`, logs both candidates in `_candidate_evidence` with `"agreed": true`, sets `_reason` to `"a_rate matched: 2 agreeing candidates"`, and emits `LOOKUP_DUPLICATE_CANDIDATES`.

```sh
printf 'id,supplier,item,rate,start,end\nr1,A,shared,50,2026-01-01,2030-01-01\nr1b,A,shared,50,2026-01-01,2030-01-01\nr2,B,shared,45,2026-01-01,2030-01-01\n' \
  > "$demo/rates-agreed.csv"

cargo run --example run -- \
  "$demo/recipe.iresiphi" \
  "$demo/bindings.json" \
  "$demo/policy.json" \
  "$demo/agreed-rs" \
  rates="$demo/rates-agreed.csv"
```

The second run prints `2 resolved and 1 unresolved lines`, `expected` comparable `"145.00"`, and `warning LOOKUP_DUPLICATE_CANDIDATES relationship:a_rate: 1 records`.

## 6. What to inspect in the output

A bundle run publishes a new directory atomically. The bundle contains these files and tables.

- `manifest.json` records delivery, the `recipe_hash`, per-source byte counts and SHA-256 fingerprints, per-output row counts, `reconciliation` status (`complete`, `partial`, or `empty`), `totals` (`by_output` and `combined`), `check_results`, and `evidence` counts.
- `schema.json` maps logical table names (`a_review`, `b_review`, `_reconciliation`, `_evidence`, `_candidate_evidence`, `_detail_evidence`, plus `_allocation_evidence` and `_duplicate_evidence` when used) to numbered table files (`table-0.csv` through `table-5.csv` in a CSV bundle, or `.parquet` / `.arrow` when requested). It also defines column types, lineage (`origins`, `ownership`), and CSV escaping rules (`\N` for null, doubled leading backslash for non-null text starting with `\`).
- The output tables `a_review` and `b_review` include every declared column plus `_status` and `_reason`.
- `_reconciliation` has one row per scope (`a_review`, `b_review`, `combined`) and numeric output column. Each row reports `population_rows`, `resolved_rows`, `unresolved_rows`, `null_rows`, `population_total`, `comparable_total`, and `unresolved_total`. Each total is null if a line in that total's scope has a null value.
- The evidence tables `_evidence`, `_candidate_evidence`, and `_detail_evidence` store each record as a JSON object in the `record_json` column. Under the default policy (`"evidence": "problems"`), only unresolved lines and agreeing-duplicate lines appear in these tables. Set `"evidence": "full"` (full candidate snapshots) or `"evidence": "full_compact"` (candidate references) in `policy.json` to record evidence for every selected line.

### Inspecting `manifest.json` with Python's standard library

```sh
python3 -c '
import json, sys
from pathlib import Path

bundle = Path(sys.argv[1])
manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
print("reconciliation:", manifest["reconciliation"])
print("counts:", manifest["counts"])
print("combined billed:", manifest["totals"]["combined"]["columns"]["billed"])
print("combined variance:", manifest["totals"]["combined"]["columns"]["variance"])
' "$demo/walkthrough-rs/bundle-1"
```

The example prints the following output.

```text
reconciliation: {'resolved_rows': 2, 'statement': 'Comparable totals cover 2 resolved lines only; 1 unresolved lines are reported separately.', 'status': 'partial', 'unresolved_rows': 1}
counts: {'a_review': {'eligible_rows': 2, 'output_rows': 2, 'resolved_rows': 1, 'source_rows': 2, 'unresolved_rows': 1}, 'b_review': {'eligible_rows': 1, 'output_rows': 1, 'resolved_rows': 1, 'source_rows': 1, 'unresolved_rows': 0}}
combined billed: {'comparable': '160', 'null_rows': 0, 'population': '180', 'unresolved': '20'}
combined variance: {'comparable': '15.00', 'null_rows': 1, 'population': None, 'unresolved': None}
```

### Reading typed tables and evidence from a bundle

Use `iresiphi.read_bundle` (Python), `readBundle` (TypeScript) or `iresiphi::sink::read_bundle` (Rust) to decode logical table names, `\N` nulls, leading backslash escapes, and exact decimal types from `schema.json`.

```sh
uv run --no-project --with iresiphi python -c '
import json, sys
import iresiphi

tables = iresiphi.read_bundle(sys.argv[1])
for name in ("a_review", "b_review"):
    for row in tables[name]:
        print(name, row["invoice"], row["id"], row["billed"], row["expected"], row["variance"], row["_status"], row["_reason"])
for row in tables["_evidence"]:
    ev = json.loads(row["record_json"])
    print("evidence:", ev["output"], ev["source"]["location"], ev["status"], ev["reason"]["value"])
' "$demo/walkthrough-rs/bundle-1"
```

The example prints the following output.

```text
a_review A1 1 110 100.00 10.00 matched None
a_review A1 3 20 None None unmatched a_rate unmatched: requires a_mapping (a_mapping unmatched: no candidate with an equal key)
b_review B1 2 50 45.00 5.00 matched None
evidence: a_review /lines/1 unmatched a_rate unmatched: requires a_mapping (a_mapping unmatched: no candidate with an equal key)
```

Each `_evidence` record preserves the anchor line's `source` reference (binding ID, file SHA-256 fingerprint, and location such as `/lines/1`), the `original` raw projected values, and every relationship's status and candidates. In `ambiguous-rs/bundle-2`, `_candidate_evidence` lists both competing rows (`record:2` with rate `50` and `record:3` with rate `55`) with `"selected": false` and `"status": "ambiguous"`. Inspecting those records identifies the exact rate rows that conflicted.

## Next steps

- Connect sources at different grains in three scenarios in the [dataset modeling guide](modeling.md).
- See the full support matrix, limits, and adapter behavior in the [developer preview guide](preview.md).
- Build a population across periods and allocate amounts with the [allocation guide](allocation.md).
- Bind ordinary rowid tables from a local database file with the [SQLite guide](sqlite.md).
- Build and run recipes from Node 22 or 24 with the [Node.js guide](node.md).
