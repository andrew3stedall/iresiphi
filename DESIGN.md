# Design notes

What Iresiphi is for, what was decided, and what is still open. The [code map](docs/code-map.md) describes the code as it is, and the [preview guide](docs/preview.md) lists what works today.

## Problem

Engineers often receive datasets with unique schemas and different levels of detail. Repeatedly standardising those datasets for recurring work takes time, obscures how sources connect, and makes data issues harder to trace.

Iresiphi aims to let engineers preserve source structures and define reusable instructions for relationships, feature transformations, granularity changes, and requested outputs.

## Current intent

The decisions below were settled on 1 December 2026, after a review of the preview against these notes. They take precedence over the broader requirements later in this file. Those requirements remain the long-term direction.

**Core promise.** Iresiphi is a reconciliation tool before it is an integration engine. An engineer must be able to trace every output line to the source records and relationships behind it, and every exception must name its cause. Cross-source composition and execution placement are later expansions, and they must keep that guarantee.

**Anchor workflow.** Freight invoice reconciliation drives what is built next. Supplier invoices stay in their native schema, bridge keys map products to rate classes, and charges are checked against dated rate sheets. Features that do not serve this workflow wait.

**Recipes are data.** A recipe is a saved `.iresiphi` document that can be reviewed, compared, and reused from any binding. In Python and TypeScript a recipe is written as records, lookups and expressions, and both compile to this document. They do not replace it.

**Evidence.** The default records full evidence for unresolved and ambiguous lines and counts matched lines. Full per-line evidence is opt-in. New evidence work starts only when a reviewer cannot trace a wrong value with the evidence available.

**Performance.** Generated workloads of 100,000 lines and more are measured, and the results are in `docs/measurements`. Bridge lookup memory at real freight delivery volume has not been measured. Other optimisation waits for a measured problem or for the baseline comparison below.

### Alignment gate

The original problem counts as solved only after a supervised pilot:

- **Scope.** One supplier, preferably the one with the most ambiguous product mappings, multi-hop bridges, and manual correction today. One operator runs the pilot from a locally built wheel. Nothing is published to PyPI or npm before the gate passes.
- **Baseline.** The operator's current freight process, whether a script, a spreadsheet, or a manual check. The comparison uses the same three deliveries for both. No script is written only for the comparison.
- **Pass.** Both conditions must hold:
  - Accuracy: across all three deliveries, every output line matches an independent ledger and every exception is named.
  - Effort: by the third delivery, hands-on time is lower than the baseline, and changes are limited to bindings and rate sheets. Recipe logic is not edited.
- **Failure.** If accuracy fails, fix correctness before anything else. If accuracy holds and effort does not fall, investigate how recipes are authored before adding features.

The evaluation method is described in [Evaluating Iresiphi against its original intent](docs/research/library-evaluation.md).

### Deferred

The source families, hybrid execution, and planning requirements under [Source and execution requirements](#source-and-execution-requirements) are deferred goals, not current requirements. JSON, NDJSON, CSV, XLSX and SQLite sources exist. The pilot's data chooses the next adapter.

## Vocabulary

The shared terminology lives in [CONTEXT.md](CONTEXT.md).

## Rust and performance

Recipe validation, planning and local execution are in Rust. Python (through PyO3) and TypeScript (through napi-rs) are thin interfaces to the same core, so a calculation means the same in each. Host-language adapters may be added where they are needed to work with existing dataframe objects, connections, and execution environments.

Lines, matching and totals are calculated by Iresiphi's own code, which keeps the source record behind every value. DataFusion does some of the joins. [Engine and bindings evidence](docs/research/preview-engine-bindings.md) records why it and the binding tools were chosen. Remote operations should execute in Snowflake, SQL databases, or Spark when the chosen plan calls for them; a Rust core does not require local execution of all work.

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

These are product requirements for the long term. Today a run reads local JSON, NDJSON, CSV, XLSX and SQLite files and executes locally, except that a SQLite database can apply filters and receive lookup keys. Proposed module responsibilities, constraints, and examples are recorded in [Sources and execution](docs/design/sources-and-execution.md).

## Granularity operations

These operations should be explicit because they have different meanings and risks:

- **Aggregate / roll up:** combine finer-grained rows using a named aggregation rule.
- **Broadcast:** repeat a coarser-grained value across finer-grained rows where the relationship permits it.
- **Allocate:** distribute a coarser-grained value across finer-grained rows using an explicit weight or rule.

## Naming

- Project and package name: `iresiphi`.
- Import alias in Python and TypeScript: `rsp`.
- Core object: `Recipe`.
- Recipe file extension: `.iresiphi`.

The Python distribution, Python import package, npm package, Rust crate, repository, and extension may have different technical constraints; keep their names aligned where practical. Recheck registry availability before publishing.

## Initial questions and their answers

These questions started the [developer-preview decision map](https://github.com/andrew3stedall/iresiphi/issues/2), whose linked resolutions give the reasons.

1. **Which recurring workflow comes first?** Invoice review against contracted rates, and from it the freight reconciliation described above.
2. **Which sources come first?** JSON, NDJSON, CSV and XLSX files, then SQLite, which can also filter at the source. Other databases, dataframes and Spark are open.
3. **Are recipes written in Python and TypeScript, or as data?** Both. The code compiles to the document.
4. **Which format and versioning?** JSON with a `format_version`, currently `0.1`, and a hash of its canonical form.
5. **How are unmatched keys, duplicates and changed row counts reported?** Every line keeps a status and a reason, relationships declare how many matches they expect, and each run writes the checks it made to its manifest.
6. **Which bindings?** PyO3 for Python and napi-rs for Node.js, over the same Rust core.
