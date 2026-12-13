# `CancellationToken`

[Home](../README.md) · [Classes](README.md) · **`CancellationToken`**

A thread-safe, cooperative cancellation handle passed to [`ExecutionContext.run`](execution-context.md#run), [`iresiphi.run`](../functions/README.md#run), [`Pipeline.collect`](pipeline.md#collect), or [`Pipeline.run`](pipeline.md#run).

---

## Constructor

### `CancellationToken()`

```python
iresiphi.CancellationToken() -> CancellationToken
```

#### Arguments

None.

#### Returns

A new, uncancelled [`CancellationToken`](cancellation-token.md).

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| [`cancelled`](#cancelled) | `bool` | `True` once cancellation has been requested; `False` otherwise. |

### `cancelled`

```python
token.cancelled -> bool
```

Returns `True` if [`cancel()`](#cancel) has been called (or if a phase trigger armed via [`cancel_at()`](#cancel_at) has fired), otherwise `False`.

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`cancel`](#cancel) | `token.cancel()` | Request immediate cooperative cancellation (thread-safe, idempotent). |
| [`cancel_at`](#cancel_at) | `token.cancel_at(phase)` | Arm deterministic cancellation when a run enters `phase`. |

---

### `cancel`

Request cooperative cancellation for any run observing this token.

#### Syntax

```python
token.cancel() -> None
```

#### Usage Notes

- Safe to call from any thread (for example, a timeout timer thread or UI cancel button) and any number of times.
- Cancellation is cooperative: the Rust worker checks the token across execution stages, tears down cleanly, removes unfinished staging directories, and raises [`RunCancelled`](../exceptions/README.md#runcancelled) carrying `error.report`.
- Once a bundle is already committed, cancellation does not revoke committed output.

#### Example

```python
import threading
import iresiphi

token = iresiphi.CancellationToken()
timer = threading.Timer(5.0, token.cancel)
timer.start()
try:
    with iresiphi.run(recipe, bindings, policy, cancel=token) as result:
        print(result.status)
except iresiphi.RunCancelled as err:
    print("Cancelled:", err.code, "status:", err.report.status)
    err.report.close()
finally:
    timer.cancel()
```

---

### `cancel_at`

Arm the token to cancel deterministically as soon as a run enters a named execution phase. Primarily useful for testing cancellation handling and staging cleanup.

#### Syntax

```python
token.cancel_at(phase: str) -> None
```

#### Arguments

- **`phase`** *(required)*: One of the four valid run phases:
  - `"parse"` — when source parsing begins.
  - `"join"` — when relationship lookup/join resolution begins.
  - `"write"` — when output bundle writing begins.
  - `"committed"` — after bundle commit (useful for verifying committed bundles are never revoked).

#### Returns

`None`.

#### Usage Notes

- Passing any other phase string raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`INVALID_ARGUMENT`, phase `"cancellation"`).

#### Example

```python
import iresiphi

token = iresiphi.CancellationToken()
token.cancel_at("parse")

try:
    iresiphi.run(recipe, bindings, policy, cancel=token)
except iresiphi.RunCancelled as err:
    print(err.code, err.report.status)
    err.report.close()
# CANCELLED cancelled
```

---

## Edge Cases & Gotchas

- **Pre-cancelled token**: Passing a token whose `token.cancelled` is already `True` cancels the run immediately at the earliest checkpoint and raises [`RunCancelled`](../exceptions/run-cancelled.md).
- **One token per run**: A token cannot be reset once cancelled. Create a new `CancellationToken()` for subsequent runs.
- **Committed bundles are never revoked**: If `cancel()` or `cancel_at("committed")` fires after the bundle directory has already been atomically committed, the committed output remains intact.
- **Unknown phase in `cancel_at()`**: Only `"parse"`, `"join"`, `"write"`, and `"committed"` are valid; any other string raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`INVALID_ARGUMENT`, phase `"cancellation"`).

---

## See Also

- [`RunCancelled`](../exceptions/run-cancelled.md) — exception raised when cancellation stops a run
- [`RunInterrupted`](../exceptions/run-interrupted.md) — exception raised on `KeyboardInterrupt`
- [`ExecutionContext.run`](execution-context.md#run) — passing a token to a run
