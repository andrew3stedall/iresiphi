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

- `string`: text, exact decimal text (preserving scale and trailing zeros), ISO dates (`'YYYY-MM-DD'`), and canonical UTC RFC 3339 timestamps.
- `bigint`: signed 64-bit integers (`int64`).
- `boolean`: booleans.
- `null`: missing values.

### `Kind`, `Constant`, `Operand`

```ts
export type Kind = 'text' | 'decimal' | 'integer' | 'date' | 'timestamp' | 'boolean';

export type Constant<K extends Kind = Kind> =
  K extends 'text' | 'date' | 'timestamp' ? string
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
- `RecordData`: Structured metadata objects returned by `manifest`, `schema()`, `evidence()`, `validate()`, and `explain()`. `evidence()` returns an `EvidenceRecord`, which adds the optional `field_locations` of a record that comes from a [PDF](../functions/README.md#pdf): for each field, a list of `FieldLocation` with `page`, `bbox`, `origin` and `confidence`. All integer fields inside `RecordData` are parsed losslessly as `bigint`.

---

## Runtime Configuration Types

### `Binding` and `Bindings`

```ts
export type InMemory = {memory: Uint8Array; listed?: boolean} | {refused: string; remediation?: string};

export type JsonInput = string | Uint8Array | null | boolean | number | bigint | object;

export interface Binding {
  path: string | InMemory | readonly (string | InMemory)[];
  adapter: 'json' | 'ndjson' | 'csv' | 'xlsx' | 'sqlite' | 'pdf' | 'arrow' | 'parquet' | 'postgres' | 'snowflake';
  settings?: {[key: string]: Data};
}
export type Bindings = {[source: string]: Binding};
```

Prefer the helpers [`csv`](../functions/README.md#csv), [`json`](../functions/README.md#json), [`ndjson`](../functions/README.md#ndjson), [`xlsx`](../functions/README.md#xlsx), and [`sqlite`](../functions/README.md#sqlite) (plus experimental [`pdf`](../functions/README.md#pdf), [`parquet`](../functions/README.md#parquet), [`arrow`](../functions/README.md#arrow), [`postgres`](../functions/README.md#postgres), and [`snowflake`](../functions/README.md#snowflake)), which resolve relative paths, encode `JsonInput` values into `InMemory` buffers, and map camelCase options to the exact Rust setting keys.

### `Policy` and `PolicyOptions`

```ts
export type Policy = PolicyOptions & (
  | {allowed_read_roots: string[]; allowed_output_roots: string[]}
  | {allowed_read_roots?: undefined; allowed_output_roots?: undefined}
);

export interface PolicyOptions {
  allowed_read_uris?: string[];
  allowed_output_uris?: string[];
  allowed_database_targets?: string[];
  limits?: {[key: string]: number | bigint};
  diagnostic_values?: boolean;
  placement?: 'local' | 'prefer_source' | 'require_source';
  transfers?: 'none' | 'keys';
  evidence?: 'problems' | 'full' | 'full_compact';
}
```

A key of the policy that is `undefined` counts as left out, so `{evidence: maybeUnset}` takes the default. This holds for the keys of the policy itself: a limit inside `limits` needs a value. A recipe document refuses `undefined` with `NON_PORTABLE`, and the error says where it is.

| Field | Default | Description |
| --- | --- | --- |
| `allowed_read_roots` / `allowed_output_roots` | *(omit both)* | Absolute directory/file paths permitted for reads and bundle writes. When both are omitted and no remote allowlist (`allowed_read_uris`, `allowed_output_uris`, `allowed_database_targets`) is set, the run may read only the files in `bindings` and write only to `destination`. If any remote allowlist is set without local roots, local roots default to `[]` (denying local filesystem access). Both must be given together or both omitted. |
| `allowed_read_uris` | `[]` | Allowed cloud object URI prefixes (`s3://`, `gs://`, `az://`, `abfss://`) for remote file bindings. |
| `allowed_output_uris` | `[]` | Reserved allowlist for remote output URIs (bundles currently write local directories only). |
| `allowed_database_targets` | `[]` | Authorized database endpoints required for TCP PostgreSQL bindings. |
| `limits` | *(Rust defaults)* | Overrides for resource and timeout budgets (`engine_bytes`, `file_bytes`, `input_bytes`, `xlsx_bytes`, `worksheet_cells`, `field_bytes`, `json_depth`, `anchor_rows`, `component_rows`, `lookup_rows`, `candidate_pairs`, `output_bytes`, `retained_bytes`, `batch_rows`, `batch_bytes`, `transfer_keys`, `connect_timeout_secs`, `statement_timeout_secs`, `pdf_pages`, `pdf_stream_bytes`, `pdf_tokens`). Defaults scale from available memory (16 MiB floor, 256 MiB / 1M-row fallback). |
| `diagnostic_values` | `false` | When `true`, diagnostic records may include raw source values (`record.values`, and up to 3 shown on `Found:` in `error.message`). |
| `placement` | `'local'` | `'local'`, `'prefer_source'`, or `'require_source'` (PostgreSQL eligibility pushdown; also planned for Snowflake). |
| `transfers` | `'none'` | `'none'` or `'keys'` (send lookup key values to capable PostgreSQL targets up to `limits.transfer_keys`). |
| `evidence` | `'problems'` | `'problems'` (unresolved lines and agreeing duplicate candidates), `'full'` (every selected row with full candidate snapshots), or `'full_compact'` (every selected row with candidate references). |

