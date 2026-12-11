# Allocation and locality in Iresiphi

The follow-up experiments found an end-to-end speedup above 10× on invoice
recipes with long rate histories. The interval sweep and candidate storage
measurements are in [Date-qualified joins with long rate histories](../measurements/temporal-join.md).

The first implementation candidate is the uniqueness checker’s index of row positions. In the isolated grouping experiment below, an indexed representation removed one heap allocation per singleton and cut elapsed time and peak RSS across three allocator configurations on all-unique input. The relationship candidate index is a separate opportunity. Its memory cost can be estimated from a degree histogram before building a prototype. Test allocator choice separately on the same executable and inputs. Change scheduling only if a trace shows workers repeatedly touching the same data or waiting for an earlier batch. The engine source examined was at `d843c70`. [Relationship index and traversal](../../src/engine.rs) · [Ordered worker queue](../../src/parallel.rs)

## What the original allocators optimized

Evans’s 2006 jemalloc assigned threads to independently locked arenas. Within an arena, small objects of one size class occupy runs of pages. Preferring low addresses for reuse helps concentrate live objects on fewer pages. Independent arenas reduce lock contention, but a free slot in one arena cannot satisfy a request in another. For Iresiphi, two workers can finish batches with identical live payload sizes and still leave different resident footprints depending on which pages retain live objects. Measure RSS through batch completion as well as at its peak. [Evans, A Scalable Concurrent malloc(3) Implementation for FreeBSD, §§3–4](https://people.freebsd.org/~jasone/jemalloc/bsdcan2006/jemalloc.pdf)

Classic TCMalloc served small requests from per-thread, per-size-class free lists. A miss fetched a batch from a central list, amortizing synchronization. Central lists obtained spans from the page heap. A worker that repeatedly creates and drops similarly sized scratch objects can reuse its own free list. A worker that sends owned results to the caller for destruction creates a different pattern: the thread freeing the objects and the next thread requesting them may differ. Trace those two lifetimes separately. Record the allocator implementation and version in every comparison since Google's current TCMalloc also supports a per-CPU front end. [Classic TCMalloc design](https://gperftools.github.io/gperftools/tcmalloc.html) · [Google TCMalloc design](https://google.github.io/tcmalloc/design.html) · [Iresiphi result handoff](../../src/parallel.rs)

## Store relationship matches in traversal order

The SODA 2024 paper *The Time Complexity of Fully Sparse Matrix Multiplication* parameterizes work by both input and output nonzeros. Two sparse relations can compose to a dense result: if each of N anchors reaches the same intermediate row, which reaches N detail rows, enumerating every anchor/detail pair emits N² pairs from 2N links. Iresiphi's batch fetch already tracks distinct reached positions. For this example it can fetch N detail rows once per batch while retaining each anchor's logical matches. A matrix product that collapses paths would lose distinctions needed for ambiguity and evidence. Apply the paper's choice of quantities to measure. Its algebraic running-time bound applies to matrix multiplication. [SODA paper](https://arxiv.org/abs/2309.06317) · [Batch traversal and candidate index](../../src/engine.rs)

For one relationship with N source rows and E candidate positions, compare the existing vector of two-inline-slot small vectors with N+1 offsets into one contiguous array of E positions. Adjacent equal offsets encode a miss. Preserve candidate order and repeated positions. On this x86_64 target, using usize throughout, the proposed payload is 8(N+1+E) bytes before spare capacity. The baseline includes N small-vector headers with inline storage plus heap capacity for rows exceeding two matches. Measure the actual type size, capacity and degree distribution. Include peak bytes during construction: converting a completed index keeps both representations live. Try appending positions and end offsets directly if the builder finalizes source rows in order. [Candidate representation](../../src/engine.rs)

A one-shot lookup with one match per row already fits inline and may gain little from a second array load. A dense offset vector also costs about 8N bytes when only a handful of rows match. Include both cases and a high-fan-out case. Measure construction, repeated traversals, candidate visits, distinct fetched rows and emitted evidence separately. This distinguishes a smaller index from savings that arise only because a projection requests fewer relationships. [Projection and fetch logic](../../src/engine.rs)

## Keep reusable work together without delaying ordered output

Rajaraman, Stalfa and Yang model unit jobs with precedence constraints and input/output communication delays. Executing a predecessor on the same machine avoids a delay charged for a remote dependency. Their approximation results depend on the delay model. In Iresiphi, a worker is a thread that may migrate, cache lines can be shared, and job sizes vary. The transferable question is how much repeated setup or data access a placement saves, compared with the idle time it introduces. [Scheduling under Non-Uniform Job and Machine Delays](https://arxiv.org/abs/2207.13121)

Test two adjacent batches as one worker assignment when they read overlapping candidate ranges. Compare with today's shared queue at equal worker count and equal maximum outstanding **original batches**. Keep per-batch sequence numbers, ordered consumption, panic propagation and earliest-error behavior. Record overlap, worker CPU time, time the caller waits for the next sequence number, and bytes held by completed later batches. A heavy first batch followed by cheap ones can block ordered delivery already. Pairing it with another heavy batch can extend the stall and leave a worker idle. Interleaving disjoint lookup keys supplies a second control where adjacency offers little reuse. [Worker bounds, backpressure and error ordering](../../src/parallel.rs)

## Evaluation on the local x86_64 runner

1. Use the existing invoice workload and retain its evidence settings. Add controlled inputs for zero, one, two and many candidates, a shared hub, and clustered versus shuffled keys with identical degrees. Keep the inputs and recipe fixed within each comparison. Check ordered values, evidence, unresolved records and the first reported error against the baseline. Include a failure in a later batch that finishes first. [Workload](../measurements/workload-100k.md) · [Acceptance tests](../../tests/acceptance.rs) · [Worker contract](../../src/parallel.rs)
2. First compare the default allocator, jemalloc and classic TCMalloc with the current index and scheduler. Verify which allocator serves the executable's allocations. Then change only the index, then only scheduling. Repeat a winning combination to test for interaction. Run with one worker and with the usual worker count. Include both a fresh process and repeated runs within a long-lived process to expose retained pages.
3. Interleave configurations across repeated runs, record build flags, CPU set, versions and input hashes, and report paired wall-time differences with their spread. Collect phase times, peak and post-run RSS, allocation counts by size class and allocating/freeing thread, and queue waits. Collect expensive traces in separate diagnostic runs. Advance an index change if it reduces peak bytes on the target workload without a repeatable end-to-end slowdown. Advance a scheduler change only if its wall-time gain survives the skew control and preserves ordering and memory bounds. An allocator win confined to a synthetic allocation loop supplies no basis for changing the library default. [Evans on application-level measurement](https://people.freebsd.org/~jasone/jemalloc/bsdcan2006/jemalloc.pdf)

## Two iterations on uniqueness grouping

A declared unique business key gives the engine a useful expectation. Most keys in a clean source should have one position, yet the current grouping loop calls `or_default().push(i)` on a vector for every key. A successful uniqueness check later discards every singleton. With N distinct non-null keys, this creates N position buffers to record zero clashes. The opportunity exists only on sources with a declared check. It is independent of the downstream per-row diagnostics table, which the experiment leaves out. [Grouping and diagnostic construction](../../src/engine.rs) · [Uniqueness scenarios](../../tests/unique_keys.rs)

**Iteration 1.** Keep the first row number inline in a Rust enum and promote to a vector on the second occurrence. On 500,000 unique keys, baseline → inline median elapsed time was 120.3 → 82.9 ms with jemalloc and 119.5 → 89.4 ms with gperftools. With gperftools, peak RSS stayed at 108.7 MiB. Eliminating allocations alone did not reduce resident memory in that configuration.

**Iteration 2.** Give each hash entry one machine word. It contains either the first position or an index into a separate list of duplicate groups. Only the second occurrence creates a group. Later rows append in source order. The experimental high-bit tag requires a checked row bound. This design also lets the grouping phase discard the key table before traversing duplicate groups. The table below compares this complete change with a fresh baseline in the same randomized run. Each cell shows median elapsed milliseconds / median process peak MiB.

| Occurrences per key | Backing allocator | Current vector | Indexed groups |
| --- | --- | ---: | ---: |
| 1 | System | 232.9 / 110.8 | 140.9 / 65.7 |
| 1 | jemalloc | 106.1 / 114.1 | 71.3 / 73.0 |
| 1 | gperftools TCMalloc | 108.6 / 108.8 | 75.5 / 77.0 |
| 2 | System | 128.7 / 56.5 | 99.4 / 39.7 |
| 2 | jemalloc | 87.2 / 71.5 | 62.0 / 47.8 |
| 2 | gperftools TCMalloc | 79.3 / 59.7 | 76.1 / 44.3 |
| 100 | System | 36.3 / 13.2 | 30.9 / 13.2 |
| 100 | jemalloc | 32.5 / 13.2 | 31.0 / 13.3 |
| 100 | gperftools TCMalloc | 30.0 / 18.8 | 31.1 / 21.2 |

On unique inputs, indexed groups cut median time by 33% under jemalloc and 30% under gperftools, and cut peak RSS by 36% and 29% respectively. On groups of 100, the gperftools result went the other way on both metrics. Keep this distribution as a regression case. A related sparse-workspace paper found that the preferable representation also changes with the input in sparse tensor computations. Its numerical speedups belong to those computations. [Zhang, Hsu and Kjolstad, 2024](https://arxiv.org/abs/2404.04541)

**What was measured.** Local Intel i7-8750H, one logical CPU (1), rustc 1.94.0 with `-O`, 500,000 decimal string keys computed as `(i % cardinality).to_string()`, fresh processes, seven repetitions per cell per iteration, randomized order. jemalloc 5.4.0 and gperftools 2.19.1 were selected via LD_PRELOAD. Modern google/tcmalloc remains an unmeasured baseline. Timing includes key creation, map growth, group traversal and destruction. Peak RSS comes from wait4 and includes process overhead, with a launcher floor around 13 MiB. Checks covered duplicate group count, total number of duplicate positions and sum of their indices. This experiment omits Iresiphi’s composite key encoding, null filtering, evidence generation and concurrency. Timings are medians on one shared machine. They establish a kernel result, with whole-recipe benefit still open.

**Decision.** Prototype indexed groups behind the existing uniqueness check first. Run a recipe that actually declares uniqueness, with clean, clustered, shuffled, highly duplicated and null-containing composite keys. Check reference ordering within every group, ordering across rules, diagnostic samples, cancellation and evidence against the existing behavior. Measure what fraction of the recipe spends time in grouping. For example, a one-third reduction in a phase consuming 6% of wall time saves only 2% overall. Advance only with a reproducible whole-recipe gain in time or peak memory and an acceptable dense-case cost. The earlier [pipeline profile](../measurements/pipeline-profile.md) describes a different commit and workload and cannot supply that fraction.

<details>
<summary>Reproduce the grouping experiment on x86_64 Linux</summary>

Save the Rust block as `group.rs` and compile with `rustc -O group.rs -o group`. Both iterations use the same baseline. The driver below runs all three modes in separate randomized rounds, equivalent to the original two binaries except that both candidate branches are compiled in. The system configuration assumes LD_PRELOAD is unset in the parent.

```rust
use std::{collections::HashMap, time::Instant, hint::black_box};
enum Positions { One(usize), Many(Vec<usize>) }
fn main() {
    let a: Vec<_> = std::env::args().collect();
    let n = 500_000usize;
    let cardinality: usize = a[2].parse().unwrap();
    let start = Instant::now();
    let mut tally = (0usize, 0usize, 0usize);
    let mut account = |v: &[usize]| if v.len() > 1 {
        tally.0 += 1;
        tally.1 += v.len();
        tally.2 += v.iter().copied().sum::<usize>();
    };
    if a[1] == "vec" {
        let mut m = HashMap::<String, Vec<usize>>::new();
        for i in 0..n { m.entry((i % cardinality).to_string()).or_default().push(i); }
        for v in m.into_values() { account(&v); }
    } else if a[1] == "indexed" {
        use std::collections::hash_map::Entry;
        const TAG: usize = 1 << (usize::BITS-1);
        assert!(n < TAG);
        let mut m = HashMap::new();
        let mut duplicates = Vec::<Vec<usize>>::new();
        for i in 0..n {
            match m.entry((i % cardinality).to_string()) {
                Entry::Vacant(e) => { e.insert(i); }
                Entry::Occupied(mut e) => {
                    let j = *e.get();
                    if j < TAG {
                        e.insert(TAG | duplicates.len());
                        duplicates.push(vec![j,i]);
                    } else { duplicates[j ^ TAG].push(i); }
                }
            }
        }
        drop(m);
        for v in duplicates { account(&v); }
    } else {
        use std::collections::hash_map::Entry;
        let mut m = HashMap::new();
        for i in 0..n {
            match m.entry((i % cardinality).to_string()) {
                Entry::Vacant(e) => { e.insert(Positions::One(i)); }
                Entry::Occupied(mut e) => match e.get_mut() {
                    Positions::One(j) => { let v = vec![*j,i]; e.insert(Positions::Many(v)); }
                    Positions::Many(v) => v.push(i),
                }
            }
        }
        for p in m.into_values() { if let Positions::Many(v) = p { account(&v); } }
    }
    println!("{} {:?}", start.elapsed().as_micros(), black_box(tally));
}

```

```python
import os, subprocess, itertools, random, statistics
from collections import defaultdict

for candidate, seed in [('inline', 8421), ('indexed', 8422)]:
    jobs = list(itertools.product(['system', 'jemalloc', 'tcmalloc'],
                                  ['vec', candidate], [500000, 250000, 5000])) * 7
    random.Random(seed).shuffle(jobs)
    results = defaultdict(list)
    for allocator, mode, cardinality in jobs:
        env = os.environ.copy()
        if allocator != 'system':
            env['LD_PRELOAD'] = f'/usr/lib/lib{allocator}.so'
        proc = subprocess.Popen(['taskset', '-c', '1', './group', mode, str(cardinality)],
                                env=env, stdout=subprocess.PIPE)
        _, status, usage = os.wait4(proc.pid, 0)
        assert status == 0
        elapsed, tally = proc.stdout.read().decode().strip().split(' ', 1)
        expected = (0, 0, 0) if cardinality == 500000 else (cardinality, 500000, 499999*500000//2)
        assert tally == str(expected)
        results[allocator, cardinality, mode].append((int(elapsed)/1000, usage.ru_maxrss/1024))
    for label, samples in sorted(results.items()):
        print(label, [statistics.median(column) for column in zip(*samples)])
```

</details>
