# Classes Reference

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · **Classes** · [Functions](../functions/README.md) · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

Iresiphi exposes seven classes in Python. Six are Rust-owned native classes from `iresiphi._native`; [`Pipeline`](pipeline.md) is a pure-Python wrapper over [`Recipe`](recipe.md), runtime bindings, and policy.

---

## Class Summary

| Class | Context Manager | Purpose |
| --- | --- | --- |
| [`Recipe`](recipe.md) | Yes (`with`) | Validated, Rust-owned `.iresiphi` recipe with canonical serialization, hashing, validation, explain, and catalog bundling. |
| [`Catalog`](catalog.md) | Yes (`with`) | In-memory library of reusable source, relationship, and feature declarations for bundling into recipes. |
| [`Pipeline`](pipeline.md) | No | Deferred recipe + bindings + policy handle created directly or via [`plan`](../functions/README.md#plan). |
| [`ExecutionContext`](execution-context.md) | No | Serialized execution runtime enforcing one active run per context (`RUN_BUSY` on overlap). |
| [`CancellationToken`](cancellation-token.md) | No | Thread-safe cooperative cancellation handle shared across threads or armed to fire at a specific run phase. |
| [`RunResult`](run-result.md) | Yes (`with`) | Rust-owned finished run report holding status, manifest, diagnostics, bounded table batches, and evidence records. |
| [`BatchIterator`](batch-iterator.md) | No | Lazy iterator returned by [`RunResult.batches`](run-result.md#batches) and [`RunResult.evidence_batches`](run-result.md#evidence_batches). |

---

## Handle Ownership and Lifecycle

[`Recipe`](recipe.md), [`Catalog`](catalog.md), and [`RunResult`](run-result.md) wrap Rust-owned memory behind opaque handles:

- **Explicit release**: Call `.close()` or use a `with` statement to release Rust memory deterministically.
- **Idempotent close**: Calling `.close()` multiple times is harmless.
- **Use-after-close protection**: Calling any method or reading any property (except `.closed`) on a closed handle raises [`HandleClosedError`](../exceptions/README.md#handleclosederror) (`code == "HANDLE_CLOSED"`).
- **Independent Python copies**: Any Python dicts, lists, scalars, manifests, or diagnostics already returned before `.close()` remain valid and independent.
- **Snapshot isolation**: Executing a [`Recipe`](recipe.md) snapshots its Rust value at start, so closing a handle while another thread is running does not corrupt the in-flight run.

---

## See Also

- [Top-Level Functions & Constants](../functions/README.md)
- [Exceptions & Diagnostic Records](../exceptions/README.md)
- [Writing a Recipe](../writing/README.md)
- [Document Builders (`iresiphi.build`)](../builders/README.md)
