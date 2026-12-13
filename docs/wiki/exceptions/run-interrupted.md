# `RunInterrupted`

[Home](../README.md) · [Exceptions](README.md) · **`RunInterrupted`**

Raised when a `KeyboardInterrupt` (Ctrl-C) arrives while [`iresiphi.run()`](../functions/README.md#run), [`ExecutionContext.run()`](../classes/execution-context.md#run), [`Pipeline.collect()`](../classes/pipeline.md#collect), [`Pipeline.run()`](../classes/pipeline.md#run), or [`Recipe.validate(..., data_checks="full")`](../classes/recipe.md#validate) is running.

- **Base classes**: [`RunCancelled`](run-cancelled.md) and Python's built-in `KeyboardInterrupt`
- **Stable codes**: `"CANCELLED"` (interrupted in flight) or `"INTERRUPTED"` (Ctrl-C arrived after the run had already finished)
- **`report`**: An open [`RunResult`](../classes/run-result.md) for `run()` calls (`None` for `validate(..., data_checks="full")`)

---

## Dual Inheritance

```text
BaseException
├── KeyboardInterrupt
│   └── RunInterrupted
└── Exception
    └── IresiphiError
        └── RunCancelled
            └── RunInterrupted
```

Because `RunInterrupted` inherits from **both** `KeyboardInterrupt` and `RunCancelled`:

- Standard `except KeyboardInterrupt:` blocks catch it without any Iresiphi-specific code.
- `except rsp.RunInterrupted as err:` (or `except rsp.RunCancelled as err:`) catches it and gives access to `err.code`, `err.record`, and `err.report`.
- `err.__cause__` holds the original `KeyboardInterrupt`.

---

## Example

```python
import iresiphi as rsp

try:
    with rsp.run(recipe, files, destination=bundle_dir) as result:
        print("Finished:", result.status)
except rsp.RunInterrupted as err:
    if err.report is not None:
        with err.report as report:
            if report.status in ("succeeded", "succeeded_with_unresolved"):
                print("Committed before Ctrl-C:", report.status)
            else:
                print("Stopped on Ctrl-C:", err.code, report.status)
```

---

## Edge Cases & Gotchas

- **Committed results are never revoked**: If Ctrl-C arrives after the Rust worker has already finished and committed its bundle, `err.code` is `"INTERRUPTED"` and `err.report.status` is the run's real terminal status (`"succeeded"` or `"succeeded_with_unresolved"`).
- **Signal polling latency**: The Rust worker runs detached from the GIL and checks Python signals at least every 50 ms (`_native.SIGNAL_CHECK_MS`), then waits for the worker to shut down cleanly before raising `RunInterrupted`.
- **`validate(..., data_checks="full")`**: When interrupted during full data checks, `RunInterrupted` is raised with `err.report is None`.
- **Non-`KeyboardInterrupt` signal handlers**: If a custom Python `signal.signal(...)` handler raises a different exception type (e.g., `TimeoutError`), Iresiphi cancels the worker, re-raises that original exception (not `RunInterrupted`), and attaches the run report as `exc.iresiphi_report`.
- **Always close `err.report`**: When `err.report is not None`, close it (e.g., `with err.report:`) to release Rust memory.

---

## See Also

- [`RunCancelled`](run-cancelled.md) — parent exception for programmatic cancellation
- [`IresiphiError`](iresiphi-error.md) — base structured error class
- [`ExecutionContext.run`](../classes/execution-context.md#run) — GIL release and signal handling details
