# Types & `.iresiphi` Document Schema

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · [Functions & Files](../functions/README.md) · **Types & Document Schema**

Reference for all exported TypeScript types, runtime configuration interfaces, and low-level `.iresiphi` 0.1 `RecipeDocument` types in `@iresiphi/node`.

---

## Exact Scalar & Data Types

### `Scalar`

```ts
export type Scalar = null | boolean | string | bigint;
```

The exact value domain returned in output rows from [`Run.rows()`](../classes/run.md#rows), [`Run.batch()`](../classes/run.md#batch), [`Run.batches()`](../classes/run.md#batches), and [`readBundle()`](../functions/README.md#readbundle):

- `string`: text, exact decimal text (preserving scale and trailing zeros), and ISO dates (`'YYYY-MM-DD'`).
- `bigint`: signed 64-bit integers (`int64`).
- `boolean`: booleans.
- `null`: missing values.

### `Kind`, `Constant`, `Operand`

```ts
export type Kind = 'text' | 'decimal' | 'integer' | 'date' | 'boolean';

export type Constant<K extends Kind = Kind> =
  K extends 'text' | 'date' ? string
  : K extends 'boolean' ? boolean
  : K extends 'integer' ? number | bigint
  : string | number | bigint; // 'decimal'

export type Operand<K extends Kind> = Expr<K> | Constant<K>;
```

### `Data` and `RecordData`

```ts
export type Data = null | boolean | string | number | bigint | Data[] | {[key: string]: Data};
export type RecordData = {[key: string]: unknown};
```

- `Data`: Portable JSON-like input data accepted in `Binding.settings` (numbers must be safe integers; fractional JS numbers are rejected with `NON_PORTABLE`).
- `RecordData`: Structured metadata objects returned by `manifest`, `schema()`, `evidence()`, `validate()`, and `explain()`. All integer fields inside `RecordData` are parsed losslessly as `bigint`.

---

## Runtime Configuration Types

### `Binding` and `Bindings`

```ts
export interface Binding {
  path: string | readonly string[];
  adapter: 'json' | 'ndjson' | 'csv' | 'xlsx' | 'sqlite' | 'arrow' | 'parquet' | 'postgres' | 'snowflake';
  settings?: {[key: string]: Data};
}
export type Bindings = {[source: string]: Binding};
```

Prefer the helpers [`csv`](../functions/README.md#csv), [`json`](../functions/README.md#json), [`ndjson`](../functions/README.md#ndjson), [`xlsx`](../functions/README.md#xlsx), and [`sqlite`](../functions/README.md#sqlite) (plus experimental [`parquet`](../functions/README.md#parquet), [`arrow`](../functions/README.md#arrow), [`postgres`](../functions/README.md#postgres), and [`snowflake`](../functions/README.md#snowflake)), which resolve relative paths and map camelCase options to the exact Rust setting keys.

### `Policy` and `PolicyOptions`

```ts
export type Policy = PolicyOptions & (
  | {allowed_read_roots: string[]; allowed_output_roots: string[]}
  | {allowed_read_roots?: undefined; allowed_output_roots?: undefined}
);

export interface PolicyOptions {
  limits?: {[key: string]: number | bigint};
  diagnostic_values?: boolean;
  placement?: 'local' | 'prefer_source' | 'require_source';
  transfers?: 'none' | 'keys';
  evidence?: 'problems' | 'full';
  spill_directory?: string;
}
```

| Field | Default | Description |
| --- | --- | --- |
| `allowed_read_roots` / `allowed_output_roots` | *(omit both)* | Absolute directory/file paths permitted for reads and bundle/spill writes. When both are omitted, the run may read only the files in `bindings` and write only to `destination`. Both must be given together or both omitted. |
| `limits` | *(Rust defaults)* | Overrides for resource budgets (`engine_bytes`, `file_bytes`, `input_bytes`, `xlsx_bytes`, `worksheet_cells`, `field_bytes`, `json_depth`, `anchor_rows`, `component_rows`, `lookup_rows`, `candidate_pairs`, `output_bytes`, `retained_bytes`, `batch_rows`, `batch_bytes`, `transfer_keys`, `target_bytes`). |
| `diagnostic_values` | `false` | When `true`, diagnostic records may include raw source values (`record.values`, and up to 3 shown on `Found:` in `error.message`). |
| `placement` | `'local'` | `'local'`, `'prefer_source'`, or `'require_source'` (SQLite eligibility pushdown). |
| `transfers` | `'none'` | `'none'` or `'keys'` (send lookup key values to capable SQLite targets up to `limits.transfer_keys`). |
| `evidence` | `'problems'` | `'problems'` (record evidence only for `_status !== 'matched'`) or `'full'` (every selected row). |
| `spill_directory` | *(system temp dir)* | Directory where lookup targets over `limits.target_bytes` spill temporary files (must lie under `allowed_output_roots` when roots are set). |

### `RunSettings` and `Diagnostic`

```ts
export interface RunSettings {
  signal?: AbortSignal;
  destination?: string;
  policy?: Policy;
}

export interface Diagnostic extends RecordData {
  code: string;
  phase: string;
  message: string;
  severity: string;
  remediation: string | null;
  loosens: string | null;
  others?: Diagnostic[];
}
```

---

### File Binding & Inspection Types

- File helper options: `Files` (`string | readonly string[]`), `Formats`, `NumberFormat`, `LeaveOut`, and `Unnamed` (workbook without `sheet` or SQLite database without `table`, accepted only by `inspect()`).
- `inspect()` report types: `Contents`, `TableContents`, `ColumnContents`, `Reading`, `Note`, and `StoredAs`.

## Authoring Helper Types

| Type | Definition / Purpose |
| --- | --- |
| `FieldOptions` | `{path?: string; nullable?: boolean}` |
| `Fields` | `{[name: string]: Field}` |
| `Places<F>` | `{[N in keyof F]?: string}` — column/pointer map for `source()` |
| `Layout<F>` | `{array?, header?, fields?, nested?, unique?}` — layout options for `source()` |
| `AnyRows` | Base interface of any [`Row`](../classes/row.md) handle |
| `RowOf<R>` | Extracts `Row<F>` from `RecordType<F>` for function annotations |
| `Matching<T>` | `{[N in keyof T]?: Expr<T[N]['kind']>}` — `on` map for `.lookup()` / `.details()` |
| `MatchingPairs<T>` | `readonly (readonly [target, value])[]` — `on` as pairs, where the target's side is a field name or an `Expr`, which may be calculated |
| `When` | Opaque condition handle returned by `validOn()`, `inRange()`, `inMonth()` |
| `Where` | `{where?: Expr<'boolean'>}` — filter option for `.sum()`, `.min()`, `.max()`, `.countDistinct()`, `count()` |
| `Average` | `{scale: number; rounding?: Rounding; where?: Expr<'boolean'>}` — options for `.average()` |
| `Division` | `{scale: number; rounding?: Rounding; onZero?: 'error' | 'null'}` |
| `Columns` | `{[name: string]: Expr<any> \| string \| boolean \| number \| bigint}` |
| `Column<N, K>` | `Expr<K>` tagged with its output column name `N` |
| `AnyOutput` | Base interface of any [`Output`](../classes/output.md) handle |
| `KeyColumns<P>` | Key columns carried onto a summary [`Output`](../classes/output.md) from `oneRowPer` |

---

## Low-Level `.iresiphi` 0.1 Document Types (`document.d.ts`)

Use these types when inspecting a saved `.iresiphi` JSON file or constructing a raw `RecipeDocument` for `new rsp.Recipe(doc)`:

| Type | Purpose |
| --- | --- |
| `RecipeDocument` | Top-level `.iresiphi` document (`format_version: '0.1'`, `name`, `sources`, `outputs`, `relationships?`, `populations?`, `features?`, `required_capabilities?`, `bundled_definitions?`, `annotations?`). |
| `DataType` | `{kind: 'boolean' \| 'int64' \| 'string' \| 'decimal' \| 'date'}` |
| `TaggedValue` | `{kind: 'null'} \| {kind: 'boolean'; value: boolean} \| {kind: 'int64' \| 'string' \| 'decimal' \| 'date'; value: string}` |
| `Rounding` | `'half_even' \| 'toward_zero' \| 'ceiling' \| 'away_from_zero'` |
| `RangeBounds` | `'half_open' \| 'inclusive' \| 'upper_inclusive' \| 'exclusive'` |
| `AggregateFunction` | `'sum' \| 'min' \| 'max' \| 'count_records' \| 'count_non_null' \| 'count_distinct'` |
| `Expression` | Discriminated union of all `.iresiphi` expression AST nodes (`literal`, `field`, `feature`, `add`, `subtract`, `multiply`, `divide`, `equal`, `less`, `less_equal`, `and`, `or`, `not`, `is_null`, `valid_on`, `coalesce`, `case`, `cast`, `quantize`, `trim`, `upper`, `lower`, `join_text`, `slice`, `part`, `replace`, `pad`, `regex_match`, `regex_extract`, `regex_replace`, `add_days`, `add_months`, `days_between`, `to_date`, `to_timestamp`, `year`, `quarter`, `month`, `week`, `day`, `day_of_week`, `hour`, `truncate`, `add_seconds`, `seconds_between`, `aggregate`). |
| `SourceDeclaration` | Source ID, `identity`, `grain`, `projection` (`array`, `each`, `fields`), and optional `unique` checks. |
| `RelationshipDeclaration` | Relationship ID, `from`, `to`, `from_keys`, `to_keys`, `cardinality`, `validity`, `strict`, `period`, `range_keys`. |
| `PopulationDeclaration` | Population ID, `recipients`, optional `filter`, and `period` (`field`, `calendar: 'month'`, `values` or `from`). |
| `AllocationDeclaration` | Allocation `name`, `quantity`, `partition`, `via`, `weight`, `scale`, `residual`, `recipient_filter`, `null_weight`, `unallocated`. |
| `OutputDeclaration` | Output `id`, `anchor`, `columns`, `eligibility`, `filter`, `detail`, `group_by`, `aggregates`, `computed`, `complete`, `allocations`, `stack`, `windows`, `graduated`. |