### `RunSettings` and `Diagnostic`

```ts
export interface RunSettings {
  signal?: AbortSignal;
  destination?: string;
  bundleFormat?: 'csv' | 'parquet' | 'arrow';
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

### File binding and inspection types

```ts
export type Files = string | readonly string[];

export interface NumberFormat {
  thousands?: ',' | '.' | ' ' | "'";
  decimal?: '.' | ',';
  symbol?: string;
  negative?: 'minus' | 'brackets' | 'trailing_minus';
  percent?: 'fraction';
}

export interface Formats {
  dateFormat?: string | {[field: string]: string};
  timestampFormat?: string | {[field: string]: string};
  timezone?: string | {[field: string]: string};
  numberFormat?: NumberFormat | {[field: string]: NumberFormat};
}

export type LeaveOut = {
  [column: string]:
    | string
    | string[]
    | {equals?: string | string[]; starts_with?: string | string[]};
};

// Workbook without sheet/range or SQLite database without table (accepted only by inspect())
export interface Unnamed {
  readonly path: string | readonly string[];
  readonly adapter: 'xlsx' | 'sqlite';
  readonly settings?: {[key: string]: Data};
}

export type StoredAs =
  | 'text'
  | 'number'
  | 'boolean'
  | 'date'
  | 'real'
  | 'blob'
  | 'error'
  | 'formula_without_result'
  | 'other';

export interface Reading {
  type: string;
  date_format?: string;
  number_format?: NumberFormat;
  excel_dates?: boolean;
  decimal_quantization?: boolean;
}

export interface ColumnContents {
  name: string;
  reads_as: Reading[];
  nearly?: {type: string; others: bigint; places: string[]};
  stored?: {[kind in StoredAs]?: bigint};
  blank: bigint;
  distinct: bigint;
  samples?: string[];
}

export interface Note {
  code: string;
  message: string;
  remediation: string;
  places?: string[];
}

// A table on a page of a PDF
export interface DrawnTable {
  file: bigint;
  page: bigint;
  table: bigint;
  rows: bigint;
  columns: bigint;
  bbox: string[];
}

export interface TableContents {
  sheet?: string;
  table?: string;
  ranges?: string[];
  arrays?: string[];
  drawn?: DrawnTable[]; // only for tables of PDF files
  rows: bigint;
  left_out?: bigint;
  columns: ColumnContents[];
  key?: {unique: boolean; repeated: bigint; blank: bigint; places: string[]};
  notes: Note[];
}

// What a page of a PDF shows. One with only_images is a scan, of which nothing is read.
export type PageContent = 'native_text' | 'native_text_and_images' | 'only_images' | 'neither';

// Pages of one file that follow each other and are alike
export interface PageGroup {
  file: bigint;
  first: bigint;
  last: bigint;
  width_pt: string;
  height_pt: string;
  rotation: 0n | 90n | 180n | 270n;
  content: PageContent;
  invisible_text: boolean;
}

export interface PdfPages {
  count: bigint;
  content: {[kind in PageContent]?: bigint};
  invisible_text: bigint;
  groups: PageGroup[];
}

// A text of PDF documents that can be a label
export interface ProposedLabel {
  name: string;
  found: bigint;
  right?: string; // only with diagnostic_values
  below?: string;
}

