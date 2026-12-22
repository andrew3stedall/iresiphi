# Matching records by decimal keys

Recorded 2026-12-23 on x86_64. Before, hashing or comparing a decimal key wrote its
canonical text to a new string each time. After, it uses the sign and the digits where
they stand in the value.

## Setup

| Item | Value |
| --- | --- |
| Before | `e76e939` |
| After | the same commit with only the change this page describes |
| Build | `cargo build --release --example run`, rustc 1.94.0 |
| Machine | Intel i7-8750H, 12 threads, 15 GiB RAM |
| Data | 1,000,000 records that look in 100,000 target records, written by the script |

```sh
python3 scripts/bench/decimal_keys.py before=BEFORE/run after=AFTER/run --runs 7
```

The [benchmark](../../scripts/bench/decimal_keys.py) matches the same records twice: by
decimal keys such as `17.50`, and by int64 keys such as `17`. It reports the join phase,
which is `timings_ms.lookups` in the manifest. That phase indexes the target keys and
looks up every record, on several threads. Other builds were running (load average 12 to
22), so the medians are higher than the best times.

## Results

Time in milliseconds, of 7 runs:

| Build | int64, best | decimal, best | decimal / int64 | int64, median | decimal, median |
| --- | ---: | ---: | ---: | ---: | ---: |
| before | 113 | 135 | 1.19 | 125 | 157 |
| after | 111 | 121 | 1.09 | 120 | 130 |

The target was a decimal join phase within 1.25 times that of int64. **It is met**, at
1.09. The best times met it before the change too, at 1.19. The medians did not: their
ratio was 1.26, and is now 1.08.
