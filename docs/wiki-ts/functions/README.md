# Functions & File Bindings

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · **Functions & Files** · [Types & Document Schema](../types/README.md)

Runtime entry points and file-binding helpers exported from `@iresiphi/node`.

---

## Summary

| Function | Signature | Purpose |
| --- | --- | --- |
| [`csv`](#csv) | `csv(path, {headerRow?, encoding?, delimiter?, quote?, nullTokens?, leaveOut?, dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a CSV file. |
| [`json`](#json) | `json(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a JSON file, or JSON held in memory (array path declared on `source()`). |
| [`ndjson`](#ndjson) | `ndjson(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a newline-delimited JSON file (one JSON value per line). |
| [`xlsx`](#xlsx) | `xlsx(path, {sheet?, range?, headerRow?, decimalQuantization?, excelDates?, leaveOut?, dateFormat?, timestampFormat?, timezone?, numberFormat?})` | Bind one sheet of an Excel workbook. |
| [`sqlite`](#sqlite) | `sqlite(path, {table, timezone?})` | Bind one ordinary rowid table of a SQLite database. |
| [`parquet`](#parquet) | `parquet(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | *(Experimental)* Bind a Parquet file. |
| [`arrow`](#arrow) | `arrow(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | *(Experimental)* Bind an Arrow IPC file or stream. |
| [`postgres`](#postgres) | `postgres(socket, {database, user, table, schema?, timezone?, sslmode?, passwordEnv?})` | *(Experimental)* Bind one PostgreSQL table or view over TCP or a Unix socket. |
| [`snowflake`](#snowflake) | `snowflake(config, {profile, database, table, schema?})` | *(Experimental)* Bind one Snowflake table through a connection profile. |
| [`inspect`](#inspect) | `await inspect(file, {key?, policy?}?)` | Say what a file holds: its tables, columns, likely types, and whether a key is unique. |
| [`load`](#load) | `load(path)` | Open and validate a saved `.iresiphi` file into a [`Recipe`](../classes/recipe.md). |
| [`plan`](#plan) | `plan(recipe, bindings, policy?)` | Create a deferred [`Pipeline`](../classes/pipeline.md) without opening files. |
| [`run`](#run) | `await run(recipe, bindings, settings?)` | Execute a recipe asynchronously on a napi-rs worker thread. |
| [`readBundle`](#readbundle) | `await readBundle(directory)` | Read every table of a committed output bundle directory. |

---

## File Bindings

Every file helper resolves relative `path` arguments against `process.cwd()` at the time of the call and returns a [`Binding`](../types/README.md#binding-and-bindings) object (`{path, adapter, settings}`).

### `Files`

```ts
type Files = string | readonly string[];
```

Every helper but `sqlite` takes one path, or a list of files to read as one source in that order:

```ts
rsp.csv(['sales-01.csv', 'sales-02.csv'], {headerRow: 3});
```

- The options apply to every file, and the evidence of each record says which file it is in.
- [How several files are read](../../wiki/builders/runtime-bindings-policy.md#several-files-as-one-source).

### `Formats`

```ts
interface Formats {
  dateFormat?: string | {[field: string]: string};
  timestampFormat?: string | {[field: string]: string};
  timezone?: string | {[field: string]: string};
  numberFormat?: NumberFormat | {[field: string]: NumberFormat};
}
interface NumberFormat {
  thousands?: ',' | '.' | ' ' | "'";
  decimal?: '.' | ',';
  symbol?: string;
  negative?: 'minus' | 'brackets' | 'trailing_minus';
}
```

Dates are read as `2026-12-31` and numbers as `-1234.50`. Every helper but `sqlite` takes these options for a file that writes them another way:

```ts
rsp.csv('orders.csv', {
  dateFormat: 'DD/MM/YYYY',
  numberFormat: {thousands: ',', symbol: '$', negative: 'brackets'}, // ($1,234.50)
});
```

- A value not written as declared stops the run, and the error names its record and field.
- Each option applies to every field of its type, or to the fields it names: `{dateFormat: {sold: 'DD/MM/YYYY', paid: 'MM/DD/YYYY'}}`.
- [Dates and numbers](../../wiki/builders/runtime-bindings-policy.md#dates-and-numbers) lists the parts of a pattern and what each rule reads.

### `LeaveOut`

```ts
type LeaveOut = {
  [column: string]: string | string[] | {equals?: string | string[]; starts_with?: string | string[]};
};
```

The rows of a CSV file or sheet that are not records, such as totals, by what a column holds:

```ts
rsp.csv('orders.csv', {leaveOut: {Invoice: {equals: ['Total', ''], starts_with: 'Printed on'}}});
```

- A column has the name that the file gives it, and `''` is a blank cell.
- The manifest counts the rows as `left_out`. [How rows are matched](../../wiki/builders/runtime-bindings-policy.md#rows-that-are-not-records).

### `csv`

```ts
rsp.csv(
  path: Files,
  options?: {
    headerRow?: number; // default 1
    encoding?: string; // default UTF-8
    delimiter?: string;
    quote?: string;
    nullTokens?: string[];
    leaveOut?: LeaveOut;
  } & Formats,
): Binding
```

- Reads the column names from line `headerRow` of the file, and nothing above it.
- Reads UTF-8 unless `encoding` names another, such as `'windows-1252'` or `'utf-16'`. [More on both](../../wiki/builders/runtime-bindings-policy.md#csv-text-above-the-header-and-other-encodings).
- An empty cell is `null`, except in a `text()` field where it is `''` unless `''` is listed in `nullTokens`.
- Default `nullTokens` is `['\\N']`.

### `json`

```ts
rsp.json(path: JsonInput | readonly JsonInput[], formats?: Formats): Binding
```

- `JsonInput` is a path, a `Uint8Array` or `Buffer` with the bytes of a document, or a parsed value such as `await response.json()` returns.
- A string is always a path. Pass JSON text as `Buffer.from(text)`.
- A list always means several inputs, read as one source. A parsed document that is itself a list is wrapped: `rsp.json([response])`.
- Bytes keep every digit: `rsp.json(Buffer.from(await response.arrayBuffer()))`. `JSON.parse` turns `1.10` into `1.1` and rounds integers past 2^53. A number is then read by its shortest decimal form. NaN and infinity are refused.
- The input is copied when it is bound. [More on JSON held in memory](../../wiki/builders/runtime-bindings-policy.md#json-held-in-memory).
- Reads a JSON file or document; the recipe's `source(..., {array, header, nested})` declares where rows live.
- Rejects duplicate JSON keys (`DUPLICATE_JSON_KEY`).
- `numberFormat` is for numbers held as text. A JSON number is read as it is.

### `ndjson`

```ts
rsp.ndjson(path: Files, formats?: Formats): Binding
```

- One JSON value per line; each line is one row.
- Do not pass `array` or `header` on the `source()` (for `nested`, start from `''`).
- Blank lines are only permitted at the end of the file; multi-line values fail with `INVALID_JSON`.

### `xlsx`

```ts
rsp.xlsx(
  path: Files,
  options: {
    sheet?: string | number; // name, or 1-based position
    range?: string; // a named range or Excel table
    headerRow?: number; // default 1 (1-based)
    decimalQuantization?: {[field: string]: {scale: number | bigint; rounding: Rounding}};
    excelDates?: string[];
    leaveOut?: LeaveOut;
  } & Formats,
): Binding
```

- `run` needs a `sheet`, a `range`, or both. With a `range`, only its cells are read, and `headerRow` counts from its first row. See [the rules](../../preview.md#xlsx-quantization-cached-values-and-limits).
- Without either it names the whole workbook, which only [`inspect`](#inspect) takes. `run` does not compile with it.
- Excel stores numeric cells as binary floats; any `decimal()` field read from numeric cells must declare an entry in `decimalQuantization` (otherwise fails with `XLSX_QUANTIZATION_REQUIRED`).
- `excelDates` lists `date()` fields stored as Excel date serials rather than as text.
- `dateFormat` and `numberFormat` are for the cells that hold text.
- Formulas are never evaluated; formula cells require a stored cached value (`FORMULA_CACHE_MISSING` / `FORMULA_CACHE_UNCERTAIN`), and error cells fail with `XLSX_CELL_ERROR`.

### `sqlite`

```ts
rsp.sqlite(path: string, options: {table: string; timezone?: string | {[field: string]: string}}): Binding
```

- Reads one ordinary rowid table from a local SQLite database (views, virtual tables, and `WITHOUT ROWID` tables are rejected with `INVALID_BINDING`). Without `table` it names the whole database, which only [`inspect`](#inspect) takes.
- Supports source-side eligibility pushdown (`policy.placement: 'prefer_source' | 'require_source'`) and lookup key transfers (`policy.transfers: 'keys'`).
- Multiple sources bound to the same SQLite file share one immutable read snapshot.

### `parquet`

```ts
rsp.parquet(path: Files, formats?: Formats): Binding
```

- *(Experimental)* Reads Parquet file(s) with flat column projections matched by name.
- `dateFormat`, `timestampFormat` and `numberFormat` apply to fields stored as text. `timezone` is required for a timestamp column stored without one. Nested values and floating-point columns cannot be projected.
- Holds the whole file in memory, twice while decoding. See the [support matrix](../../support.md#parquet-and-arrow-limits).

### `arrow`

```ts
rsp.arrow(path: Files, formats?: Formats): Binding
```

- *(Experimental)* Reads Arrow IPC file(s) or streams with flat column projections matched by name.
- Formats and column limits are the same as for [`parquet`](#parquet). Holds the whole file in memory. See the [support matrix](../../support.md#parquet-and-arrow-limits).

### `postgres`

```ts
rsp.postgres(
  socket: string,
  options: {
    database: string; user: string; table: string; schema?: string;
    timezone?: string | {[field: string]: string};
    sslmode?: 'verify-full' | 'verify-ca' | 'require' | 'disable'; passwordEnv?: string;
  },
): Binding
```

- *(Experimental)* Reads one PostgreSQL table or view. `socket` is a `postgresql://` URI for TCP, or on Linux the path of a Unix socket. `schema` defaults to `'public'`.
- TCP needs an `allowed_database_targets` entry in the policy. `sslmode` defaults to `'verify-full'` over TCP. A URI must not hold a password; `passwordEnv` names the environment variable that does.
- [`inspect`](#inspect) reads tables and views. See the [support matrix](../../support.md#postgresql-limits).

### `snowflake`

```ts
rsp.snowflake(
  config: string,
  options: {profile: string; database: string; table: string; schema?: string},
): Binding
```

- *(Experimental)* Reads one Snowflake table through a named profile in a Snowflake CLI TOML file. `schema` defaults to `'PUBLIC'`.
- The TOML file and any key or token file it names must be under an allowed read root. See [Snowflake sources](../../snowflake.md).

---

## Looking at a File

### `inspect`

```ts
rsp.inspect(file: Binding | Unnamed, settings?: {key?: string | readonly string[]; policy?: Policy}): Promise<Contents>
```

Says what a file holds before there is a recipe for it, read on a worker thread with the rules a run uses.

```ts
const found = await rsp.inspect(rsp.csv('sales.csv'), {key: 'Invoice'});
const [table] = found.tables;
for (const column of table.columns) console.log(column.name, column.reads_as);
console.log(table.key?.unique, table.notes);
```

- `reads_as` lists every type that reads all values of a column, the likeliest first, with the settings the file then needs. `{type: 'decimal', number_format: {thousands: ','}}` is read with `numberFormat: {thousands: ','}`. Several can fit, and none is chosen for you.
- Leave out the `sheet` of a workbook or the `table` of a database to look at all of them. A sheet has its named ranges and tables in `ranges`. Each level of a nested JSON file is a table, with the `arrays` that lead to it.
- `notes` are the rows and columns that a run would refuse or might misread, such as a total, each with the setting for it.
- The report has no values of the file, unless `policy` sets `diagnostic_values: true`. Each column then has `samples`.
- Counts are `bigint`, as in every report.

[The Python reference](../../wiki/functions/README.md#inspect) lists every part of the report, which is the same in both languages.

---

## Recipe Loading & Execution

### `load`

```ts
rsp.load(path: string): Recipe
```

Synchronously reads a saved UTF-8 `.iresiphi` file from disk and validates it in Rust via `new Recipe(...)`. Throws Node `ENOENT`/filesystem errors for missing files or [`IresiphiError`](../classes/iresiphi-error.md) for invalid documents.

---

### `plan`

```ts
rsp.plan(recipe: Recipe, bindings: Bindings, policy?: Policy): Pipeline
```

Creates a deferred [`Pipeline`](../classes/pipeline.md) without opening files or running checks. Equivalent to `new rsp.Pipeline(recipe, bindings, policy)`.

---

### `run`

Execute a [`Recipe`](../classes/recipe.md) asynchronously on a napi-rs worker thread.

#### Overloads

```ts
rsp.run(
  recipe: Recipe,
  bindings: Bindings,
  settings?: {
    signal?: AbortSignal;
    destination?: string;
    bundleFormat?: 'csv' | 'parquet' | 'arrow';
    policy?: Policy;
  },
): Promise<Run>

rsp.run(
  recipe: Recipe,
  bindings: Bindings,
  policy: Policy,
  settings?: {
    signal?: AbortSignal;
    destination?: string;
    bundleFormat?: 'csv' | 'parquet' | 'arrow';
  },
): Promise<Run>
```

#### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md) handle (snapshotted immediately via `recipe.toJson()`).
- **`bindings`** *(required)*: Map of source IDs to [`Binding`](../types/README.md#binding-and-bindings) objects.
- **`policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) object (passed either inside `settings.policy` or as the 3rd positional argument). Without roots, the run may read only the files named in `bindings` and write only to `destination`.
- **`signal`** *(optional)*: Standard Web/Node `AbortSignal` for cooperative cancellation.
- **`destination`** *(optional)*: Path to a **new** directory for atomic bundle delivery. When omitted, results are kept in memory on the returned [`Run`](../classes/run.md).
- **`bundleFormat`** *(optional, default `'csv'`)*: Table format when `destination` is provided: `'csv'`, `'parquet'`, or `'arrow'`. Setting a non-`'csv'` format without `destination` fails with `INVALID_BUNDLE_FORMAT`.

#### Returns

`Promise<Run>` resolving to an open [`Run`](../classes/run.md) when `status` is `'succeeded'` or `'succeeded_with_unresolved'`.

#### Rejections & Edge Cases

- When `status` is `'failed'` or `'cancelled'`, rejects with [`IresiphiError`](../classes/iresiphi-error.md) whose `error.report` holds the open [`Run`](../classes/run.md) (close it with `error.report?.close()`).
- **Overload disambiguation**: When called with 3 arguments, `run()` treats the 3rd argument as `RunSettings` if any of `'signal'`, `'destination'`, `'bundleFormat'`, or `'policy'` is present on it; otherwise it treats it as a `Policy` object.
- **Pre-aborted signal**: If `signal.aborted` is already `true`, cancellation is requested immediately before execution starts.
- **Always close handles**: Call `result.close()` in a `finally` block.

#### Example

```ts
import * as rsp from '@iresiphi/node';

const controller = new AbortController();
const result = await rsp.run(recipe, {
  orders: rsp.csv('orders.csv'),
  prices: rsp.csv('prices.csv'),
}, {signal: controller.signal});

try {
  console.log(result.status, result.rowCount('totals'));
  for (const row of result.rows('totals')) {
    console.log(row);
  }
} finally {
  result.close();
}
```

---

### `readBundle`

```ts
rsp.readBundle(directory: string): Promise<{[table: string]: {[column: string]: Scalar}[]}>
```

Asynchronously reads every table of a committed bundle directory written by `run(..., {destination})` or `pipeline.run(destination)`.

- Returns an object mapping each output table name (plus system tables prefixed with `_`, such as `_reconciliation`, `_evidence`, `_candidate_evidence`, `_detail_evidence`, `_allocation_evidence`, `_duplicate_evidence`) to an array of exact row objects matching [`Run.rows()`](../classes/run.md#rows).
- **Edge cases**: Holds all rows of all tables in memory. Passing a non-string argument throws [`IresiphiError`](../classes/iresiphi-error.md) (`INVALID_ARGUMENT`); missing, uncommitted, or corrupt bundles reject with `IresiphiError`.

---

## See Also

- [`Run`](../classes/run.md). Reading in-memory rows, batches, schema, and evidence.
- [`Pipeline`](../classes/pipeline.md). Reusable deferred execution.
- [`Policy` & `Binding` types](../types/README.md). Policy limits, placement, transfers, and spill directory.
