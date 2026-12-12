# All Symbols (Alphabetical)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Classes](classes/README.md) · [Functions](functions/README.md) · [Builders](builders/README.md) · [Expressions](expressions/README.md) · [Types](types/README.md) · [Exceptions](exceptions/README.md)

Complete alphabetical index of every public class, method, property, top-level function, builder, constant, and exception in `iresiphi` (`0.1.0`).

---

## Classes

| Symbol | Module | Summary |
| --- | --- | --- |
| [`BatchIterator`](classes/batch-iterator.md) | `iresiphi._native` | Lazy iterator yielding bounded lists of copied rows or evidence records. |
| [`CancellationToken`](classes/cancellation-token.md) | `iresiphi` | Cooperative thread-safe cancellation handle for active runs. |
| [`Catalog`](classes/catalog.md) | `iresiphi` | In-memory collection of reusable source, relationship, and feature declarations. |
| [`ExecutionContext`](classes/execution-context.md) | `iresiphi` | Serialized execution runtime (one active run at a time). |
| [`Pipeline`](classes/pipeline.md) | `iresiphi` | Deferred binding of a recipe, bindings, and policy prior to execution. |
| [`Recipe`](classes/recipe.md) | `iresiphi` | Rust-owned validated `.iresiphi` recipe handle. |
| [`RunResult`](classes/run-result.md) | `iresiphi` | Rust-owned finished run report, tables, manifest, diagnostics, and evidence. |

---

## Writing a recipe (`iresiphi`)

[Write a recipe in Python](../authoring.md) explains each of these.

| Symbol | Kind | Summary |
| --- | --- | --- |
| `allocate` | Function | A population row's share of a looked-up quantity. |
| `case`, `coalesce` | Function | Choose a value by a condition, or take the first that is not null. |
| `count` | Function | Count detail rows, rows of a group, or their non-null values. |
| `Expr`, `Field`, `Output` | Class | The types of a value, a declared field and a finished table, for annotations. |
| `in_month`, `in_range`, `valid_on` | Function | Conditions for `when=` on a lookup or details. |
| `output` | Function | A table, with `one_row_per`, `columns`, `eligible`, `filter` and `include`. |
| `population` | Function | One row for every record in every month. |
| `Record` | Class | Base class that names the fields and identity of one row. |
| `recipe` | Function | Collect outputs, and what they use, into a [`Recipe`](classes/recipe.md). |
| `source` | Function | A named input, as rows of a `Record`. |
| `status` | Function | Whether a row resolved. |
| `text`, `decimal`, `integer`, `boolean`, `date`, `month` | Function | Declare a field of a `Record`. |

---

## Exceptions

