# Design notes

This page records what Iresiphi is for, what was decided, and what remains open. The [code map](docs/code-map.md) describes the code as it is, and the [preview guide](docs/preview.md) lists what works today.

## Problem

Engineers often receive datasets with unique schemas and different levels of detail. Repeatedly standardising those datasets for recurring work takes time, obscures how sources connect, and makes data issues harder to trace.

Iresiphi aims to let engineers preserve source structures and define reusable instructions for relationships, feature transformations, granularity changes, and requested outputs.

## Current intent

**Core promise.** Iresiphi lets engineers define a reusable view across datasets. A recipe describes how each dataset contributes to that view through relationships, transformations and grain, and declares the outputs to produce. Engineers can run an output directly from its bound sources without manually running or materialising a chain of intermediate stages.

**Recipes are data.** A recipe is a saved `.iresiphi` document that can be reviewed, compared and reused with new bindings. Python and TypeScript authoring compile to this document. Source locations and file-format details belong in bindings so the recipe can be reused across deliveries.

**Traceability.** Output lines trace back to the source records and relationships behind them. The default (`problems`) records full evidence for unresolved lines, ambiguous lines, and resolved lines matched through agreeing duplicate candidates, while counting ordinary matched lines. Full per-line evidence (`full` and `full_compact`) is opt-in.

**Reference use case.** Freight invoice reconciliation exercises native source layouts, product-to-rate mappings, date-qualified relationships and line-level evidence. It is one way to validate the recipe model.

### MVP validation

Use a clean install to author, save, review and run a recipe that brings together datasets at different grains. Verify the requested outputs against expected results, trace an incorrect or unresolved line, then rebind fresh inputs and rerun the saved recipe. The workflow should require no user-managed intermediate datasets. Record authoring effort, preparation steps and where the recipe was hard to change or reuse.

Exercise the same model on a second workflow outside freight to expose assumptions that the reference case cannot test. A supervised freight pilot can provide additional evidence on correctness and operator effort. The [freight evaluation method](docs/research/library-evaluation.md) describes that study.

## Vocabulary

The shared terminology lives in [CONTEXT.md](CONTEXT.md).

## Rust and performance

Recipe validation, planning and local execution are in Rust. Python (through PyO3) and TypeScript (through napi-rs) are thin interfaces to the same core, so a calculation means the same in each. Host-language adapters can wrap existing dataframe objects, connections, and execution environments where needed.

Iresiphi's own Rust code reads sources into columns and calculates lines, matching, joins, and totals on those columns within `limits.retained_bytes` and `limits.engine_bytes`, keeping the source record behind every value (DataFusion was evaluated in [Engine and bindings evidence](docs/research/preview-engine-bindings.md) and later replaced by a native disk join recorded in [disk-join measurements](docs/measurements/disk-join.md), which was in turn replaced by columnar in-memory storage and columnar lookup search). Remote operations should execute in Snowflake, SQL databases, or Spark when the chosen plan calls for them; a Rust core does not require local execution of all work.

Performance requirements should shape the design from the beginning:

- Keep per-record calculation loops out of the Python and JavaScript interfaces. Prefer typed batch operations and explicit batch extension points.
- Minimize unnecessary copies, serialization, and transfers. Verify specific interchange paths before promising zero-copy behavior.
- Push filters, projections, and aggregation to an appropriate executor when this preserves meaning and reduces total work or transfer.
- Reuse shared calculations across requested fields and avoid join expansion when a semantically equivalent plan avoids it.
- Bound concurrency, buffering, and memory use. Evaluate partitioning and disk spill for work that exceeds available memory.
- Include required source validation and diagnostics in performance measurements. Make expensive contribution tracing explicit without silently weakening correctness checks.
- Measure complete recipes, including source access, staging, conversion, planning, execution, and output delivery. Record latency, throughput, transferred bytes, and peak memory against representative baselines.

Rust is an implementation direction, not evidence of a speed advantage. Optimization priorities should follow correctness checks and measurements on the user's actual workflow. The [workload measurements](docs/measurements/workload-100k.md) and the [pipeline profile](docs/measurements/pipeline-profile.md) cover generated data, not that workflow.

## Source and execution requirements

Users should be able to relate inputs across formats, locations, and runtimes without first moving everything into a prescribed store or converting everything to one user-facing dataframe format. Required source families include SQL databases, Snowflake, in-memory dataframes, Spark dataframes, NDJSON, XML, Excel, CSV, text, and Parquet.

Any pair of supported sources should be eligible to participate in the same recipe. Source support should be extensible through adapters. Record extraction, relationship meaning, and execution feasibility still need explicit definitions.

Execution should support operations pushed to a source's execution environment, ingestion into an executor, and hybrid plans. Independent reads and transformations should run in parallel where dependencies and resource limits permit. Output destinations should be independent of input locations and execution placement.

Plan from the requested fields and their relationship and transformation dependencies. Depending on that route, execution may load external data into Snowflake, process Snowflake results elsewhere, or combine both. Preserve semantic path choices and consider shared dependencies across the complete output when choosing placement.

These are product requirements for the long term. Today, the supported preview reads local JSON (and in-memory JSON), NDJSON, CSV, XLSX, and SQLite files and executes locally in columns. Experimental adapters also read Parquet, Arrow IPC, Python dataframes (`arrow_table`), cloud object storage (`s3://`, `gs://`, `az://`, `abfss://`), PostgreSQL (with anchor eligibility pushdown and key transfers), and Snowflake tables. The historical source-and-execution proposal is recorded in [Sources and execution](docs/design/sources-and-execution.md).

## Granularity operations

These operations are explicit because they have different meanings and risks:

- **Aggregate or roll up.** Combine finer-grained rows using a named aggregation rule.
- **Broadcast.** Repeat a coarser-grained value across finer-grained rows where the relationship permits it.
- **Allocate.** Distribute a coarser-grained value across finer-grained rows using an explicit weight or rule.

## Naming

- Project and package name: `iresiphi`.
- Import alias in Python and TypeScript: `rsp`.
- Core object: `Recipe`.
- Recipe file extension: `.iresiphi`.

The Python distribution, Python import package, npm package, Rust crate, repository, and extension may have different technical constraints; keep their names aligned where practical. Python (`iresiphi`) is published on PyPI; recheck npm and crates.io availability before publishing there.

## Initial questions and their answers

These questions started the [developer-preview decision map](https://github.com/andrew3stedall/iresiphi/issues/2), whose linked resolutions give the reasons.

1. **Which recurring workflow comes first?** Invoice review against contracted rates, and from it the freight reconciliation described above.
2. **Which sources come first?** JSON (files and in-memory), NDJSON, CSV, XLSX (by sheet name, position, named range, or table), and SQLite files. Experimental adapters now cover Parquet, Arrow IPC, Python dataframes, cloud object storage, PostgreSQL (with anchor eligibility pushdown and key transfers), and Snowflake; Spark and other database servers remain open.
3. **Are recipes written in Python and TypeScript, or as data?** Both. The code compiles to the document.
4. **Which format and versioning?** JSON with a `format_version`, currently `0.1`, and a hash of its canonical form.
5. **How are unmatched keys, duplicates and changed row counts reported?** Every line keeps a status and a reason, relationships declare how many matches they expect, and each run writes the checks it made to its manifest.
6. **Which bindings?** PyO3 for Python and napi-rs for Node.js, over the same Rust core.
