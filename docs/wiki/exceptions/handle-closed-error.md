# `HandleClosedError`

[Home](../README.md) · [Exceptions](README.md) · **`HandleClosedError`**

Raised with `code == "HANDLE_CLOSED"` when any operation is attempted on a closed [`Recipe`](../classes/recipe.md), [`Catalog`](../classes/catalog.md), or [`RunResult`](../classes/run-result.md) handle, or when advancing a [`BatchIterator`](../classes/batch-iterator.md) or [`RowIterator`](../classes/row-iterator.md) whose owning `RunResult` has been closed.

- **Base class**: [`IresiphiError`](iresiphi-error.md)
- **Stable code**: `"HANDLE_CLOSED"`
- **Phase**: `"python"`
- **`report`**: Always `None`

---

## Inherited Attributes

Inherits all attributes from [`IresiphiError`](iresiphi-error.md). For `HandleClosedError`:

| Attribute | Value |
| --- | --- |
| `code` | `"HANDLE_CLOSED"` |
| `phase` | `"python"` |
| `subject` | Handle type name (`"Recipe"`, `"Catalog"`, or `"RunResult"`). |
| `report` | `None` |

---

## Example

```python
import iresiphi as rsp


class Item(rsp.Record, identity="id"):
    id = rsp.text()


items = rsp.source("items", Item)
recipe = rsp.recipe("Demo", rsp.output("out", one_row_per=items, columns={"id": items.id}))
recipe.close()

try:
    _ = recipe.hash
except rsp.HandleClosedError as err:
    print(err.code, err.subject)  # HANDLE_CLOSED Recipe
```

---

## Edge Cases & Gotchas

- **What remains safe after `close()`**:
  - `handle.closed` (returns `True`) on `Recipe`, `Catalog`, and `RunResult`
  - `handle.close()` (idempotent no-op)
  - `result.batch_row_limit` and `repr(result)` on `RunResult`
  - Any Python values already copied out (`rows`, `manifest`, `diagnostics`, `to_dict()`, `to_json()`)
- **Iterators after close**: A [`RowIterator`](../classes/row-iterator.md) buffers one batch at a time, so closing `RunResult` inside a `for row in result.rows(...)` loop may still yield the remaining rows of the current buffered batch before raising `HandleClosedError` on the next refill. Always finish iterating inside the `with` block.
- **Snapshots survive close**: A [`Pipeline`](../classes/pipeline.md) or an in-flight `run()` snapshots its `Recipe` up front, so closing the original `Recipe` afterward never triggers `HandleClosedError` in that pipeline or run.

---

## See Also

- [`IresiphiError`](iresiphi-error.md) — base class and diagnostic record schema
- [`Recipe`](../classes/recipe.md) · [`Catalog`](../classes/catalog.md) · [`RunResult`](../classes/run-result.md)
- [`BatchIterator`](../classes/batch-iterator.md) · [`RowIterator`](../classes/row-iterator.md)
