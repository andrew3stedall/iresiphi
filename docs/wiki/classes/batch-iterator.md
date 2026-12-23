# `BatchIterator`

[Home](../README.md) · [Classes](README.md) · **`BatchIterator`**

A Rust-backed lazy iterator that copies exactly one bounded batch per step from an open [`RunResult`](run-result.md).

You do not construct `BatchIterator` directly; obtain one from [`RunResult.batches`](run-result.md#batches) or [`RunResult.evidence_batches`](run-result.md#evidence_batches).

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`__iter__`](#__iter__) | `iter(iterator)` | Returns `self` (standard Python iterator protocol). |
| [`__next__`](#__next__) | `next(iterator)` | Copies and returns the next `list[dict]` batch, or raises `StopIteration`. |

---

### `__iter__`

#### Syntax

```python
iter(batch_iterator) -> BatchIterator
```

Returns `batch_iterator` itself, allowing direct use in `for` loops and comprehensions.

---

### `__next__`

#### Syntax

```python
next(batch_iterator) -> list[dict]
```

#### Returns

A non-empty `list[dict]` containing the next batch of table rows (from [`RunResult.batches`](run-result.md#batches)) or evidence records (from [`RunResult.evidence_batches`](run-result.md#evidence_batches)). Raises `StopIteration` once all records have been yielded.

#### Usage Notes

- **Bounded memory**: Each call to `next()` copies at most `rows` (or `result.batch_row_limit`, capped at [`MAX_BATCH_ROWS`](../functions/README.md#constants) = `8192`) records and stops before exceeding `policy.limits.batch_bytes`.
- **Single-record overflow**: If a single record's decoded size exceeds `policy.limits.batch_bytes`, `next()` raises [`IresiphiError`](../exceptions/README.md#iresiphierror) (`RESOURCE_LIMIT`) without truncating the record.
- **Owning handle lifetime**: `BatchIterator` borrows from its parent [`RunResult`](run-result.md). Calling `next()` after `result.close()` raises [`HandleClosedError`](../exceptions/README.md#handleclosederror). Any batches already yielded before `close()` remain valid Python lists.

#### Example

```python
with iresiphi.run(recipe, bindings, policy) as result:
    it = result.batches("totals", rows=100)
    first_batch = next(it)
    print("first batch size:", len(first_batch))

    remaining = 0
    for batch in it:
        remaining += len(batch)
    print("remaining rows:", remaining)
```

---

## Edge Cases & Gotchas

- **Bounded memory**: Each call to `next()` copies at most `rows` (or `result.batch_row_limit`, capped at [`MAX_BATCH_ROWS`](../functions/README.md#constants) = `8192`) records and stops before exceeding `policy.limits.batch_bytes` (so a batch may contain fewer than `rows` items).
- **Single-record overflow**: If a single record's decoded size exceeds `policy.limits.batch_bytes`, `next()` raises [`IresiphiError`](../exceptions/iresiphi-error.md) (`RESOURCE_LIMIT`) without truncating the record. The iterator does not move: every later call, from any thread, raises the same error.
- **Sharing between threads**: Each batch goes to exactly one caller, and all callers together receive every record once. Each thread sees its own records in increasing order. How batches are split between threads is not specified.
- **Owning handle lifetime**: `BatchIterator` borrows from its parent [`RunResult`](run-result.md). A call that has already claimed its batch when `result` is closed still returns it. Every later call raises [`HandleClosedError`](../exceptions/handle-closed-error.md), also on an exhausted iterator. Any batches already yielded before `close()` remain valid Python lists.
- **Single-pass**: Once exhausted, every `next()` call raises `StopIteration`. Create a new iterator with `result.batches(...)` to iterate again.

---

## See Also

- [`RowIterator`](row-iterator.md). Iterate over individual rows instead of batches.
- [`RunResult.batches`](run-result.md#batches). Create a `BatchIterator` for output table rows.
- [`RunResult.evidence_batches`](run-result.md#evidence_batches). Create a `BatchIterator` for evidence records.
- [`MAX_BATCH_ROWS`](../functions/README.md#constants). Hard batch row ceiling (`8192`).
- [`HandleClosedError`](../exceptions/handle-closed-error.md). Raised if parent `RunResult` is closed mid-iteration.