| Symbol | Base Class | Summary |
| --- | --- | --- |
| [`HandleClosedError`](exceptions/README.md#handleclosederror) | [`IresiphiError`](exceptions/README.md#iresiphierror) | Raised (`HANDLE_CLOSED`) when using a closed `Recipe`, `Catalog`, or `RunResult`. |
| [`IresiphiError`](exceptions/README.md#iresiphierror) | `Exception` | Base structured error carrying a full Rust diagnostic record and optional run report. |
| [`RunCancelled`](exceptions/README.md#runcancelled) | [`IresiphiError`](exceptions/README.md#iresiphierror) | Raised when a run stops via a [`CancellationToken`](classes/cancellation-token.md). |
| [`RunInterrupted`](exceptions/README.md#runinterrupted) | [`RunCancelled`](exceptions/README.md#runcancelled), `KeyboardInterrupt` | Raised when a `KeyboardInterrupt` cancels or follows a run. |

---

## Top-Level Functions & Constants (`iresiphi`)

| Symbol | Kind | Summary |
| --- | --- | --- |
| [`__version__`](functions/README.md#constants) | Constant | Installed package version (`"0.1.0"`). |
| [`cleanup_staging`](functions/README.md#cleanup_staging) | Function | Remove abandoned run-owned staging directories under an allowed output root. |
| [`explain`](functions/README.md#explain) | Function | Inspect a recipe's logical plan, lineage, and optional bound execution plan. |
| [`FORMAT_VERSION`](functions/README.md#constants) | Constant | Supported `.iresiphi` recipe format version (`"0.1"`). |
| [`from_tagged`](functions/README.md#from_tagged) | Function | Convert a tagged exact JSON value into its exact Python scalar equivalent. |
| [`load`](functions/README.md#load) | Function | Read and validate a `.iresiphi` JSON file from disk into a [`Recipe`](classes/recipe.md). |
| [`MAX_BATCH_ROWS`](functions/README.md#constants) | Constant | Hard ceiling on rows copied per batch (`8192`). |
| [`plan`](functions/README.md#plan) | Function | Create a deferred [`Pipeline`](classes/pipeline.md) without touching sources. |
| [`read_bundle`](functions/README.md#read_bundle) | Function | Read a committed output directory bundle into exact Python row dicts. |
| [`run`](functions/README.md#run) | Function | Execute a recipe on a fresh [`ExecutionContext`](classes/execution-context.md). |
| [`save`](functions/README.md#save) | Function | Write a [`Recipe`](classes/recipe.md) to a new `.iresiphi` file on disk. |
| [`validate`](functions/README.md#validate) | Function | Run static or bound validation checks on a [`Recipe`](classes/recipe.md). |

---

## Recipe Builders & Expressions (`iresiphi.build`)

| Symbol | Category | Summary |
| --- | --- | --- |
| [`add`](expressions/arithmetic-and-precision.md#add) | Expression | Exact integer or decimal addition (`left + right`). |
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
| [`decimal_type`](types/README.md#decimal_type) | Type | Declare an exact base-10 decimal scalar type (up to 38 digits). |
| [`divide`](expressions/arithmetic-and-precision.md#divide) | Expression | The exact quotient (`left / right`) as a decimal, rounded once to a declared scale. |
| [`equal`](expressions/comparison-and-logic.md#equal) | Expression | Exact equality comparison (`left == right`). |
| [`feature`](expressions/references-and-literals.md#feature) | Expression | Reference a reusable feature declared in `recipe.features`. |
| [`feature_declaration`](builders/outputs-features-recipes.md#feature_declaration) | Builder | Declare a named reusable expression in a recipe. |
| [`field`](builders/sources-and-schema.md#field) | Builder | Project a source column or JSON pointer into a typed field. |
| [`FORMAT_VERSION`](builders/README.md#format_version) | Constant | Builder format version string (`"0.1"`). |
| [`int64_type`](types/README.md#int64_type) | Type | Declare a signed 64-bit integer scalar type. |
| [`is_null`](expressions/comparison-and-logic.md#is_null) | Expression | Return `True` if an expression evaluates to null, else `False`. |
| [`less`](expressions/comparison-and-logic.md#less) | Expression | Strict less-than comparison (`left < right`). |
| [`less_equal`](expressions/comparison-and-logic.md#less_equal) | Expression | Less-than-or-equal comparison (`left <= right`). |
| [`lit`](expressions/references-and-literals.md#lit) | Expression | Wrap an exact Python scalar as a literal expression. |
| [`months`](builders/populations-and-allocation.md#months) | Builder | Declare a finite calendar-month period set (`YYYY-MM`). |
| [`multiply`](expressions/arithmetic-and-precision.md#multiply) | Expression | Exact integer or decimal multiplication (`left * right`). |
| [`not_`](expressions/comparison-and-logic.md#not_) | Expression | Three-valued logical NOT. |
| [`or_`](expressions/comparison-and-logic.md#or_) | Expression | Three-valued logical OR. |
| [`output`](builders/outputs-features-recipes.md#output) | Builder | Declare an output table anchored at a source or population. |
| [`period_match`](builders/relationships.md#period_match) | Builder | Match a population's period key against a target date's calendar month. |
| [`policy`](builders/runtime-bindings-policy.md#policy) | Runtime | Declare runtime access roots, limits, placement, transfers, and evidence policy. |
| [`population`](builders/populations-and-allocation.md#population) | Builder | Declare an explicit recipient × period output population. |
| [`quantize`](expressions/arithmetic-and-precision.md#quantize) | Expression | Round a decimal expression to an explicit scale and rounding mode. |
| [`range_key`](builders/relationships.md#range_key) | Builder | Add a numeric range predicate (e.g., weight breaks) to a relationship. |
| [`recipe`](builders/outputs-features-recipes.md#recipe) | Builder | Assemble a complete portable `.iresiphi` recipe dictionary. |
| [`ref`](expressions/references-and-literals.md#ref) | Expression | Reference a field on a source, population, or to-one relationship path. |
| [`relationship`](builders/relationships.md#relationship) | Builder | Declare a typed, directional join between sources or populations. |
| [`source`](builders/sources-and-schema.md#source) | Builder | Declare a source projection, record identity, grain, and uniqueness checks. |
| [`string_type`](types/README.md#string_type) | Type | Declare a UTF-8 string scalar type. |
| [`subtract`](expressions/arithmetic-and-precision.md#subtract) | Expression | Exact integer or decimal subtraction (`left - right`). |
| [`tagged`](types/README.md#tagged) | Type | Convert an exact Python scalar into its tagged transport dictionary. |
| [`unique_key`](builders/sources-and-schema.md#unique_key) | Builder | Declare a per-line business-key uniqueness check on a source. |
| [`valid_on`](expressions/comparison-and-logic.md#valid_on) | Expression | Evaluate half-open date validity (`valid_from <= date < valid_to`). |
| [`validity`](builders/relationships.md#validity) | Builder | Add effective-date window qualification to a relationship. |

---

## All Methods & Properties by Class

| Class | Methods | Properties |
| --- | --- | --- |
| [`BatchIterator`](classes/batch-iterator.md) | [`__iter__`](classes/batch-iterator.md#__iter__), [`__next__`](classes/batch-iterator.md#__next__) | — |
| [`CancellationToken`](classes/cancellation-token.md) | [`cancel`](classes/cancellation-token.md#cancel), [`cancel_at`](classes/cancellation-token.md#cancel_at) | [`cancelled`](classes/cancellation-token.md#cancelled) |
| [`Catalog`](classes/catalog.md) | [`close`](classes/catalog.md#close) (context manager) | [`closed`](classes/catalog.md#closed) |
| [`ExecutionContext`](classes/execution-context.md) | [`run`](classes/execution-context.md#run) | — |
| [`Pipeline`](classes/pipeline.md) | [`explain`](classes/pipeline.md#explain), [`collect`](classes/pipeline.md#collect), [`run`](classes/pipeline.md#run) | — |
| [`Recipe`](classes/recipe.md) | [`from_json`](classes/recipe.md#from_json), [`to_json`](classes/recipe.md#to_json), [`canonical_json`](classes/recipe.md#canonical_json), [`to_dict`](classes/recipe.md#to_dict), [`validate`](classes/recipe.md#validate), [`explain`](classes/recipe.md#explain), [`bundle_from`](classes/recipe.md#bundle_from), [`bundle_definition`](classes/recipe.md#bundle_definition), [`copy`](classes/recipe.md#copy), [`close`](classes/recipe.md#close) (context manager) | [`name`](classes/recipe.md#name), [`format_version`](classes/recipe.md#format_version), [`hash`](classes/recipe.md#hash), [`closed`](classes/recipe.md#closed) |
| [`RunResult`](classes/run-result.md) | [`schema`](classes/run-result.md#schema), [`row_count`](classes/run-result.md#row_count), [`batch`](classes/run-result.md#batch), [`rows`](classes/run-result.md#rows), [`batches`](classes/run-result.md#batches), [`evidence_count`](classes/run-result.md#evidence_count), [`evidence`](classes/run-result.md#evidence), [`evidence_batches`](classes/run-result.md#evidence_batches), [`close`](classes/run-result.md#close) (context manager) | [`run_id`](classes/run-result.md#run_id), [`status`](classes/run-result.md#status), [`manifest`](classes/run-result.md#manifest), [`diagnostics`](classes/run-result.md#diagnostics), [`outputs`](classes/run-result.md#outputs), [`batch_row_limit`](classes/run-result.md#batch_row_limit), [`closed`](classes/run-result.md#closed) |
