# All Symbols (Alphabetical)

[Home](README.md) · **All Symbols (A–Z)** · [Writing a Recipe](writing/README.md) · [Classes](classes/README.md) · [Functions & Files](functions/README.md) · [Types & Document Schema](types/README.md)

Complete alphabetical index of every public class, handle type, function, method, property, and TypeScript type exported by `@iresiphi/node` (`0.1.0`).

---

## Classes & Primary Handle Types

| Symbol | Kind | Summary |
| --- | --- | --- |
| [`Expr<K>`](classes/expr.md) | Class *(type-only export)* | Declarative typed expression with exact arithmetic, comparisons, Kleene logic, casts, and aggregations. |
| [`Field<K>`](classes/field.md) | Interface | Typed column or JSON-pointer descriptor inside a `RecordType`. |
| [`IresiphiError`](classes/iresiphi-error.md) | Class | Structured error carrying `code`, `phase`, `record`, and optional `report` (`Run`) and `report_id`. |
| [`Output<C>`](classes/output.md) | Type | Declared output table handle returned by `rsp.output()`, `rsp.stack()`, or `rsp.window()`. |
| [`Pipeline`](classes/pipeline.md) | Class | Deferred binding of a `Recipe`, `Bindings`, and optional `Policy`. |
| [`Recipe`](classes/recipe.md) | Class | Rust-validated `.iresiphi` recipe handle with `hash`, `save()`, `validate()`, `explain()`, and `draw()`. |
| [`RecordType<F>`](classes/record-type.md) | Interface | Row schema declaring fields, `identity`, `grain`, and `.with()`. |
| [`Row<F>`](classes/row.md) | Type | Row handle exposing typed field `Expr`s plus `.lookup()` and `.details()`. |
| [`Run`](classes/run.md) | Class | Finished run handle holding `status`, `manifest`, `diagnostics`, `rows()`, `batches()`, and `evidence()`. |

---

## Functions

