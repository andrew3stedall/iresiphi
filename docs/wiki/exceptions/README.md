# Exceptions & Diagnostic Records

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · [Functions](../functions/README.md) · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · [Types](../types/README.md) · **Exceptions**

Every Iresiphi error carries a structured diagnostic record produced by Rust. Programmatic callers should inspect **`code`**, **`phase`**, and **`context`** (the stable interface), rather than parsing human-readable `message` text.

---

## Exception Hierarchy

```text
Exception
└── IresiphiError
    ├── HandleClosedError
    └── RunCancelled
        └── RunInterrupted (also inherits from KeyboardInterrupt)
```

| Exception | Trigger | Stable Code(s) | Carries `report`? |
| --- | --- | --- | --- |
| [`IresiphiError`](iresiphi-error.md) | Static validation, portability, binding, policy, execution, or budget failure. | Any stable code (see [Error Codes](#common-error-codes)) | On run failures (`RunResult`) |
| [`HandleClosedError`](handle-closed-error.md) | Accessing a closed [`Recipe`](../classes/recipe.md), [`Catalog`](../classes/catalog.md), or [`RunResult`](../classes/run-result.md) (or its [`BatchIterator`](../classes/batch-iterator.md) / [`RowIterator`](../classes/row-iterator.md)). | `"HANDLE_CLOSED"` | No (`None`) |
| [`RunCancelled`](run-cancelled.md) | Run stopped cooperatively via a [`CancellationToken`](../classes/cancellation-token.md). | `"CANCELLED"` | Yes (`RunResult`) |
| [`RunInterrupted`](run-interrupted.md) | `KeyboardInterrupt` (Ctrl-C) during a run or full validation. | `"CANCELLED"` or `"INTERRUPTED"` | Yes (`RunResult`, except `validate`) |

Each exception class has its own full reference page linked above; the summaries below give a quick overview alongside the stable error code table.

---

## `IresiphiError`

Base exception class for all structured Iresiphi errors.

### Syntax

```python
iresiphi.IresiphiError(
    record: dict,
    report: RunResult | None = None,
    report_id: str | None = None,
)
```

### Arguments

- **`record`** *(required)*: Structured diagnostic `dict` from the Rust core.
- **`report`** *(optional, default `None`)*: Owning [`RunResult`](../classes/run-result.md) handle for failed or cancelled runs.
- **`report_id`** *(optional, default `None`)*: Run ID of the owning report (defaults to `record["report_id"]`).

### Attributes

| Attribute | Type | Description |
| --- | --- | --- |
| `code` | `str \| None` | Stable machine-readable error code (e.g., `"MISSING_BINDING"`, `"TYPE_MISMATCH"`). |
| `phase` | `str \| None` | Lifecycle phase where the error arose (`"validation"`, `"portability"`, `"binding"`, `"policy"`, `"execution"`, `"result"`, `"python"`, `"cancellation"`, etc.). |
| `message` | `str \| None` | Human-readable explanation (never contains source data values; not a stable API contract). |
| `context` | `str \| None` | Optional structured context text from Rust. |
| `severity` | `str \| None` | `"error"` or `"warning"`. |
| `subject` | `str \| None` | Declaration identifier affected (e.g., `"source:rates"`, `"relationship:a_rate"`, `"output:review"`, `"population:customer_month"`). |
| `check` | `str \| None` | Check identifier that produced the diagnostic (e.g., `"data.types"`, `"data.identity"`, `"budget"`). |
| `remediation` | `str \| None` | How to correct the problem. |
| `loosens` | `str \| None` | How to accept the problem instead, if there is a way, such as raising a limit. It corrects nothing, so whoever reviews the recipe or policy should see it. |
| `others` | `list[dict]` | Records of the further faults in the same recipe. See [Several mistakes at once](#several-mistakes-at-once). |
| `record` | `dict` | Full Rust diagnostic record, including `affected_outputs`, `affected_count`, `count_status` (`"exact"` or `"unknown"`), `samples` (up to 20 source references), `samples_truncated`, `values` (only if `policy.diagnostic_values=True`), and `report_id`. `affected_outputs`: Every output that depends on the declaration the diagnostic names: through its anchor, stacked outputs, the fields and totals it reads, the lookups those depend on, and a population's recipients and period source. It lists outputs that could be affected, worked out from the recipe; `affected_count` says how many records were. |
| `report` | [`RunResult`](../classes/run-result.md) `\| None` | Owning [`RunResult`](../classes/run-result.md) handle for failed/cancelled runs. Retains `manifest` and `diagnostics`; close it when finished. |
| `report_id` | `str \| None` | Run ID of the owning report, if any. |

### Usage Notes

- `str(err)` formats as `"{code} [{phase}] {subject}: {message}"`, followed by a `How to fix: {remediation}` line. A problem that can also be accepted has an `Or loosen the check: {loosens}` line. Each part is left out when the record has none.
- A bound file that does not exist or cannot be opened is `SOURCE_ACCESS`. `POLICY_DENIED` means the policy refused the path: it is outside the allowed roots or goes through a symlink. Messages name the source and never print its path.
- `IresiphiError` supports pickling (`__reduce__`); note that the live `report` handle is dropped (`None`) when pickled, while `record` and `report_id` are preserved.
- Always close `err.report` when catching run failures if `err.report is not None`.

### Example

```python
import iresiphi
from iresiphi import build as b

try:
    b.lit(3.14)  # binary float is rejected
except iresiphi.IresiphiError as err:
    print("code:", err.code)
    print("phase:", err.phase)
    print("remediation:", err.remediation)
# code: NON_PORTABLE
# phase: portability
# remediation: Use int, decimal.Decimal, datetime.date, str, bool or None.
```

### Several mistakes at once

A recipe is checked as a whole, so one error lists every mistake found in it. The first is the error itself, and `err.others` has the records of the rest.

```python
import iresiphi
from iresiphi import build as b

fields = {"id": b.field("id", b.string_type()), "qty": b.field("qty", b.int64_type())}
doc = b.recipe(
    "demo",
    [b.source("lines", fields, ["id"])],
    [
        b.output("review", "lines", [
            b.column("id", b.ref("lines", "idd")),
            b.column("twice", b.add(b.ref("lines", "qty"), b.lit("2"))),
        ]),
    ],
)
try:
    iresiphi.Recipe(doc)
except iresiphi.IresiphiError as err:
    print(err)
```

```text
MISSING_REFERENCE [validation] output:review/column:id: field lines.idd
How to fix: Declare the referenced source, field, feature or relationship.
1 more fault:
- TYPE_MISMATCH output:review/column:twice: arithmetic requires same numeric domains
  How to fix: Declare matching types or add an explicit cast.
```

- What relies on a declaration with a fault is not checked. The errors that would follow from that fault are therefore not listed, and correcting it can bring up a mistake that it hid.
- A name that is not declared is listed once, with the other places that use it.
- Mistakes that Python finds while your code builds the recipe, such as a misspelled field of a `Record`, stop on their own line and come one at a time.

---

## `HandleClosedError`

Subclass of [`IresiphiError`](#iresiphierror) raised with `code == "HANDLE_CLOSED"` when any operation is attempted on a closed [`Recipe`](../classes/recipe.md), [`Catalog`](../classes/catalog.md), [`RunResult`](../classes/run-result.md), or on a [`BatchIterator`](../classes/batch-iterator.md) whose owning `RunResult` was closed.

### Example

```python
import iresiphi
from iresiphi import build as b

doc = b.recipe(
    "demo",
    [b.source("s", {"id": b.field("id", b.string_type())}, ["id"])],
    [b.output("o", "s", [b.column("id", b.ref("s", "id"))])],
)
recipe = iresiphi.Recipe(doc)
recipe.close()

try:
    _ = recipe.hash
except iresiphi.HandleClosedError as err:
    assert err.code == "HANDLE_CLOSED"
```

---

## `RunCancelled`

Subclass of [`IresiphiError`](#iresiphierror) raised when a run stops cooperatively because its [`CancellationToken`](../classes/cancellation-token.md) was cancelled.

### Usage Notes

- `err.report` holds the [`RunResult`](../classes/run-result.md) with `err.report.status == "cancelled"`, its `manifest`, and its `diagnostics`.
- Remember to call `err.report.close()` (or use `with err.report:`) after inspecting it.

### Example

```python
import iresiphi

token = iresiphi.CancellationToken()
token.cancel_at("parse")

try:
    iresiphi.run(recipe, bindings, policy, cancel=token)
except iresiphi.RunCancelled as err:
    with err.report as report:
        print(err.code, report.status, report.run_id)
```

---

## `RunInterrupted`

Subclass of **both** [`RunCancelled`](#runcancelled) and Python's built-in `KeyboardInterrupt`, raised when Ctrl-C arrives during [`ExecutionContext.run`](../classes/execution-context.md#run), [`iresiphi.run`](../functions/README.md#run), [`Pipeline.collect`](../classes/pipeline.md#collect), [`Pipeline.run`](../classes/pipeline.md#run), or [`Recipe.validate(..., data_checks="full")`](../classes/recipe.md#validate).

### Usage Notes

- Because it inherits from `KeyboardInterrupt`, standard `except KeyboardInterrupt:` handlers catch it naturally; catching `except iresiphi.RunInterrupted as err:` also gives access to `err.report`.
- If the interrupt arrived **after** the Rust worker already finished and committed its bundle, `err.code` is `"INTERRUPTED"` and `err.report.status` reflects the real terminal status (`"succeeded"` or `"succeeded_with_unresolved"`): **committed results are never revoked**.

### Example

```python
import iresiphi

try:
    with iresiphi.run(recipe, bindings, policy, destination=bundle_dir) as result:
        print(result.status)
except iresiphi.RunInterrupted as err:
    with err.report as report:
        if report.status in ("succeeded", "succeeded_with_unresolved"):
            print("Run already committed before Ctrl-C:", report.status)
        else:
            print("Run cancelled on Ctrl-C:", err.code)
```

---

## Common Error Codes

| Category | Codes | Typical Cause |
| --- | --- | --- |
| **Portability & Recipe** | `NON_PORTABLE`, `INVALID_RECIPE`, `DUPLICATE_ID`, `DUPLICATE_JSON_KEY`, `MISSING_REFERENCE`, `FORWARD_REFERENCE`, `DEPENDENCY_CYCLE`, `INVALID_GROUPING`, `INVALID_WINDOW`, `INVALID_TIERS`, `NAME_CONFLICT`, `UNSUPPORTED_VERSION`, `UNSUPPORTED_OPERATION`, `UNSUPPORTED_CAPABILITY`, `UNDECLARED_CAPABILITY` | Invalid builder value (such as `float` or naive `datetime`), unknown field, cycle, invalid grouping/window/tiers, missing `"population"` / `"allocation"` in `required_capabilities`, or catalog alias collision. |
| **Types & Expressions** | `TYPE_MISMATCH`, `INVALID_PATH`, `GRAIN_VIOLATION`, `INVALID_CAST`, `INVALID_EXPRESSION`, `EXPRESSION_DEPTH`, `INVALID_REGEX`, `PRECISION_OVERFLOW`, `ARITHMETIC_OVERFLOW`, `DIVISION_BY_ZERO`, `TEXT_TOO_LONG`, `DATE_OUT_OF_RANGE`, `VALUE_OUT_OF_RANGE`, `CONTEXT_NOT_CONSTANT` | Type mismatch, ambiguous/undeclared relationship path, reading a finer source without aggregating, nesting deeper than 18 expression nodes, invalid regex, exceeding 38 decimal digits, dividing by zero, joining or replacing text past 1 MiB, or moving a date outside the years 1 to 9999. |
| **Data & Source Integrity** | `INVALID_VALUE`, `INVALID_DECIMAL`, `INVALID_DATE`, `INVALID_TIMESTAMP`, `INVALID_TIMEZONE`, `NULL_REQUIRED`, `NULL_IDENTITY`, `DUPLICATE_IDENTITY`, `DUPLICATE_BUSINESS_KEY`, `INVALID_INTERVAL`, `INVALID_PROJECTION`, `INVALID_CSV`, `INVALID_JSON`, `INVALID_XLSX`, `INVALID_PDF`, `INVALID_SQLITE`, `XLSX_CELL_ERROR`, `XLSX_MERGED_CELL`, `FORMULA_CACHE_MISSING`, `FORMULA_CACHE_UNCERTAIN`, `XLSX_QUANTIZATION_REQUIRED` | Corrupt input data, invalid/WAL SQLite database or one with an unfinished write, missing/duplicate source identity, business-key duplicate (`unique_key`), bad date/timestamp interval (`valid_from >= valid_to`), or uncached XLSX formula. |
| **Lookups & Details** | `CARDINALITY_VIOLATION`, `LOOKUP_AMBIGUOUS`, `LOOKUP_DUPLICATE_CANDIDATES`, `LOOKUP_UNMATCHED`, `ORPHAN_DETAIL`, `DETAIL_MULTIPLE_PARENTS`, `IMPOSSIBLE_STATUS` | Strict lookup violation, ambiguous or agreeing-duplicate lookup candidates, unmatched lookup keys, detail parent issues, or a warning that `_status` is compared with a word the rows never have. |
| **Populations & Allocations** | `INVALID_POPULATION`, `INVALID_PERIOD`, `POPULATION_UNMATCHED`, `INVALID_ALLOCATION`, `ALLOCATION_NULL_WEIGHT`, `ALLOCATION_NEGATIVE_WEIGHT`, `ALLOCATION_ZERO_WEIGHT`, `ALLOCATION_NO_RECIPIENTS`, `ALLOCATION_MISSING_QUANTITY`, `ALLOCATION_CONSERVATION` | Invalid period key or boundaries, unmatched activity rows (warning), missing/negative/zero weights, or conservation failure. |
| **Access, Runtime & Handles** | `MISSING_BINDING`, `UNKNOWN_SOURCE`, `INVALID_BINDING`, `INVALID_BUNDLE_FORMAT`, `UNSUPPORTED_ADAPTER`, `INVALID_POLICY`, `POLICY_DENIED`, `PLACEMENT_INFEASIBLE`, `SOURCE_ACCESS`, `SOURCE_CHANGED`, `RESOURCE_LIMIT`, `RUN_BUSY`, `UNKNOWN_OUTPUT`, `OUTPUT_WRITTEN`, `HANDLE_CLOSED`, `CANCELLED`, `INTERRUPTED` | Missing or unreadable bound file (`SOURCE_ACCESS`), a file for a source the recipe does not have (`UNKNOWN_SOURCE`), invalid bundle format (`INVALID_BUNDLE_FORMAT`), rows or evidence read from a result whose run wrote them to its destination (`OUTPUT_WRITTEN`), file outside allowed roots (`POLICY_DENIED`), `require_source` placement cannot be satisfied (`PLACEMENT_INFEASIBLE`), unknown adapter setting, policy limit exceeded, concurrent runs on one `ExecutionContext`, or closed handle access. |

---

## See Also

- [`RunResult.diagnostics`](../classes/run-result.md#diagnostics). Inspecting warnings and errors from a completed run.
- [`build.policy`](../builders/runtime-bindings-policy.md#policy). Enabling `diagnostic_values=True` and tuning `limits`.
- [`CancellationToken`](../classes/cancellation-token.md). Cooperative cancellation.
