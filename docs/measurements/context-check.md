# Checking that a context measure has one value

Recorded 2026-12-23 on x86_64. Before, the check compared every value of a group with
each different value it had already met. After, it goes through the values once and
counts them in a hash set.

## Setup

| Item | Value |
| --- | --- |
| Before | `0f47007` |
| After | the same commit with only the change this page describes |
| Build | `cargo build --release --example run`, rustc 1.94.0 |
| Machine | Intel i7-8750H, 12 threads, 15 GiB RAM |
| Data | one group, each line with its own customer and budget, written by the script |

```sh
python3 scripts/bench/context.py before=BEFORE/run after=AFTER/run --runs 3
python3 scripts/bench/context.py after=AFTER/run --values 200000
```

The [benchmark](../../scripts/bench/context.py) times the whole process: it validates,
reads both files, matches the lines and reduces the group. `count` is a measure without
the check, and `context` is one that fails it. Other builds were running (load average 8
to 11), so differences of a few hundredths of a second mean nothing.

## Results

Best time in seconds, of 3 runs for 16,000 values and 5 for 200,000:

| Build | Different values | `count` | `context` |
| --- | ---: | ---: | ---: |
| before | 16,000 | 0.042 | 8.976 |
| after | 16,000 | 0.046 | 0.045 |
| after | 200,000 | 0.322 | 0.344 |

The target was under 0.1 s for the check over 16,000 values. **It is met**: the whole
process, with the check in it, takes 0.045 s.
