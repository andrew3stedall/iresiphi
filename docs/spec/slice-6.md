# Slice 6: evidence for problem lines by default

Parent: https://github.com/andrew3stedall/iresiphi/issues/1.

Until this slice a run recorded evidence for every selected line: the line's original values, every candidate of every lookup, and every component, each with its own original values. For the 100,000-line workload that turned 13.5 MB of input into 757 MB of results and evidence. The run failed under the default 256 MiB limits and peaked above 5 GB of resident memory ([measurement](../measurements/workload-100k.md)).

The developer decided on 2026-11-14 that this is not what the library is for. Its job is to describe how datasets connect and to make them easy to use together; it should not have to hold or emit much data. A full per-line trace is an audit tool, so it becomes something a policy asks for. This is a developer decision. It supersedes the part of decision #9 that made complete line evidence unconditional.

## Contract

1. **Policy.** The policy gains `evidence`, one of:
   - `problems` (the default): a run records primary, candidate and detail evidence for selected lines whose `_status` is not `matched`, and for resolved lines matched through agreeing duplicate candidates (`src/engine/line.rs`).
   - `full`: a run records evidence (including full candidate snapshots) for every selected line, as before this slice.
   - `full_compact`: records the same lines as `full`, with primary lookup candidates stored as source references resolved against `_candidate_evidence` (`src/model.rs`).
2. **What does not change.** Output rows and their `_status`, `_reason` and `_parent` columns, counts, totals, reconciliation, diagnostics and their samples, checks, source reads, placement and transfers are identical under all three levels. Evidence level never changes a recipe's canonical JSON or hash.
3. **A recorded line is recorded whole.** Under `problems`, each unresolved line and each resolved line matched through agreeing duplicate candidates carries the same primary record, candidate records and detail records it has under `full`. The `problems` evidence is the `full` evidence restricted to those lines, in the same order.
4. **Allocation evidence** is per partition, not per line, and is recorded under every level. A member's own `allocations` entry is part of its primary record and follows rule 1.

   **Duplicate evidence** is per clashing group of a `unique` check, not per line, and is recorded in full under every level, whether or not an output is anchored on the source. Groups are numbered from 1 in the order of sources, their checks, and the first record of each group. A line's own `duplicates` entry holds the check, the group's number and its size; it is part of the line's primary record and follows rule 1. Group records do not count toward `limits.candidate_pairs`.
5. **Limits.** `limits.output_bytes` and `limits.retained_bytes` count what the run records. `limits.candidate_pairs` still bounds qualified lookup candidates, and the candidate and detail records the run writes. Evidence is never truncated to fit: a level's records are written in full or the run fails with `RESOURCE_LIMIT`.
6. **Disclosure.** The manifest's `policy` and `evidence.level` state the level. Under `problems` the `evidence` check's coverage says how many selected lines were recorded and that cleanly resolved lines are counted, not recorded. The `output.population` check claims each line appears once in its output; it claims the same of the evidence only under `full` and `full_compact`.
7. **Bundles** always contain the `_evidence`, `_candidate_evidence` and `_detail_evidence` tables. Under `problems` they hold only unresolved lines and agreeing-duplicate lines, and are empty when every line resolves with a single candidate per lookup.
8. **Bindings.** Python's `policy(...)` takes `evidence=`; the Node `Policy` type gains `evidence`. Both pass the value through unchanged.

## Acceptance

Through the public validate/explain/run seam:

1. The two-supplier invoice fixture under the default policy: the same rows, totals, diagnostics and counts as under `full`; evidence only for the unresolved lines, each record equal to its `full` counterpart.
2. A fixture in which every line resolves records no primary, candidate or detail evidence, and its bundle's evidence tables are empty.
3. The 100,000-line workload runs under the default limits, with no raised byte limits (originally gated on both architectures; local CI now runs on x86_64 only, see [ci.md](../ci.md)).
4. An unknown `evidence` value is `INVALID_POLICY`.

## Out of scope

Sampling. Recording evidence for chosen lines or outputs. Re-deriving evidence for one line after a run. A level that records nothing.

*(Note: `full_compact`, originally listed here, is now implemented and documented under Contract clause 1 above: each entry in a primary relationship's `candidates` array is a source reference resolved in candidate evidence by matching `output`, `source`/`anchor`, `relationship`, and `candidate`, while candidate evidence holds both original and projected fields and the manifest records `evidence.level = "full_compact"`.)*