| Symbol | Category | Summary |
| --- | --- | --- |
| [`allocate`](writing/README.md#allocate) | Authoring | Share a looked-up decimal quantity across population rows with exact conservation. |
| [`arrow`](functions/README.md#arrow) | File Binding | *(Experimental)* Bind an Arrow IPC file or stream. |
| [`boolean`](writing/README.md#field-helpers) | Authoring | Declare a boolean `Field<'boolean'>`. |
| [`case`](writing/README.md#case) | Authoring | Conditional expression (`then` where `when` is true, else `otherwise`). |
| [`coalesce`](writing/README.md#coalesce) | Authoring | First non-null value among expressions/constants of one type. |
| [`constant`](writing/README.md#constant) | Authoring | Lift a typed constant into an `Expr<K>`. |
| [`count`](writing/README.md#count) | Authoring | Count `.details()` rows, `Output` rows, or non-null values of an `Expr`. |
| [`csv`](functions/README.md#csv) | File Binding | Bind a CSV file, with options for its layout, encoding and [formats](functions/README.md#formats). |
| [`date`](writing/README.md#field-helpers) | Authoring | Declare a calendar date `Field<'date'>`. |
| [`decimal`](writing/README.md#field-helpers) | Authoring | Declare an exact decimal `Field<'decimal'>`. |
| [`graduated`](writing/README.md#graduated) | Authoring | Evaluate marginal charges across bands of a looked-up `.details()` tier schedule. |
| [`inMonth`](writing/README.md#inmonth) | Authoring | Relationship condition: target date falls in a population row's month. |
| [`inPeriod`](writing/README.md#inperiod) | Authoring | Relationship condition: target date falls in a population row's period under a calendar. |
| [`inRange`](writing/README.md#inrange) | Authoring | Relationship condition: numeric, date, or timestamp value falls inside a target band. |
| [`inspect`](functions/README.md#inspect) | Runtime | Asynchronously say what a file holds: its tables, columns, likely types, and whether a key is unique. |
| [`integer`](writing/README.md#field-helpers) | Authoring | Declare an Int64 `Field<'integer'>`. |
| [`joinText`](writing/README.md#jointext) | Authoring | Text values one after another, with a separator between them. |
| [`json`](functions/README.md#json) | File Binding | Bind a JSON file, or JSON held in memory. |
| [`load`](functions/README.md#load) | Runtime | Synchronously open and validate a saved `.iresiphi` file into a `Recipe`. |
| [`month`](writing/README.md#field-helpers) | Authoring | Declare the `'YYYY-MM'` month field of a population record. |
| [`ndjson`](functions/README.md#ndjson) | File Binding | Bind a newline-delimited JSON file. |
| [`output`](writing/README.md#output) | Authoring | Declare a result table or grouped summary `Output`. |
| [`parquet`](functions/README.md#parquet) | File Binding | *(Experimental)* Bind a Parquet file. |
| [`period`](writing/README.md#field-helpers) | Authoring | Declare the period field of a population record (any calendar). |
| [`plan`](functions/README.md#plan) | Runtime | Create a deferred `Pipeline` without opening files. |
| [`population`](writing/README.md#population) | Authoring | Declare an explicit recipient × period population `Row`. |
| [`pdf`](functions/README.md#pdf) | File Binding | *(Experimental)* Bind the words, lines, blocks, table rows or labels of PDF files. |
| [`postgres`](functions/README.md#postgres) | File Binding | *(Experimental)* Bind one PostgreSQL table or view over TCP or a Unix socket. |
| [`readBundle`](functions/README.md#readbundle) | Runtime | Asynchronously read all tables from a committed output bundle directory. |
| [`recipe`](writing/README.md#recipe) | Authoring | Compile one or more `Output`s into a validated `Recipe`. |
| [`record`](writing/README.md#record) | Authoring | Declare a `RecordType` schema (`fields`, `identity`, `grain`). |
| [`run`](functions/README.md#run) | Runtime | Asynchronously execute a `Recipe` on a napi-rs worker thread. |
| [`snowflake`](functions/README.md#snowflake) | File Binding | *(Experimental)* Bind one Snowflake table through a connection profile. |
| [`source`](writing/README.md#source) | Authoring | Declare a named input `Row` handle with optional JSON/uniqueness layout. |
| [`sqlite`](functions/README.md#sqlite) | File Binding | Bind one ordinary rowid table of a SQLite database (or omit `table` for `inspect()`). |
| [`stack`](writing/README.md#stack) | Authoring | One table of the rows of earlier outputs with the same columns, such as two layouts of the same records. |
| [`status`](writing/README.md#status) | Authoring | Read a row's resolution status (`'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, `'incomplete'`, `'unresolved'`). |
| [`text`](writing/README.md#field-helpers) | Authoring | Declare a UTF-8 text `Field<'text'>`. |
| [`timestamp`](writing/README.md#field-helpers) | Authoring | Declare a UTC timestamp `Field<'timestamp'>`. |
| [`validOn`](writing/README.md#validon) | Authoring | Relationship condition: half-open effective date or timestamp window (`validFrom <= value < validTo`). |
| [`window`](writing/README.md#window) | Authoring | Compute partitioned ranking, offset, and running aggregate columns over an earlier `Output`. |
| [`xlsx`](functions/README.md#xlsx) | File Binding | Bind one worksheet (by name or 1-based position), named range, or Excel table of a workbook (or omit both for `inspect()`). |

---

## Methods & Properties by Class / Handle

| Class / Handle | Methods | Properties |
| --- | --- | --- |
| [`Expr<K>`](classes/expr.md) | [`plus`, `minus`, `times`, `divide`, `negate`, `abs`, `round`](classes/expr.md#arithmetic), [`equals`, `lessThan`, `atMost`, `moreThan`, `atLeast`, `isIn`, `isNull`](classes/expr.md#comparisons-and-null-checks), [`and`, `or`, `not`](classes/expr.md#boolean-logic), [`trim`, `upper`, `lower`, `slice`, `part`, `replace`, `padStart`, `padEnd`, `regexMatch`, `regexExtract`, `regexReplace`](classes/expr.md#text), [`addDays`, `addMonths`, `daysSince`, `addSeconds`, `secondsSince`, `year`, `quarter`, `month`, `week`, `day`, `dayOfWeek`, `hour`, `truncate`](classes/expr.md#dates-and-timestamps), [`toText`, `toInteger`, `toDecimal`, `toDate`, `toTimestamp`, `toBoolean`](classes/expr.md#type-conversions), [`sum`, `min`, `max`, `average`, `median`, `percentile`, `countDistinct`, `single`](classes/expr.md#aggregations), [`toString`](classes/expr.md#formatting-and-primitive-trap) | `kind` |
| [`Field<K>`](classes/field.md) | None | `kind`, `path`, `nullable`, `month` |
| [`IresiphiError`](classes/iresiphi-error.md) | *(inherited from `Error`)* | `name`, `message`, `code`, `phase`, `record`, `others`, `report`, `report_id` |
| [`Output<C>`](classes/output.md) | None | Declared output columns (`Column<N, K>`) |
| [`Pipeline`](classes/pipeline.md) | [`explain`](classes/pipeline.md#explain), [`collect`](classes/pipeline.md#collect), [`run`](classes/pipeline.md#run) | None |
| [`Recipe`](classes/recipe.md) | [`toJson`](classes/recipe.md#tojson), [`canonicalJson`](classes/recipe.md#canonicaljson), [`save`](classes/recipe.md#save), [`validate`](classes/recipe.md#validate), [`explain`](classes/recipe.md#explain), [`draw`](classes/recipe.md#draw), [`close`](classes/recipe.md#close) | [`hash`](classes/recipe.md#hash) |
| [`RecordType<F>`](classes/record-type.md) | [`with`](classes/record-type.md#with) | `fields`, `identity`, `grain` |
| [`Row<F>`](classes/row.md) | [`lookup`](classes/row.md#lookup), [`details`](classes/row.md#details) | Declared record fields (`Expr<F[N]['kind']>`) |
| [`Run`](classes/run.md) | [`schema`](classes/run.md#schema), [`rowCount`](classes/run.md#rowcount), [`rows`](classes/run.md#rows), [`batch`](classes/run.md#batch), [`batches`](classes/run.md#batches), [`evidence`](classes/run.md#evidence), [`close`](classes/run.md#close) | [`runId`](classes/run.md#runid), [`status`](classes/run.md#status), [`manifest`](classes/run.md#manifest), [`diagnostics`](classes/run.md#diagnostics), [`outputs`](classes/run.md#outputs) |

---

## Exported TypeScript Types & Interfaces

See [Types & Document Schema](types/README.md) for definitions of:

- **Scalars & Data**: `Scalar`, `Kind`, `Constant`, `Operand`, `Data`, `RecordData`, `EvidenceRecord`, `FieldLocation`, `FieldLocations`
- **Runtime & Inspection**: `Binding`, `Bindings`, `InMemory`, `JsonInput`, `Policy`, `PolicyOptions`, `RunSettings`, `Diagnostic`, `Files`, `PdfOptions`, `PdfTableOptions`, `PdfDocumentOptions`, `LabelRule`, `LabelDirection`, `Length`, `Box`, `Formats`, `NumberFormat`, `LeaveOut`, `Unnamed`, `Contents`, `PdfPages`, `PageGroup`, `PageContent`, `ProposedLabel`, `TableContents`, `DrawnTable`, `ColumnContents`, `Reading`, `Note`, `StoredAs`
- **Authoring**: `FieldOptions`, `Fields`, `Places`, `Layout`, `AnyRows`, `RowOf`, `Matching`, `MatchingPairs`, `When`, `Where`, `Average`, `PercentileOptions`, `Division`, `Columns`, `Column`, `AnyOutput`, `KeyColumns`, `WindowSpec`
- **Document (`document.d.ts`)**: `DataType`, `TaggedValue`, `Rounding`, `RangeBounds`, `Calendar`, `TruncateUnit`, `AggregateFunction`, `OrderStatistic`, `WindowFunction`, `WindowColumn`, `Expression`, `SourceDeclaration`, `RelationshipDeclaration`, `PopulationDeclaration`, `AllocationDeclaration`, `OutputDeclaration`, `RecipeDocument`
