# Functions & File Bindings

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · **Functions & Files** · [Types & Document Schema](../types/README.md)

Runtime entry points and file-binding helpers exported from `@iresiphi/node`.

---

## Summary

| Function | Signature | Purpose |
| --- | --- | --- |
| [`csv`](#csv) | `csv(path, {headerRow?, encoding?, delimiter?, quote?, nullTokens?, leaveOut?, dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a CSV file (or list of CSV files). |
| [`json`](#json) | `json(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a JSON file, list of files, or JSON held in memory (`Uint8Array` / parsed value). |
| [`ndjson`](#ndjson) | `ndjson(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind a newline-delimited JSON file (one JSON value per line). |
| [`xlsx`](#xlsx) | `xlsx(path, {sheet?, range?, headerRow?, decimalQuantization?, excelDates?, leaveOut?, dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | Bind one worksheet (by name or 1-based position), named range, or Excel table (or omit both for `inspect()`). |
| [`sqlite`](#sqlite) | `sqlite(path, {table?, timezone?}?)` | Bind one ordinary rowid table of a SQLite database (or omit `table` for `inspect()`). |
| [`pdf`](#pdf) | `pdf(path, {mode, ocr, ...})` | *(Experimental)* Bind the words, lines, blocks, table rows or labels of PDF files. |
| [`parquet`](#parquet) | `parquet(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | *(Experimental)* Bind Parquet file(s). |
| [`arrow`](#arrow) | `arrow(path, {dateFormat?, timestampFormat?, timezone?, numberFormat?}?)` | *(Experimental)* Bind Arrow IPC file(s) or streams. |
| [`postgres`](#postgres) | `postgres(socket, {database, user, table, schema?, timezone?, sslmode?, passwordEnv?})` | *(Experimental)* Bind one PostgreSQL table or view over TCP or a Unix socket. |
| [`snowflake`](#snowflake) | `snowflake(config, {profile, database, table, schema?})` | *(Experimental)* Bind one Snowflake table through a connection profile. |
| [`inspect`](#inspect) | `await inspect(file, {key?, policy?}?)` | Say what a file holds: its tables, columns, likely types, and whether a key is unique. |
| [`load`](#load) | `load(path)` | Open and validate a saved `.iresiphi` file into a [`Recipe`](../classes/recipe.md). |
| [`plan`](#plan) | `plan(recipe, bindings, policy?)` | Create a deferred [`Pipeline`](../classes/pipeline.md) without opening files. |
| [`run`](#run) | `await run(recipe, bindings, settings?)` | Execute a recipe asynchronously on a napi-rs worker thread. |
| [`readBundle`](#readbundle) | `await readBundle(directory)` | Read every table of a committed output bundle directory. |

---

## Shared Binding Options

Every file helper resolves relative `path` arguments against `process.cwd()` at the time of the call and returns a [`Binding`](../types/README.md#binding-and-bindings) object (`{path, adapter, settings}`).

### `Files` (several files as one source)

```ts
type Files = string | readonly string[];
```

Every file helper except `sqlite`, `postgres`, and `snowflake` accepts either a single path or a list of paths read as one source in the order given:

```ts
const sales = rsp.csv(['sales-01.csv', 'sales-02.csv'], {headerRow: 3});
```

- All options apply to every file in the list, each file has its own header, and duplicate identities across files fail with `DUPLICATE_IDENTITY`.
- `limits.file_bytes` applies to each file individually; all other limits apply across the full list.
- Evidence and errors locate records by 1-based file index (`file:2 record:5`), and the manifest lists each file's `fingerprint`, `bytes_read`, and `rows`.
- Cloud object URIs (`s3://`, `gs://`, `az://`, `abfss://`) work with all six file adapters when allowed by `policy.allowed_read_uris`. A trailing `/` expands a prefix in key order (raw bindings also accept `settings: {prefix: true}` or `settings: {storage: {prefix: true}}`). Credentials come from environment variables only.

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
  percent?: 'fraction';
}
```

By default, dates are read as `YYYY-MM-DD`, timestamps as UTC RFC 3339, and numbers as `-1234.50`.

- **`dateFormat`** / **`timestampFormat`**: Explicit pattern string using `YYYY`, `YY` (always 2000–2099), `MM`, `M`, `MMM`, `MMMM`, `DD`, `D`, `HH`, `H`, `hh`, `h`, `A` (`AM`/`PM`), `mm`, `ss`, `S`, `Z`, plus literal separators. `dateFormat` validates any time part and keeps only the calendar date; `timestampFormat` preserves time and offset.
- **`timezone`**: IANA zone name (such as `'UTC'` or `'Australia/Sydney'`) or fixed offset (`'+10:00'`) used to interpret offset-free timestamps or Excel timestamp serials.
- **`numberFormat`**: `thousands` grouping separator, `decimal` mark (default `'.'`), ignored currency `symbol` (no digits/signs/brackets), and `negative` form (`'minus'` default, `'brackets'` for `(10)`, or `'trailing_minus'` for `10-`).
- For decimal fields, `numberFormat: {percent: 'fraction'}` reads `12.5%` as `0.125`. Unmarked values keep their scale. Existing `symbol: '%'` bindings strip the sign and keep the number.
- Pass a single value to apply to every field of that type, or an object `{fieldName: rule}` for per-field formats. Any value not matching its declared format stops the run with record and field details.

```ts
const orders = rsp.csv('orders.csv', {
  dateFormat: {sold: 'DD/MM/YYYY', paid: 'MM/DD/YYYY'},
  timestampFormat: {loggedAt: 'YYYY-MM-DD HH:mm:ss'},
  timezone: {loggedAt: 'Australia/Sydney'},
  numberFormat: {amount: {thousands: ',', symbol: '$', negative: 'brackets'}},
});
```

### `LeaveOut`

```ts
type LeaveOut = {
  [column: string]: string | string[] | {equals?: string | string[]; starts_with?: string | string[]};
};
```

Skips non-record rows in CSV files or XLSX sheets (such as totals or footer notes) by matching raw column text before parsing. Keys are file column names, `''` matches a blank cell, and skipped rows are counted in the manifest under `left_out`:

```ts
const orders = rsp.csv('orders.csv', {
  leaveOut: {Invoice: {equals: ['Total', ''], starts_with: 'Printed on'}},
});
```

---

## File Binding Functions

### `csv`

```ts
rsp.csv(
  path: Files,
  options?: {
    headerRow?: number; // default 1 (1-based)
    encoding?: string; // default 'utf-8'
    delimiter?: string; // default ',' (single ASCII byte)
    quote?: string; // default '"' (single ASCII byte)
    nullTokens?: string[]; // default ['\\N']
    leaveOut?: LeaveOut;
  } & Formats,
): Binding
```

#### Arguments

- **`path`** *(required)*: Path or list of paths to CSV file(s) (or cloud object URIs).
- **`options.headerRow`** *(optional, default `1`)*: 1-based line number of the column headers; lines above it are ignored.
- **`options.encoding`** *(optional, default `'utf-8'`)*: Character encoding (e.g. `'windows-1252'`, `'utf-16'`, `'latin-1'`).
- **`options.delimiter`** *(optional, default `','`)*: Single ASCII byte field delimiter (e.g. `'\t'`, `';'`).
- **`options.quote`** *(optional, default `'"'`)*: Single ASCII byte quote character (must differ from `delimiter` and cannot be a newline or backslash).
- **`options.nullTokens`** *(optional, default `['\\N']`)*: Cell texts read as `null`. Empty cells are `null` for non-text fields and `''` for `text()` fields unless `''` is listed in `nullTokens`. Any other data cell that starts with two backslashes loses one, so `\\server` reads as `\server`.
- **`options.leaveOut`** *(optional)*: Non-record row filter ([`LeaveOut`](#leaveout)).
- **`options.dateFormat`, `timestampFormat`, `timezone`, `numberFormat`** *(optional)*: Value parsing formats ([`Formats`](#formats)).

#### Example

```ts
const rates = rsp.csv('rates.csv', {
  headerRow: 2,
  encoding: 'windows-1252',
  delimiter: ';',
  quote: '"',
  nullTokens: ['NULL', '\\N', ''],
  leaveOut: {Item: 'Total'},
  dateFormat: 'DD/MM/YYYY',
  numberFormat: {decimal: ',', thousands: '.'},
});
```

---

### `json`

```ts
export type JsonInput = string | Uint8Array | null | boolean | number | bigint | object;

rsp.json(
  path: JsonInput | readonly JsonInput[],
  formats?: Formats & {allowAbsentFields?: string[]},
): Binding
```

#### Arguments

- **`path`** *(required)*: A file path (`string`), raw UTF-8 JSON bytes (`Uint8Array` / `Buffer`), a parsed JavaScript value (such as `await response.json()`), or an array of any of those read as one source in order.
- **`formats`** *(optional)*: [`Formats`](#formats) for text fields (JSON numbers are read as written).
- **`formats.allowAbsentFields`** *(optional)*: Names of nullable fields that no record needs to have.

#### Usage Notes

- A `string` is always a file path; pass in-memory JSON text as `Buffer.from(text)`.
- An array is always read as multiple inputs; wrap a parsed JSON array document as `rsp.json([parsedArray])`.
- Passing raw bytes (`Buffer.from(await res.arrayBuffer())`) preserves exact decimal digits and 64-bit integers (`JSON.parse` loses trailing zeros like `1.10` and rounds integers past `2^53`). `NaN` and `Infinity` are rejected.
- A UTF-8 byte order mark at the start of a file or of raw bytes is left out, and is still part of the fingerprint.
- Input buffers are copied when bound; duplicate JSON object keys fail with `DUPLICATE_JSON_KEY`.

#### Example

```ts
// File binding
const invoices = rsp.json('supplier_a.json', {dateFormat: 'DD/MM/YYYY'});

// In-memory bytes from an HTTP API
const res = await fetch('https://example.com/api/orders');
const liveOrders = rsp.json(Buffer.from(await res.arrayBuffer()));

// Multiple in-memory pages
const paged = rsp.json([page1Bytes, page2Bytes]);
```

---

### `ndjson`

```ts
rsp.ndjson(path: Files, formats?: Formats & {allowAbsentFields?: string[]}): Binding
```

#### Arguments

- **`path`** *(required)*: Path or list of paths to newline-delimited JSON file(s) (one JSON value per line).
- **`formats`** *(optional)*: [`Formats`](#formats).
- **`formats.allowAbsentFields`** *(optional)*: Names of nullable fields that no record needs to have.

Do not set `array` or `header` on `source()` for NDJSON (for `nested`, start from `''`). Blank lines are allowed only at the end of the file; multi-line values fail with `INVALID_JSON`. A UTF-8 byte order mark may start the file, but not another line.

#### Example

```ts
const events = rsp.ndjson('events.ndjson', {
  timestampFormat: 'YYYY-MM-DD HH:mm:ss',
  timezone: 'UTC',
});
```

---

### `xlsx`

```ts
// For run(), validate(), explain(), and inspect():
rsp.xlsx(
  path: Files,
  options: (
    | {sheet: string | number; range?: string}
    | {sheet?: undefined; range: string}
  ) & {
    headerRow?: number; // default 1 (1-based)
    decimalQuantization?: {[field: string]: {scale: number | bigint; rounding: Rounding}};
    excelDates?: string[];
    leaveOut?: LeaveOut;
  } & Formats,
): Binding

// For inspect() across all sheets of the workbook:
rsp.xlsx(
  path: Files,
  options?: {
    sheet?: undefined;
    range?: undefined;
    headerRow?: number;
    decimalQuantization?: {[field: string]: {scale: number | bigint; rounding: Rounding}};
    excelDates?: string[];
    leaveOut?: LeaveOut;
  } & Formats,
): Unnamed
```

#### Arguments

- **`path`** *(required)*: Path or list of paths to `.xlsx` workbook file(s).
- **`options.sheet`** *(required unless `range` is set)*: Exact worksheet name (`string`) or 1-based worksheet position (`number`, counting worksheets only). Combining `sheet` with `range` disambiguates sheet-scoped named ranges.
- **`options.range`** *(required unless `sheet` is set)*: Exact name of a defined name (named range) or Excel table. Only cells inside the range are read, and `headerRow` counts from its first row.
- **`options.headerRow`** *(optional, default `1`)*: 1-based header row index.
- **`options.decimalQuantization`** *(optional)*: Explicit `{scale: 0..38, rounding}` rule (`rounding` is one of the [rounding modes](../classes/expr.md#rounding-modes)) required for any `decimal()` field stored in binary Excel numeric cells (otherwise fails with `XLSX_QUANTIZATION_REQUIRED`).
- **`options.excelDates`** *(optional)*: List of `date()` or `timestamp()` field names stored as Excel serial date numbers (timestamp serials also require `timezone`, and are rounded to the millisecond).
- **`options.leaveOut`** *(optional)*: Non-record row filter ([`LeaveOut`](#leaveout)).
- **`options.dateFormat`, `timestampFormat`, `timezone`, `numberFormat`** *(optional)*: Parsing rules for text cells or offset-free timestamps ([`Formats`](#formats)).

Formulas are never evaluated; formula cells require an unambiguous stored cached value (`FORMULA_CACHE_MISSING` / `FORMULA_CACHE_UNCERTAIN`), and error cells fail with `XLSX_CELL_ERROR`. A field that would read a merged cell other than the top-left one fails with `XLSX_MERGED_CELL`.

#### Example

```ts
// By worksheet name with explicit numeric quantization and Excel date serials
const enrichment = rsp.xlsx('enrichment.xlsx', {
  sheet: 'Review',
  headerRow: 1,
  decimalQuantization: {amount: {scale: 2, rounding: 'half_even'}},
  excelDates: ['validFrom'],
});

// By 1-based sheet position or Excel table / named range
const firstSheet = rsp.xlsx('book.xlsx', {sheet: 1, headerRow: 2});
const ordersTable = rsp.xlsx('book.xlsx', {range: 'Orders'});

// Whole workbook for inspect() only (returns Unnamed)
const summary = await rsp.inspect(rsp.xlsx('book.xlsx'));
```

---

### `sqlite`

```ts
// For run(), validate(), explain(), and inspect():
rsp.sqlite(
  path: string,
  options: {table: string; timezone?: string | {[field: string]: string}},
): Binding

// For inspect() across all ordinary tables of the database:
rsp.sqlite(
  path: string,
  options?: {table?: undefined; timezone?: string | {[field: string]: string}},
): Unnamed
```

#### Arguments

- **`path`** *(required)*: Path to a single local SQLite database file (rollback journal mode; WAL mode fails with `INVALID_SQLITE`, and so does an unfinished write in the rollback journal; see [SQLite sources](../../sqlite.md#binding-a-table)).
- **`options.table`** *(required for runs; omit for whole-database `inspect()`)*: Exact name of one ordinary rowid table (views, virtual tables, and `WITHOUT ROWID` tables fail with `INVALID_BINDING`).
- **`options.timezone`** *(optional)*: IANA zone name or `±HH:MM` offset (or per-field map) for offset-free timestamp text columns.

SQLite reads whole tables into the local columnar executor (no filter pushdown or key transfers). Multiple sources bound to the exact same path share one immutable in-memory image.

#### Example

```ts
const orders = rsp.sqlite('sales.sqlite', {table: 'orders', timezone: 'UTC'});

// Inspect every ordinary table in the database
const dbInfo = await rsp.inspect(rsp.sqlite('sales.sqlite'));
```

---

### `pdf`

```ts
type PdfText = {
  ocr: 'never';
  fieldBboxes?: boolean;
  units?: 'points' | 'normalized';
};
type Continuation = 'none' | 'repeated_header' | 'same_columns';
type TableStrategy = 'lines' | 'lines_strict' | 'text' | 'explicit';
type PdfTableOptions = PdfText & {
  mode: 'table';
  headerRow?: number;
  headerRows?: number;
  columns?: readonly (string | null)[] | {readonly [name: string]: string};
  repeatedColumns?: readonly string[];
  wrappedColumns?: readonly string[];
  leaveOut?: LeaveOut;
  continuation?: Continuation;
  stopAt?: LeaveOut;
  labels?: Labels;
  startsAt?: string;
  pages?: readonly (number | string)[];
  tableIndex?: number;
  crop?: Box;
  withinBbox?: Box;
  outsideBbox?: Box;
  verticalStrategy?: TableStrategy;
  horizontalStrategy?: TableStrategy;
  explicitVerticalLines?: readonly Length[];
  explicitHorizontalLines?: readonly Length[];
  snapTolerance?: Length;
  joinTolerance?: Length;
  intersectionTolerance?: Length;
  edgeMinLength?: Length;
} & Formats;
type LabelDirection = 'right' | 'below' | 'left' | 'above';
type LabelRule = {
  direction?: LabelDirection;
  text?: string | readonly string[]; // or regex, and not both
  regex?: string;
  box?: Box;
  lines?: number;
  stopAt?: string;
  valueRegex?: string;
  take?: 'only' | 'first' | 'last';
};
type Labels = {readonly [label: string]: LabelDirection | LabelRule};
type PdfDocumentOptions = PdfText & {
  mode: 'document';
  labels?: Labels;
  startsAt?: string;
  pages?: readonly (number | string)[];
  crop?: Box;
  withinBbox?: Box;
  outsideBbox?: Box;
} & Formats;
type PdfOptions = PdfTableOptions | PdfDocumentOptions | PdfText & {mode: 'words' | 'lines' | 'blocks'};

rsp.pdf(path: Files, options: PdfOptions): Binding
```

*(Experimental)* Reads the words, lines or blocks of one or more PDF files, the rows of their tables, or whole documents with the values of their labels. Each is a record with its page and its box. [PDF sources](../../pdf.md) lists the columns, and says how they are put together and what is refused.

#### Arguments

- **`path`** *(required)*: Path to a PDF file, or a list of paths read as one source. The column `file` tells their records apart. See [Several files](../../pdf.md#several-files).
- **`options.mode`** *(required)*: What each record is: `'words'`, `'lines'`, `'blocks'`, `'table'` for the rows of [tables](../../pdf.md#tables), or `'document'` for the [labels](../../pdf.md#documents-with-labels) of a whole file. A line goes across all columns of text on the page.
- **`options.ocr`** *(required)*: `'never'`, which reads only the text that the file itself has. Text in scanned pages is not recognized yet.
- **`options.fieldBboxes`** *(optional, default `true`)*: Whether [evidence](../classes/run.md#evidence) has `field_locations`, which says where on the page each field comes from. `false` takes less memory.
- **`options.units`** *(optional, default `'points'`)*: `'points'` gives places in points from the top left of the visible page, with 2 decimal places. `'normalized'` gives them as parts of its width and height, from 0 to 1, with 6. See [Places on a page](../../pdf.md#places-on-a-page).

[PDF sources](../../pdf.md) explains the others, which are for [tables](../../pdf.md#tables) or [documents](../../pdf.md#documents-with-labels). A `Length` is a whole number or the text of a decimal, such as `'2.5'`.

A scan that was made searchable holds its words as invisible text. That is left out, so such a file gives no records and **no error**.

#### Example

```ts
const words = rsp.pdf('invoice.pdf', {mode: 'words', ocr: 'never'});
const lines = rsp.pdf('orders.pdf', {
  mode: 'table', ocr: 'never', headerRows: 2, repeatedColumns: ['Order'], leaveOut: {Order: {starts_with: 'Subtotal'}},
});
const withoutLines = rsp.pdf('invoice.pdf', {
  mode: 'table', ocr: 'never', verticalStrategy: 'text', horizontalStrategy: 'text', wrappedColumns: ['Description'],
});
const overPages = rsp.pdf('orders.pdf', {
  mode: 'table', ocr: 'never', continuation: 'same_columns', stopAt: {Order: 'Total'},
});
const invoices = rsp.pdf('invoice.pdf', {
  mode: 'document', ocr: 'never', labels: {'Bill to': 'below', Notes: {direction: 'below', lines: 3}},
});
const linesWithNumber = rsp.pdf('invoice.pdf', {
  mode: 'table', ocr: 'never', labels: {invoice: {text: 'Invoice number'}}, columns: {item: 'Item code'},
});
```

---

### `parquet`

```ts
rsp.parquet(path: Files, formats?: Formats): Binding
```

*(Experimental)* Reads Parquet file(s) with flat column projections matched by name. `dateFormat`, `timestampFormat`, and `numberFormat` apply to text columns; `timezone` is required for timestamp columns stored without one. Nested values and floating-point columns cannot be projected. See the [support matrix](../../support.md#parquet-and-arrow-limits).

#### Example

```ts
const sales = rsp.parquet('sales.parquet', {timezone: 'UTC'});
```

---

### `arrow`

```ts
rsp.arrow(path: Files, formats?: Formats): Binding
```

*(Experimental)* Reads Arrow IPC file(s) or streams with flat column projections matched by name. Format options and type rules match [`parquet`](#parquet). See the [support matrix](../../support.md#parquet-and-arrow-limits).

#### Example

```ts
const events = rsp.arrow('events.arrow', {timezone: 'UTC'});
```

---

### `postgres`

```ts
rsp.postgres(
  socket: string,
  options: {
    database: string;
    user: string;
    table: string;
    schema?: string; // default 'public'
    timezone?: string | {[field: string]: string};
    sslmode?: 'verify-full' | 'verify-ca' | 'require' | 'disable';
    passwordEnv?: string;
  },
): Binding
```

*(Experimental)* Reads one PostgreSQL table or view in a read-only repeatable-read transaction, supporting anchor eligibility pushdown (`policy.placement`) and lookup key transfers (`policy.transfers: 'keys'`).

#### Arguments

- **`socket`** *(required)*: `postgresql://` URI for TCP (never embedding a password; requires `policy.allowed_database_targets`), or Unix socket path on Linux (requires `allowed_read_roots` if explicit roots are set).
- **`options.database`**, **`options.user`**, **`options.table`** *(required)*: Target database, role, and table/view name.
- **`options.schema`** *(optional, default `'public'`)*: Schema name.
- **`options.timezone`** *(optional)*: Time zone for offset-free `TIMESTAMP` columns.
- **`options.sslmode`** *(optional)*: TLS verification mode (`'verify-full'` default over TCP; `'disable'` default over Unix sockets).
- **`options.passwordEnv`** *(optional)*: Environment variable name holding the role password.

#### Example

```ts
const items = rsp.postgres('postgresql://db.example.com:5432', {
  database: 'analytics',
  user: 'iresiphi_reader',
  schema: 'public',
  table: 'items',
  timezone: 'UTC',
  sslmode: 'verify-full',
  passwordEnv: 'PG_READER_PASSWORD',
});
```

---

### `snowflake`

```ts
rsp.snowflake(
  config: string,
  options: {
    profile: string;
    database: string;
    table: string;
    schema?: string; // default 'PUBLIC'
  },
): Binding
```

*(Experimental)* Reads one Snowflake table through a named `profile` in a Snowflake CLI TOML file (`config`). The TOML file and any private-key or OAuth token file it names must lie under an allowed read root. See [Snowflake sources](../../snowflake.md).

#### Example

```ts
const txns = rsp.snowflake('/home/user/.snowflake/config.toml', {
  profile: 'analytics',
  database: 'FINANCE',
  schema: 'PUBLIC',
  table: 'TRANSACTIONS',
});
```

---

## Looking at a File

### `inspect`

```ts
rsp.inspect(
  file: Binding | Unnamed,
  settings?: {
    key?: string | readonly string[];
    policy?: Policy;
  },
): Promise<Contents>
```

#### Arguments

- **`file`** *(required)*: Any [`Binding`](../types/README.md#binding-and-bindings) or [`Unnamed`](../types/README.md#file-binding-and-inspection-types) workbook/SQLite handle.
- **`settings.key`** *(optional, default `[]`)*: Column name or list of column names to test for uniqueness (for nested JSON, name outer columns with `*`, e.g. `['/invoices/*/id', '/invoices/*/lines/*/id']`).
- **`settings.policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) controlling read roots, limits, and `diagnostic_values` (`true` adds up to 3 `samples` per column).

#### Returns

`Promise<Contents>` with `{adapter, files: bigint, tables: TableContents[]}`. For PDF files it also has `pages`, which says [what the pages are](../../pdf.md#see-what-a-file-has): how large, and whether each has text or only images. For PDF files that are read as documents, `labels` has the texts that can be labels.

| `TableContents` Field | Description |
| --- | --- |
| `sheet`, `table`, `arrays` | Worksheet name, database table name, or JSON array pointer chain (`[]` for document root). |
| `ranges` | Named ranges and Excel tables on a worksheet (omitted when none). |
| `drawn` | `DrawnTable[]`: where the tables of PDF files are that have these columns (at most 1,000). |
| `rows`, `left_out` | Record count (`bigint`) and count of rows skipped by `leaveOut`. |
| `columns` | Array of `ColumnContents`: `name`, `reads_as` (ordered `Reading[]` with `{type, date_format?, number_format?, excel_dates?, decimal_quantization?}`), `nearly` (type matching >= 80% when only text reads all), `stored` (storage-class counts, omitted for CSV and PDF), `blank`, `distinct`, and optional `samples`. |
| `key` | `{unique, repeated, blank, places}` when every column of `settings.key` exists on the table. |
| `notes` | Warnings (`POSSIBLE_TOTAL`, `HEADER_ROW`, `DUPLICATE_HEADER`, `ONE_COLUMN`, `BLANK_LINE`, `UNEVEN_ROW`, `AMBIGUOUS_NUMBER`, `COLUMN_NOT_IN_EVERY_FILE`, `MISSING_ARRAY`, `FORMULA_CACHE_UNCERTAIN`, `MERGED_CELLS`, `PAGES_NOT_READ`, `PAGES_NOT_LISTED`, `NO_TABLE`, `TABLES_NOT_LISTED`, `HEADER_ROWS`, `ROW_ACROSS_TABLE`, `WORDS_NOT_IN_CELLS`, `TEXT_ACROSS_LINE`, `TEXTS_TOUCH`, `TEXT_BESIDE_TABLE`, `ONE_TEXT_IN_ROW`, `HEADINGS_PROPOSED`, `TEXT_BELOW_TABLE`, `LABELS_PROPOSED`, `ONLY_LABELS_WITH_COLON`, `LABELS_NOT_LISTED`, `DOCUMENT_REFUSED`, `SCHEMA_ONLY`), each with `{code, message, remediation, places?}`. |

#### Example

```ts
const found = await rsp.inspect(rsp.csv('sales.csv'), {
  key: 'Invoice',
  policy: {diagnostic_values: true},
});
const [table] = found.tables;
for (const column of table.columns) console.log(column.name, column.reads_as);
console.log(table.key?.unique, table.notes);
```

A comma in `1,234` can mark thousands or decimals. When every value with a comma can be read both ways and none has another separator, the thousands reading comes first and an `AMBIGUOUS_NUMBER` note says that the two differ by a factor of 1000. Ask whoever sent the file which is right. A `numberFormat` in the binding settles it when it reads the values and is for the whole file or for a field with the name of the column.

---

## Recipe Loading & Execution

### `load`

```ts
rsp.load(path: string): Recipe
```

Synchronously reads a saved UTF-8 `.iresiphi` file from disk and validates it in Rust via `new Recipe(...)`. Throws Node `ENOENT`/filesystem errors for missing files or [`IresiphiError`](../classes/iresiphi-error.md) for invalid documents.

#### Example

```ts
const recipe = rsp.load('orders.iresiphi');
try {
  console.log('loaded hash:', recipe.hash);
} finally {
  recipe.close();
}
```

---

### `plan`

```ts
rsp.plan(recipe: Recipe, bindings: Bindings, policy?: Policy): Pipeline
```

#### Arguments

- **`recipe`** *(required)*: An open [`Recipe`](../classes/recipe.md) handle (snapshotted immediately).
- **`bindings`** *(required)*: Source [`Bindings`](../types/README.md#binding-and-bindings) map.
- **`policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) object.

Creates a deferred [`Pipeline`](../classes/pipeline.md) without opening files or running checks. Equivalent to `new rsp.Pipeline(recipe, bindings, policy)`.

#### Example

```ts
const pipeline = rsp.plan(
  recipe,
  {orders: rsp.csv('orders.csv')},
  {evidence: 'problems'},
);
console.log(pipeline.explain().bound);
```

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
- **`policy`** *(optional)*: [`Policy`](../types/README.md#policy-and-policyoptions) object (passed either inside `settings.policy` or as the 3rd positional argument). Without roots or remote allowlists, the run may read only the files named in `bindings` and write only to `destination`.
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
const result = await rsp.run(
  recipe,
  {orders: rsp.csv('orders.csv'), prices: rsp.csv('prices.csv')},
  {signal: controller.signal},
);
try {
  console.log(result.status, result.rowCount('totals'));
  for (const row of result.rows('totals')) console.log(row);
} finally {
  result.close();
}

// Bundle delivery with explicit policy and Parquet format
const delivered = await rsp.run(
  recipe,
  {orders: rsp.csv('orders.csv'), prices: rsp.csv('prices.csv')},
  {evidence: 'full_compact'},
  {destination: '/tmp/totals-bundle', bundleFormat: 'parquet'},
);
delivered.close();
```

---

### `readBundle`

```ts
rsp.readBundle(directory: string): Promise<{[table: string]: {[column: string]: Scalar}[]}>
```

#### Arguments

- **`directory`** *(required)*: Path to a committed bundle directory written by `run(..., {destination})` or `pipeline.run(destination)`.

Asynchronously reads every output table (plus system tables such as `_reconciliation`, `_evidence`, `_candidate_evidence`, `_detail_evidence`, `_allocation_evidence`, `_duplicate_evidence`) into exact row objects matching [`Run.rows()`](../classes/run.md#rows). Holds all rows of all tables in memory; missing, uncommitted, or corrupt bundles reject with [`IresiphiError`](../classes/iresiphi-error.md).

#### Example

```ts
const tables = await rsp.readBundle('/tmp/totals-bundle');
console.log('totals rows:', tables.totals.length);
console.log('reconciliation:', tables._reconciliation);
```

---

## See Also

- [`Run`](../classes/run.md). Reading in-memory rows, batches, schema, and evidence.
- [`Pipeline`](../classes/pipeline.md). Reusable deferred execution.
- [`Policy` & `Binding` types](../types/README.md). Policy limits, placement, and transfers.
