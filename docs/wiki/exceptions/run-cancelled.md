# `RunCancelled`

[Home](../README.md) · [Exceptions](README.md) · **`RunCancelled`**

Raised when an active run stops cooperatively because its [`CancellationToken`](../classes/cancellation-token.md) was cancelled (via [`token.cancel()`](../classes/cancellation-token.md#cancel) or [`token.cancel_at()`](../classes/cancellation-token.md#cancel_at)).

- **Base class**: [`IresiphiError`](iresiphi-error.md)
- **Subclass**: [`RunInterrupted`](run-interrupted.md)
- **Stable code**: `"CANCELLED"` (or `"INTERRUPTED"` on [`RunInterrupted`](run-interrupted.md) when the run had already finished)
- **`report`**: An open [`RunResult`](../classes/run-result.md) with `report.status == "cancelled"`

---

## Inherited Attributes

Inherits all attributes from [`IresiphiError`](iresiphi-error.md):

| Attribute | Typical Value |
| --- | --- |
| `code` | `"CANCELLED"` |
| `phase` | Execution phase where cancellation took effect (e.g., `"execution"` or `"cancellation"`). |
| `report` | Open [`RunResult`](../classes/run-result.md) carrying `run_id`, `status == "cancelled"`, `manifest`, and `diagnostics`. |
| `report_id` | Same as `report.run_id`. |

---

## Example

```python
import iresiphi as rsp

token = rsp.CancellationToken()
token.cancel_at("parse")

try:
    with rsp.run(recipe, files, cancel=token) as result:
        print(result.status)
except rsp.RunCancelled as err:
    with err.report as report:
        print(err.code, report.status, report.run_id)
```

---

## Edge Cases & Gotchas

- **Always close `err.report`**: `err.report` is an open Rust [`RunResult`](../classes/run-result.md); wrap it in `with err.report:` or call `err.report.close()`.
- **Bundle staging cleanup**: When a bundle run (`destination=...`) is cancelled before commit, Iresiphi cleans up its staging directory and publishes nothing at `destination`.
- **Committed runs are never revoked**: If cancellation is requested after a bundle has already committed, the run succeeds and returns its `RunResult` rather than raising `RunCancelled`.
- **Catching `RunCancelled` also catches `RunInterrupted`**: Because [`RunInterrupted`](run-interrupted.md) inherits from `RunCancelled`, check `except rsp.RunInterrupted:` before `except rsp.RunCancelled:` if you want to distinguish Ctrl-C from programmatic cancellation.

---

## See Also

- [`CancellationToken`](../classes/cancellation-token.md). Requesting or arming cooperative cancellation.
- [`RunInterrupted`](run-interrupted.md). `KeyboardInterrupt` subclass of `RunCancelled`.
- [`IresiphiError`](iresiphi-error.md). Base exception class.
