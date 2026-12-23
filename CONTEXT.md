# Iresiphi

Iresiphi describes how datasets with different structures and levels of detail relate and become specified outputs. The source format, source location, and place of execution are separate concerns.

## Language

**Dataset**:
A collection of data with its own structure and meaning, whether represented as records, nested documents, a table, or extracted text.

**Source**:
A named input to a recipe that describes a dataset and the fields or paths the recipe uses. A source does not prescribe a file format or storage location.

**Source binding**:
The association between a named source and the concrete data used for a run, such as a database query, file, or dataframe.

**Record projection**:
The declared interpretation of a source as records and fields used in calculations, including extraction, nesting, and row identity. It need not change the stored source.

**Relationship**:
A declared connection between records from different sources, with a matching rule and expected cardinality.

**Cardinality**:
The expected multiplicity of matches between the two sides of a relationship, measured from its starting source.

**Relationship path**:
The sequence of declared relationships used to interpret a field relative to an output's records. Different paths may give the field different meanings, such as a purchase region versus a customer's current region.

**Feature**:
A selected raw field or a named transformation of fields.

**Grain**:
What one record represents, expressed by its business entities and dimensions, such as customer by month.

**Record identity**:
The field values that uniquely identify one record within a source. A rate row can have a rate ID as its identity and carrier, service, zone, weight band, and effective date as its grain.

**Recipe**:
A reusable specification of source dependencies, relationships, calculations, granularity changes, and a requested output.

**Output**:
The requested fields, structure, population, and grain produced by applying a recipe. Its destination is distinct from where calculations run.

**Execution plan**:
The arrangement of a recipe's operations across execution locations, including any required data transfers.

**Execution policy**:
The constraints on a run's execution locations, data movement, and resource use.

**Lineage**:
The record of source fields, relationships, and operations that produced an output, extended with execution evidence when available.

**Output population**:
The records eligible to appear in an output before final selection, determined by its declared anchor and eligibility rules.

**Output anchor**:
The source records that establish an output's population and identity, independently of whether related records match.

**Explicit population**:
Declared recipients crossed with a declared, finite set of periods, used as an output's anchor. It is never inferred from activity or from the requested grain.
_Avoid_: population (alone, where it could mean an output population)

**Population member**:
One recipient in one period of an explicit population.
_Avoid_: member row

**Recipient**:
A record of the source that an explicit population or an allocation distributes over.

**Activity**:
Finer records joined to population members by declared keys and a declared period derivation. Activity that matches no member is counted and never widens the population.

**Source record reference**:
A reference to a particular observation in a bound dataset, distinct from the business identity that may persist across runs.

**Value mapping**:
An explicit correspondence between source values and another vocabulary, such as a supplier's item description and a contracted item identifier.

**Observed detail**:
Source-supplied records at a finer grain linked to a parent record; their presence does not imply allocation of the parent's measures.

**Comparable subset**:
The output records whose required comparisons are resolved, distinct from the full population containing unresolved records.

**Measure ownership**:
The grain at which a measure has its original meaning; repeating it as context at a finer grain does not make it additive there.

**Broadcast**:
The use of an equal- or coarser-grained value as context on each related output record. The value keeps its original measure ownership.

**Aggregation**:
A rule for summarising values from finer records at a named grain, such as summing payments by order.

**Allocation**:
A rule for distributing an owned quantity among eligible recipients so that assigned amounts and any residual equal the original quantity.

**Stack**:
An output that unions rows from two or more outputs sharing identical column names and types, preserving input order without changing grain.

**Window**:
An output that computes partitioned ranking, offset (`lag`, `lead`), or running aggregate columns over an existing output's finished rows.

**Graduated pricing**:
A calculation that evaluates marginal charges across bands of a looked-up tier schedule (`graduated`), keeping each tier's rate exact.

**Unique key**:
A declared combination of fields that should not repeat within a source; duplicate values are checked before outputs run and recorded in `_duplicate_evidence` (or fail the run if strict).

**Bundle**:
An atomic output directory written to disk containing one table file per output and evidence table (in CSV, Parquet, or Arrow IPC format), `schema.json`, and `manifest.json`.

**Evidence level**:
The run policy setting controlling which lines write evidence: `problems` (default: unresolved, ambiguous, and agreeing-duplicate lines), `full` (every line with full candidate snapshots), or `full_compact` (every line with candidate references).
