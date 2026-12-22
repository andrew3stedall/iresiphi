# All Symbols (Alphabetical)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Writing a Recipe](writing/README.md) · [Classes](classes/README.md) · [Functions](functions/README.md) · [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) · [Exceptions](exceptions/README.md)

Complete alphabetical index of every public class, method, property, top-level function, builder, constant, and exception in `iresiphi` (`0.1.0`).

---

## Writing a recipe (`iresiphi`)

| Symbol | Summary |
| --- | --- |
| [`allocate`](writing/populations-and-shares.md#allocate) | A population row's share of a looked-up quantity. |
| [`boolean`](writing/records-and-sources.md#fields) | Declare a true or false field of a `Record`. |
| [`case`](writing/values.md#case) | One of two values, by a condition. |
| [`coalesce`](writing/values.md#coalesce) | The first value that is not null. |
| [`constant`](writing/values.md#constant) | A constant as a value. |
| [`count`](writing/values.md#count) | Count detail rows, rows of a group, or their values that are not null. |
| [`date`](writing/records-and-sources.md#fields) | Declare a calendar date field. |
| [`decimal`](writing/records-and-sources.md#fields) | Declare an exact decimal field. |
| [`Expr`](classes/expr.md) | Declarative typed expression class (operators, conversions, totals). |
| [`Field`](classes/field.md) | Typed field descriptor class declared on a [`Record`](classes/record.md). |
| [`in_month`](writing/related-rows.md#in_month) | Condition: a date falls in the month of a population row. |
| [`in_range`](writing/related-rows.md#in_range) | Condition: a number falls in a band. |
| [`integer`](writing/records-and-sources.md#fields) | Declare a whole-number field. |
| [`join_text`](writing/values.md#join_text) | Text values one after another. |
| [`month`](writing/populations-and-shares.md#month) | Declare the month of a population row. |
| [`Output`](classes/output.md) | Declared output table class returned by [`output()`](writing/outputs.md#output). |
| [`output`](writing/outputs.md#output) | A table of results. |
| [`population`](writing/populations-and-shares.md#population) | One row for every record in every month. |
| [`Record`](classes/record.md) | Base class that says what one row holds; handle type for `source()`, `.lookup()`, `.details()`. |
| [`recipe`](writing/outputs.md#recipe) | The outputs and what they use, as a checked [`Recipe`](classes/recipe.md). |
| [`source`](writing/records-and-sources.md#source) | A named input, as rows of a `Record`. |
| [`stack`](writing/outputs.md#stack) | One table of the rows of earlier outputs with the same columns. |
| [`status`](writing/outputs.md#status) | Whether a row resolved. |
| [`text`](writing/records-and-sources.md#fields) | Declare a text field. |
| [`valid_on`](writing/related-rows.md#valid_on) | Condition: a row is in effect on a date. |

| On | Methods |
| --- | --- |
| Rows of a `Record` | [`lookup`](writing/related-rows.md#lookup), [`details`](writing/related-rows.md#details) |
| A value (`Expr`) | [`round`](writing/values.md#round), [`divide`](writing/values.md#divide), [`is_null`](writing/values.md#is_null), [`is_in`](writing/values.md#is_in), [`trim`, `upper`, `lower`, `slice`, `part`, `replace`, `pad_start`, `pad_end`](writing/values.md#text), [`add_days`, `add_months`, `days_since`](writing/values.md#dates), [`to_text`, `to_integer`, `to_decimal`, `to_date`, `to_boolean`](writing/values.md#conversions), [`sum`, `min`, `max`](writing/values.md#sum-min-and-max), [`average`](writing/values.md#average), [`count_distinct`](writing/values.md#count_distinct), [`single`](writing/values.md#single) |

---

## Classes

| Symbol | Module | Summary |
| --- | --- | --- |
| [`BatchIterator`](classes/batch-iterator.md) | `iresiphi._native` | Lazy iterator yielding bounded lists of copied rows or evidence records. |
| [`CancellationToken`](classes/cancellation-token.md) | `iresiphi` | Cooperative thread-safe cancellation handle for active runs. |
| [`Catalog`](classes/catalog.md) | `iresiphi` | In-memory collection of reusable source, relationship, and feature declarations. |
| [`ExecutionContext`](classes/execution-context.md) | `iresiphi` | Serialized execution runtime (one active run at a time). |
| [`Expr`](classes/expr.md) | `iresiphi` | Declarative typed expression for row calculations, comparisons, and totals. |
| [`Field`](classes/field.md) | `iresiphi` | Typed column or JSON-pointer descriptor on a [`Record`](classes/record.md). |
| [`Output`](classes/output.md) | `iresiphi` | Declared result table returned by `rsp.output()`; exposes columns for summaries. |
| [`Pipeline`](classes/pipeline.md) | `iresiphi` | Deferred binding of a recipe, bindings, and policy prior to execution. |
| [`Recipe`](classes/recipe.md) | `iresiphi` | Rust-owned validated `.iresiphi` recipe handle. |
| [`Record`](classes/record.md) | `iresiphi` | Base class for row schemas and handle type for `source()`, `population()`, `.lookup()`, `.details()`. |
| [`RowIterator`](classes/row-iterator.md) | `iresiphi._native` | Lazy iterator yielding one exact Python row `dict` at a time from a [`RunResult`](classes/run-result.md). |
| [`RunResult`](classes/run-result.md) | `iresiphi` | Rust-owned finished run report, tables, manifest, diagnostics, and evidence. |

---

## Exceptions

| Symbol | Base Class | Summary |
| --- | --- | --- |
| [`HandleClosedError`](exceptions/handle-closed-error.md) | [`IresiphiError`](exceptions/iresiphi-error.md) | Raised (`HANDLE_CLOSED`) when using a closed `Recipe`, `Catalog`, or `RunResult`. |
| [`IresiphiError`](exceptions/iresiphi-error.md) | `Exception` | Base structured error carrying a full Rust diagnostic record and optional run report. |
| [`RunCancelled`](exceptions/run-cancelled.md) | [`IresiphiError`](exceptions/iresiphi-error.md) | Raised when a run stops via a [`CancellationToken`](classes/cancellation-token.md). |
| [`RunInterrupted`](exceptions/run-interrupted.md) | [`RunCancelled`](exceptions/run-cancelled.md), `KeyboardInterrupt` | Raised when a `KeyboardInterrupt` cancels or follows a run or full validation. |

---

## Top-Level Functions & Constants (`iresiphi`)

| Symbol | Kind | Summary |
| --- | --- | --- |
| [`__version__`](functions/README.md#constants) | Constant | Installed package version (`"0.1.0"`). |
| [`cleanup_staging`](functions/README.md#cleanup_staging) | Function | Remove abandoned run-owned staging directories under an allowed output root. |
| [`explain`](functions/README.md#explain) | Function | Inspect a recipe's logical plan, lineage, and optional bound execution plan. |
| [`FORMAT_VERSION`](functions/README.md#constants) | Constant | Supported `.iresiphi` recipe format version (`"0.1"`). |
| [`from_tagged`](functions/README.md#from_tagged) | Function | Convert a tagged exact JSON value into its exact Python scalar equivalent. |
| [`inspect`](functions/README.md#inspect) | Function | Say what a file holds: its tables, columns, likely types, and whether a key is unique. |
| [`load`](functions/README.md#load) | Function | Read and validate a `.iresiphi` JSON file from disk into a [`Recipe`](classes/recipe.md). |
| [`MAX_BATCH_ROWS`](functions/README.md#constants) | Constant | Hard ceiling on rows copied per batch (`8192`). |
| [`arrow`, `arrow_table`, `parquet`, `postgres`, `snowflake`](builders/runtime-bindings-policy.md#experimental-sources-parquet-arrow-arrow_table-postgres-and-snowflake) | Function | Experimental source bindings for Parquet, Arrow IPC, Python dataframes, PostgreSQL, and Snowflake. |
| [`csv`, `json`, `ndjson`, `sqlite`, `xlsx`](builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite) | Function | Name the file a source is read from. |
| [`plan`](functions/README.md#plan) | Function | Create a deferred [`Pipeline`](classes/pipeline.md) without touching sources. |
| [`policy`](builders/runtime-bindings-policy.md#policy) | Function | Set what a run may read and write, and its limits. |
| [`read_bundle`](functions/README.md#read_bundle) | Function | Read a committed output directory bundle into exact Python row dicts. |
| [`run`](functions/README.md#run) | Function | Execute a recipe on a fresh [`ExecutionContext`](classes/execution-context.md). |
| [`save`](functions/README.md#save) | Function | Write a [`Recipe`](classes/recipe.md) to a new `.iresiphi` file on disk. |
| [`validate`](functions/README.md#validate) | Function | Run static or bound validation checks on a [`Recipe`](classes/recipe.md). |

---

## The Document: Builders & Expressions (`iresiphi.build`)

| Symbol | Category | Summary |
| --- | --- | --- |
| [`add`](expressions/arithmetic-and-precision.md#add) | Expression | Exact integer or decimal addition (`left + right`). |
| [`add_days`](expressions/dates.md#add_days) | Expression | The date a number of days later or earlier. |
| [`add_months`](expressions/dates.md#add_months) | Expression | The same day of the month, a number of months later or earlier. |
| [`aggregate`](expressions/aggregates.md#aggregate) | Expression | Summarize a `one_to_many` relationship at parent grain. |
| [`allocation`](builders/populations-and-allocation.md#allocation) | Builder | Allocate a coarse quantity onto population members with exact conservation. |
| [`and_`](expressions/comparison-and-logic.md#and_) | Expression | Three-valued logical AND. |
| [`binding`](builders/runtime-bindings-policy.md#binding) | Runtime | Bind one source ID to a local file/database and adapter settings. |
| [`boolean_type`](types/README.md#boolean_type) | Type | Declare a Boolean scalar type. |
| [`case`](expressions/comparison-and-logic.md#case) | Expression | Conditional expression (`if condition then ... else ...`). |
| [`cast`](expressions/arithmetic-and-precision.md#cast) | Expression | Explicit type conversion. |
| [`coalesce`](expressions/comparison-and-logic.md#coalesce) | Expression | Return the first non-null expression value. |
| [`column`](builders/outputs-features-recipes.md#column) | Builder | Declare a named output column expression. |
| [`date_type`](types/README.md#date_type) | Type | Declare a calendar date (`YYYY-MM-DD`) scalar type. |
| [`days_between`](expressions/dates.md#days_between) | Expression | How many days one date is after another. |
| [`decimal_type`](types/README.md#decimal_type) | Type | Declare an exact base-10 decimal scalar type (up to 38 digits). |
| [`divide`](expressions/arithmetic-and-precision.md#divide) | Expression | The exact quotient (`left / right`) as a decimal, rounded once to a declared scale. |
| [`equal`](expressions/comparison-and-logic.md#equal) | Expression | Exact equality comparison (`left == right`). |
| [`feature`](expressions/references-and-literals.md#feature) | Expression | Reference a reusable feature declared in `recipe.features`. |
| [`feature_declaration`](builders/outputs-features-recipes.md#feature_declaration) | Builder | Declare a named reusable expression in a recipe. |
| [`field`](builders/sources-and-schema.md#field) | Builder | Project a source column or JSON pointer into a typed field. |
| [`FORMAT_VERSION`](builders/README.md#format_version) | Constant | Builder format version string (`"0.1"`). |
| [`int64_type`](types/README.md#int64_type) | Type | Declare a signed 64-bit integer scalar type. |
| [`is_null`](expressions/comparison-and-logic.md#is_null) | Expression | Return `True` if an expression evaluates to null, else `False`. |
| [`join_text`](expressions/text.md#join_text) | Expression | Text values one after another, with a separator between them. |
| [`less`](expressions/comparison-and-logic.md#less) | Expression | Strict less-than comparison (`left < right`). |
| [`less_equal`](expressions/comparison-and-logic.md#less_equal) | Expression | Less-than-or-equal comparison (`left <= right`). |
| [`lit`](expressions/references-and-literals.md#lit) | Expression | Wrap an exact Python scalar as a literal expression. |
| [`lower`](expressions/text.md#trim-upper-and-lower) | Expression | The text in small letters. |
| [`months`](builders/populations-and-allocation.md#months) | Builder | Declare a finite calendar-month period set (`YYYY-MM`). |
| [`multiply`](expressions/arithmetic-and-precision.md#multiply) | Expression | Exact integer or decimal multiplication (`left * right`). |
| [`not_`](expressions/comparison-and-logic.md#not_) | Expression | Three-valued logical NOT. |
| [`or_`](expressions/comparison-and-logic.md#or_) | Expression | Three-valued logical OR. |
| [`output`](builders/outputs-features-recipes.md#output) | Builder | Declare an output table anchored at a source or population. |
| [`pad`](expressions/text.md#pad) | Expression | Fill a text to a length with one character. |
| [`part`](expressions/text.md#part) | Expression | One of the parts of a text between separators. |
| [`period_match`](builders/relationships.md#period_match) | Builder | Match a population's period key against a target date's calendar month. |
| [`policy`](builders/runtime-bindings-policy.md#policy) | Runtime | Declare runtime access roots, limits, placement, transfers, and evidence policy. |
| [`population`](builders/populations-and-allocation.md#population) | Builder | Declare an explicit recipient × period output population. |
| [`quantize`](expressions/arithmetic-and-precision.md#quantize) | Expression | Round a decimal expression to an explicit scale and rounding mode. |
| [`range_key`](builders/relationships.md#range_key) | Builder | Add a numeric range predicate (e.g., weight breaks) to a relationship. |
| [`recipe`](builders/outputs-features-recipes.md#recipe) | Builder | Assemble a complete portable `.iresiphi` recipe dictionary. |
| [`ref`](expressions/references-and-literals.md#ref) | Expression | Reference a field on a source, population, or to-one relationship path. |
| [`relationship`](builders/relationships.md#relationship) | Builder | Declare a typed, directional join between sources or populations. |
| [`replace`](expressions/text.md#replace) | Expression | Replace every match of a text. |
| [`slice`](expressions/text.md#slice) | Expression | Some characters of a text. |
| [`source`](builders/sources-and-schema.md#source) | Builder | Declare a source projection, record identity, grain, and uniqueness checks. |
| [`string_type`](types/README.md#string_type) | Type | Declare a UTF-8 string scalar type. |
| [`subtract`](expressions/arithmetic-and-precision.md#subtract) | Expression | Exact integer or decimal subtraction (`left - right`). |
| [`tagged`](types/README.md#tagged) | Type | Convert an exact Python scalar into its tagged transport dictionary. |
| [`trim`](expressions/text.md#trim-upper-and-lower) | Expression | The text without white space at either end. |
| [`unique_key`](builders/sources-and-schema.md#unique_key) | Builder | Declare a per-line business-key uniqueness check on a source. |
| [`upper`](expressions/text.md#trim-upper-and-lower) | Expression | The text in capital letters. |
| [`valid_on`](expressions/comparison-and-logic.md#valid_on) | Expression | Evaluate half-open date validity (`valid_from <= date < valid_to`). |
| [`validity`](builders/relationships.md#validity) | Builder | Add effective-date window qualification to a relationship. |

---

## All Methods & Properties by Class

| Class | Methods | Properties / Attributes |
| --- | --- | --- |
| [`BatchIterator`](classes/batch-iterator.md) | [`__iter__`](classes/batch-iterator.md#__iter__), [`__next__`](classes/batch-iterator.md#__next__) | — |
| [`CancellationToken`](classes/cancellation-token.md) | [`cancel`](classes/cancellation-token.md#cancel), [`cancel_at`](classes/cancellation-token.md#cancel_at) | [`cancelled`](classes/cancellation-token.md#cancelled) |
| [`Catalog`](classes/catalog.md) | [`close`](classes/catalog.md#close) (context manager) | [`closed`](classes/catalog.md#closed) |
| [`ExecutionContext`](classes/execution-context.md) | [`run`](classes/execution-context.md#run) | — |
| [`Expr`](classes/expr.md) | [`divide`](classes/expr.md#divide), [`round`](classes/expr.md#round), [`is_in`](classes/expr.md#is_in), [`is_null`](classes/expr.md#is_null), [`trim`, `upper`, `lower`, `slice`, `part`, `replace`, `pad_start`, `pad_end`](classes/expr.md#text), [`add_days`, `add_months`, `days_since`](classes/expr.md#dates), [`to_text`, `to_integer`, `to_decimal`, `to_date`, `to_boolean`](classes/expr.md#conversions), [`sum`, `min`, `max`](classes/expr.md#sum-min-max), [`average`](classes/expr.md#average), [`count_distinct`](classes/expr.md#count_distinct), [`single`](classes/expr.md#single), operators (`+ - * -x abs == != < <= > >= & \| ~`) | — |
| [`Field`](classes/field.md) | [`__set_name__`, `__get__`](classes/field.md#descriptor-protocol) | [`name`, `kind`, `path`, `nullable`, `month`](classes/field.md#attributes) |
| [`HandleClosedError`](exceptions/handle-closed-error.md) | Inherited from [`IresiphiError`](exceptions/iresiphi-error.md) | [`code`, `phase`, `subject`, `record`, `report`](exceptions/handle-closed-error.md#inherited-attributes) |
| [`IresiphiError`](exceptions/iresiphi-error.md) | [`__str__`, `__reduce__`](exceptions/iresiphi-error.md#methods-and-formatting) | [`code`, `phase`, `message`, `context`, `severity`, `subject`, `check`, `remediation`, `loosens`, `others`, `record`, `report`, `report_id`](exceptions/iresiphi-error.md#attributes) |
| [`Output`](classes/output.md) | [`__getitem__`, `__getattr__`, `__dir__`, `__repr__`](classes/output.md#column-access-and-protocols) | Declared output columns |
| [`Pipeline`](classes/pipeline.md) | [`explain`](classes/pipeline.md#explain), [`collect`](classes/pipeline.md#collect), [`run`](classes/pipeline.md#run) | — |
| [`Recipe`](classes/recipe.md) | [`from_json`](classes/recipe.md#from_json), [`to_json`](classes/recipe.md#to_json), [`canonical_json`](classes/recipe.md#canonical_json), [`to_dict`](classes/recipe.md#to_dict), [`validate`](classes/recipe.md#validate), [`explain`](classes/recipe.md#explain), [`draw`](classes/recipe.md#draw), [`bundle_from`](classes/recipe.md#bundle_from), [`bundle_definition`](classes/recipe.md#bundle_definition), [`save`](classes/recipe.md#save), [`copy`](classes/recipe.md#copy), [`close`](classes/recipe.md#close) (context manager) | [`name`](classes/recipe.md#name), [`format_version`](classes/recipe.md#format_version), [`hash`](classes/recipe.md#hash), [`closed`](classes/recipe.md#closed) |
| [`Record`](classes/record.md) | [`lookup`](classes/record.md#lookup), [`details`](classes/record.md#details), [`__init_subclass__`](classes/record.md#subclassing-schema-declaration) | Declared [`Field`](classes/field.md) attributes |
| [`RowIterator`](classes/row-iterator.md) | [`__iter__`](classes/row-iterator.md#__iter__), [`__next__`](classes/row-iterator.md#__next__) | — |
| [`RunCancelled`](exceptions/run-cancelled.md) | Inherited from [`IresiphiError`](exceptions/iresiphi-error.md) | [`code`, `phase`, `report`, `report_id`](exceptions/run-cancelled.md#inherited-attributes) |
| [`RunInterrupted`](exceptions/run-interrupted.md) | Inherited from [`RunCancelled`](exceptions/run-cancelled.md) and `KeyboardInterrupt` | [`code`, `phase`, `report`, `report_id`](exceptions/run-interrupted.md#dual-inheritance) |
| [`RunResult`](classes/run-result.md) | [`schema`](classes/run-result.md#schema), [`row_count`](classes/run-result.md#row_count), [`batch`](classes/run-result.md#batch), [`rows`](classes/run-result.md#rows), [`batches`](classes/run-result.md#batches), [`evidence_count`](classes/run-result.md#evidence_count), [`evidence`](classes/run-result.md#evidence), [`evidence_batches`](classes/run-result.md#evidence_batches), [`close`](classes/run-result.md#close) (context manager) | [`run_id`](classes/run-result.md#run_id), [`status`](classes/run-result.md#status), [`manifest`](classes/run-result.md#manifest), [`diagnostics`](classes/run-result.md#diagnostics), [`outputs`](classes/run-result.md#outputs), [`batch_row_limit`](classes/run-result.md#batch_row_limit), [`closed`](classes/run-result.md#closed) |
