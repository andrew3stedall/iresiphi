# `IresiphiError`

[Home](../README.md) · [Exceptions](README.md) · **`IresiphiError`**

Base exception class for all structured failures raised by Iresiphi.

Every `IresiphiError` carries the complete Rust diagnostic record. Programmatic callers and agents should branch on **`code`**, **`phase`**, and **`context`** (the stable interface), rather than parsing `message` text.

- **Base class**: `Exception`
- **Subclasses**: [`HandleClosedError`](handle-closed-error.md), [`RunCancelled`](run-cancelled.md), [`RunInterrupted`](run-interrupted.md)

---

## Constructor

```python
iresiphi.IresiphiError(
    record: Mapping[str, Any],
    report: RunResult | None = None,
    report_id: str | None = None,
)
```

### Arguments

- **`record`** *(required)*: Structured diagnostic dictionary produced by Rust (copied via `dict(record)`).
- **`report`** *(optional, default `None`)*: Owning [`RunResult`](../classes/run-result.md) handle for failures that occurred during a run.
- **`report_id`** *(optional, default `None`)*: Run ID of the owning report; falls back to `record.get("report_id")` when `None`.

---

## Attributes

| Attribute | Type | Description |
| --- | --- | --- |
| `code` | `str \| None` | Stable machine-readable error code (e.g., `"MISSING_BINDING"`, `"TYPE_MISMATCH"`, `"POLICY_DENIED"`, `"RESOURCE_LIMIT"`). |
| `phase` | `str \| None` | Lifecycle phase where the error arose (`"validation"`, `"portability"`, `"binding"`, `"policy"`, `"execution"`, `"result"`, `"python"`, `"cancellation"`, `"cleanup"`, etc.). |
| `message` | `str \| None` | Human-readable explanation. Never contains raw source data values; not a stable API contract. |
| `context` | `str \| None` | Optional structured context text from Rust. |
| `severity` | `str \| None` | `"error"` or `"warning"`. |
| `subject` | `str \| None` | Declaration identifier affected (e.g., `"source:rates"`, `"relationship:a_rate"`, `"output:review"`, `"population:customer_month"`). |
| `check` | `str \| None` | Check identifier that produced the diagnostic (e.g., `"data.types"`, `"data.identity"`, `"budget"`). |
| `remediation` | `str \| None` | How to correct the problem. |
| `loosens` | `str \| None` | How to accept the problem instead, if there is a way, such as raising a limit. It corrects nothing, so whoever reviews the recipe or policy should see it. |
| `others` | `list[dict]` | Records of the further faults in the same recipe. See [Several mistakes at once](README.md#several-mistakes-at-once). |
| `record` | `dict[str, Any]` | Complete diagnostic dictionary, including `affected_outputs`, `affected_count`, `count_status` (`"exact"` or `"unknown"`), `samples` (up to 20 source locations), `samples_truncated`, `values` (only when `policy.diagnostic_values=True`), and `report_id`. `affected_outputs`: Every output that depends on the declaration the diagnostic names: through its anchor, stacked outputs, the fields and totals it reads, the lookups those depend on, and a population's recipients and period source. It lists outputs that could be affected, worked out from the recipe; `affected_count` says how many records were. |
| `report` | [`RunResult`](../classes/run-result.md) `\| None` | Owning [`RunResult`](../classes/run-result.md) handle for run failures, holding the full `manifest` and `diagnostics`. `None` for pre-run errors (e.g., static validation or portability errors). |
| `report_id` | `str \| None` | Run ID of `report`, if any. |

---

## Methods and Formatting

| Method | Behavior |
| --- | --- |
| `__str__()` | Formats as `"{code} [{phase}] {subject}: {message}"` (omitting `subject` if absent). If `record["values"]` is non-empty (only with `diagnostic_values=True`), appends `"\nFound: <up to 3 JSON values>"`. Then come `How to fix: {remediation}` and `Or loosen the check: {loosens}` where they are set, and up to 20 of the `others`. |
| `__reduce__()` | Supports `pickle`: preserves `(self.record, None, self.report_id)` and drops the non-picklable Rust `report` handle. |

---

## Example

```python
import iresiphi as rsp

try:
    with rsp.run(recipe, files) as result:
        ...
except rsp.IresiphiError as err:
    print("code:", err.code, "phase:", err.phase, "subject:", err.subject)
    if err.report is not None:
        with err.report as report:
            print("run_id:", report.run_id, "diagnostics:", len(report.diagnostics))
```

---

## Edge Cases & Gotchas

- **Always close `err.report`**: When a run fails, `err.report` is an open Rust [`RunResult`](../classes/run-result.md) handle. Wrap it in `with err.report:` or call `err.report.close()` after inspecting `manifest`/`diagnostics`.
- **No raw data in errors by default**: Unless `rsp.policy(diagnostic_values=True)` is set, `record["values"]` is absent and error messages never leak source file paths or cell values.
- **`SOURCE_ACCESS` vs `POLICY_DENIED`**: A missing or unreadable bound file raises `SOURCE_ACCESS`; a path outside `read_roots`/`output_roots` or crossing a symlink raises `POLICY_DENIED`.
- **Authoring-time errors are standard Python exceptions**: Mistakes caught while constructing `Record`, `Expr`, or `output` (such as misspelled fields or `float` operands) raise `TypeError`, `ValueError`, `AttributeError`, or `KeyError`, not `IresiphiError`.

---

## See Also

- [Exceptions & Common Error Codes](README.md). Full hierarchy and error code catalog.
- [`HandleClosedError`](handle-closed-error.md). Closed handle access.
- [`RunCancelled`](run-cancelled.md). Cooperative cancellation.
- [`RunInterrupted`](run-interrupted.md). Ctrl-C / `KeyboardInterrupt`.