export interface Contents {
  adapter: string;
  files: bigint;
  pages?: PdfPages; // only for PDF files
  labels?: ProposedLabel[]; // only for PDF files that are read as documents
  tables: TableContents[];
}
```

## Authoring Helper Types

| Type | Definition / Purpose |
| --- | --- |
| `Field<K>` | Typed column/pointer descriptor inside a `RecordType` |
| `FieldOptions` | `{path?: string; nullable?: boolean}` |
| `Fields` | `{[name: string]: Field}` |
| `Places<F>` | `{[N in keyof F]?: string}`, column/pointer map for `source()` |
| `Layout<F>` | `{array?, header?, fields?, nested?, unique?}`, layout options for `source()` |
| `AnyRows` | Base interface of any [`Row`](../classes/row.md) handle |
| `RowOf<R>` | Extracts `Row<F>` from `RecordType<F>` for function annotations |
| `Matching<T>` | `{[N in keyof T]?: Expr<T[N]['kind']>}`, `on` map for `.lookup()` / `.details()` |
| `MatchingPairs<T>` | `readonly (readonly [target, value])[]`, `on` as pairs, where the target's side is a field name or a calculated `Expr` |
| `When` | Opaque condition handle returned by `validOn()`, `inRange()`, `inMonth()`, `inPeriod()` |
| `Where` | `{where?: Expr<'boolean'>}`, filter option for `.sum()`, `.min()`, `.max()`, `.countDistinct()`, `count()` |
| `Average` | `{scale: number; rounding?: Rounding; where?: Expr<'boolean'>}`, options for `.average()` |
| `PercentileOptions` | `{scale: number; interpolation?: 'linear' \| 'lower' \| 'higher'; rounding?: Rounding; where?: Expr<'boolean'>}`, options for `.median()` and `.percentile()` |
| `Division` | `{scale: number; rounding?: Rounding; onZero?: 'error' \| 'null'}` |
| `Columns` | `{[name: string]: Expr<any> \| string \| boolean \| number \| bigint}` |
| `Column<N, K>` | `Expr<K>` tagged with its output column name `N` |
| `AnyOutput` | Base interface of any [`Output`](../classes/output.md) handle |
| `KeyColumns<P>` | Key columns carried onto a summary [`Output`](../classes/output.md) from `oneRowPer` |
| `WindowSpec` | `{function: WindowFunction; partitionBy?: readonly string[]; orderBy: readonly {field: string; descending?: boolean}[]; value?: string; offset?: number}`, passed to `rsp.window()` |

---

## Low-Level `.iresiphi` 0.1 Document Types (`document.d.ts`)

Use these types when inspecting a saved `.iresiphi` JSON file or constructing a raw `RecipeDocument` for `new rsp.Recipe(doc)`:

| Type | Purpose |
| --- | --- |
| `RecipeDocument` | Top-level `.iresiphi` document (`format_version: '0.1'`, `name`, `sources`, `outputs`, `relationships?`, `populations?`, `features?`, `required_capabilities?`, `bundled_definitions?`, `annotations?`). |
| `DataType` | `{kind: 'boolean' \| 'int64' \| 'string' \| 'decimal' \| 'date' \| 'timestamp'}` |
| `TaggedValue` | `{kind: 'null'} \| {kind: 'boolean'; value: boolean} \| {kind: 'int64' \| 'string' \| 'decimal' \| 'date' \| 'timestamp'; value: string}` |
| `Rounding` | `'half_even' \| 'toward_zero' \| 'ceiling' \| 'away_from_zero' \| 'half_away_from_zero'` |
| `RangeBounds` | `'half_open' \| 'inclusive' \| 'upper_inclusive' \| 'exclusive'` |
| `Calendar` | `'month' \| 'day' \| 'quarter' \| 'custom' \| {week: {start: 'monday' \| ... \| 'sunday'}}` |
| `TruncateUnit` | `'year' \| 'quarter' \| 'month' \| 'week' \| 'day' \| 'hour' \| 'minute' \| 'second'` |
| `AggregateFunction` | `'sum' \| 'min' \| 'max' \| 'count_records' \| 'count_non_null' \| 'count_distinct' \| 'median' \| 'percentile'` |
| `OrderStatistic` | `{fraction?: {kind: 'decimal'; value: string}; interpolation: 'lower' \| 'higher' \| 'linear'; scale: number; rounding: Rounding}` |
| `WindowFunction` | `'row_number' \| 'rank' \| 'dense_rank' \| 'lag' \| 'lead' \| 'running_sum' \| 'running_min' \| 'running_max' \| 'running_count'` |
| `WindowColumn` | Window column declaration on an `OutputDeclaration` (`name`, `function`, `partition_by?`, `order_by`, `value?`, `offset?`). |
| `Expression` | Discriminated union of all `.iresiphi` expression AST nodes (`literal`, `field`, `feature`, `add`, `subtract`, `multiply`, `divide`, `equal`, `less`, `less_equal`, `and`, `or`, `not`, `is_null`, `valid_on`, `coalesce`, `case`, `cast`, `quantize`, `trim`, `upper`, `lower`, `join_text`, `slice`, `part`, `replace`, `pad`, `regex_match`, `regex_extract`, `regex_replace`, `add_days`, `add_months`, `days_between`, `to_date`, `to_timestamp`, `year`, `quarter`, `month`, `week`, `day`, `day_of_week`, `hour`, `truncate`, `add_seconds`, `seconds_between`, `aggregate`). |
| `SourceDeclaration` | Source ID, `identity`, `grain`, `projection` (`array`, `each`, `fields`), and optional `unique` checks. |
| `RelationshipDeclaration` | Relationship ID, `from`, `to`, `from_keys`, `to_keys`, `cardinality`, `validity`, `strict`, `period`, `range_keys`. |
| `PopulationDeclaration` | Population ID, `recipients`, optional `filter`, and `period` (`field`, `calendar: Calendar`, `values` or `from`, optional `boundaries`). |
| `AllocationDeclaration` | Allocation `name`, `quantity`, `partition`, `via`, `weight`, `scale`, `residual`, `recipient_filter`, `null_weight`, `unallocated`. |
| `OutputDeclaration` | Output `id`, `anchor`, `columns`, `eligibility`, `filter`, `detail`, `detail_relationship`, `group_by`, `aggregates`, `computed`, `complete`, `allocations`, `stack`, `windows`, `graduated`. |
