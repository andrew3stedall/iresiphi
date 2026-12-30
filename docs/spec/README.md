# Preview specifications and contracts

Specification: https://github.com/andrew3stedall/iresiphi/issues/16

Current implementation, verification gates, and remaining scope live in
[preview status](../status.md), the [preview guide](../preview.md), and the
[support matrix](../support.md).

## Active contracts

These contract documents govern core rules (each carries amendments where later
features extended the original text):

- [preview.md](preview.md): Consolidated developer-preview specification (Decisions #3 through #14).
- [decision-06.md](decision-06.md): Scalar language and division amendment.
- [decision-08.md](decision-08.md): Portable recipe format and canonical hashes.
- [decision-09.md](decision-09.md): Validation coverage, diagnostics, and run evidence.
- [decision-13.md](decision-13.md): Admission limits, cancellation, and atomic bundle delivery.
- [decision-14.md](decision-14.md): Distribution scope and 0.1.0 superseding resolution.
- [slice-2.md](slice-2.md): Explicit populations, allocation, and Node bindings.
- [slice-3.md](slice-3.md) and [slice-4.md](slice-4.md): SQLite sources (SQLite filter pushdown and co-located lookup reduction were later removed; see amendments).
- [slice-5.md](slice-5.md): Lookup key transfer to remote database targets (PostgreSQL; SQLite key transfers were later removed).
- [slice-6.md](slice-6.md): Default evidence level (`problems`), `full`, and `full_compact`.
- [slice-7.md](slice-7.md): Deferred pipelines, streamed bundle delivery, derived population members, and columnar in-memory source storage (replacing earlier source streaming and spilling).

## Proposed specifications

- [pdf-sources.md](pdf-sources.md): Pure-Rust PDF and local OCR source adapter with bounding-box provenance ([issue #444](https://github.com/andrew3stedall/iresiphi/issues/444)).

## Historical planning artifacts

The original implementation order for issues #17 through #24:

- [Portable recipe validation, exact scalar execution and explain](https://github.com/andrew3stedall/iresiphi/issues/17) ([ticket-01.md](ticket-01.md)), blocked by none.
- [Read and reconcile local JSON/CSV invoice and lookup projections](https://github.com/andrew3stedall/iresiphi/issues/18) ([ticket-02.md](ticket-02.md)), blocked by #17.
- [Read XLSX enrichment with explicit numeric/date/cache policies](https://github.com/andrew3stedall/iresiphi/issues/19) ([ticket-03.md](ticket-03.md)), blocked by #17.
- [Review supplier/date-qualified invoice comparisons with evidence](https://github.com/andrew3stedall/iresiphi/issues/20) ([ticket-04.md](ticket-04.md)), blocked by #18, #19.
- [Aggregate and broadcast measures without changing their ownership](https://github.com/andrew3stedall/iresiphi/issues/21) ([ticket-05.md](ticket-05.md)), blocked by #20.
- [Bound runs, cancellation and atomic local bundle delivery](https://github.com/andrew3stedall/iresiphi/issues/22) ([ticket-06.md](ticket-06.md)), blocked by #20.
- [Expose owned Rust recipes and results through exact Python bindings](https://github.com/andrew3stedall/iresiphi/issues/23) ([ticket-07.md](ticket-07.md)), blocked by #17, #22.
- [Demonstrate complete preview, workload and audited packaging](https://github.com/andrew3stedall/iresiphi/issues/24) ([ticket-08.md](ticket-08.md)), blocked by #21, #22, #23.

The remaining decision-history files (`decision-03.md` through `decision-05.md`, `decision-07.md`, `decision-10.md` through `decision-12.md`, `decision-15.md`) preserve the original wayfinder issue bodies and comments. Ticket files (`ticket-01.md` through `ticket-08.md`) preserve the published acceptance contracts. No completion or test result is asserted by these planning artifacts.
