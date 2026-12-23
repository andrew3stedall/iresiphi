# `RowIterator`

[Home](../README.md) · [Classes](README.md) · **`RowIterator`**

A Rust-backed lazy iterator that yields one exact Python row `dict` at a time from an open [`RunResult`](run-result.md).

You do not construct `RowIterator` directly; obtain one from [`RunResult.rows(table)`](run-result.md#rows).

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`__iter__`](#__iter__) | `iter(row_iterator)` | Returns `self` (standard Python iterator protocol). |
| [`__next__`](#__next__) | `next(row_iterator)` | Returns the next row `dict` with exact Python values, or raises `StopIteration`. |

---

### `__iter__`

#### Syntax

```python
iter(row_iterator) -> RowIterator
```

Returns `row_iterator` itself, allowing direct use in `for` loops, comprehensions, and `list(result.rows("totals"))`.

---

### `__next__`

#### Syntax

```python
next(row_iterator) -> dict[str, Any]
```

#### Returns

One row `dict` mapping column names (in declared schema order, followed by system columns such as `_status` and `_reason`) to exact Python values (`str` for text and canonical UTC RFC 3339 timestamps, `int`, `decimal.Decimal`, `datetime.date`, `bool`, or `None`). Raises `StopIteration` once all rows have been yielded.

#### Example

```python
import iresiphi as rsp

with rsp.run(recipe, files) as result:
    for row in result.rows("totals"):
        print(row["order_id"], row["total"], row["_status"])
```

---

## Edge Cases & Gotchas

- **One row per step**: Each `next()` copies one row from Rust into Python. The iterator holds no other copied rows.
- **Sharing between threads**: Each row goes to exactly one caller, and all callers together receive every row once. Each thread sees its own rows in increasing order. How rows are split between threads is not specified. After the last row, every call raises `StopIteration`.
- **Owning handle lifetime**: `RowIterator` borrows from its parent [`RunResult`](run-result.md). A call that has already claimed its row when `result` is closed still returns it. Every later call raises [`HandleClosedError`](../exceptions/handle-closed-error.md) (`HANDLE_CLOSED`), also on an exhausted iterator, so finish iterating inside the `with` block.
- **Single-row byte overflow**: If a single row's decoded size exceeds `policy.limits.batch_bytes`, advancing the iterator raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`RESOURCE_LIMIT`) rather than truncating the row. The iterator does not move past that row: every later call, from any thread, raises the same error.
- **Bundle runs (`destination=...`)**: Calling `result.rows(table)` on a bundle run fails eagerly with [`IresiphiError`](../exceptions/iresiphi-error.md) (`OUTPUT_WRITTEN`); read bundle rows with [`iresiphi.read_bundle()`](../functions/README.md#read_bundle).
- **Single-pass**: Like any Python iterator, a `RowIterator` cannot be rewound; call `result.rows(table)` again to start from row 0.

---

## See Also

- [`RunResult.rows`](run-result.md#rows). Create a `RowIterator` for an output table.
- [`BatchIterator`](batch-iterator.md). Iterate over batches (`list[dict]`) instead of individual rows.
- [`HandleClosedError`](../exceptions/handle-closed-error.md). Raised if the owning `RunResult` is closed mid-iteration.
