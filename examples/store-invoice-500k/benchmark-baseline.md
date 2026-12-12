# 500,000 sales line baseline

Five sequential runs of the release example on an Intel Core i7-8750H
(6 cores, 12 logical CPUs, 15 GiB RAM), using the fixture recipe, bindings,
and policy in this directory. The checkout was based on commit `064c3cc`.
The measured binary SHA-256 was
`46a0b8a249165f9ca905b34534674c0a5b3c13a1bd314e7be389d9ddcec2ed19`.

| Run | Wall time (s) | User CPU (s) | System CPU (s) | Peak RSS (KiB) | Bundle bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 3.540 | 14.691 | 0.461 | 674544 | 51542178 |
| 2 | 3.560 | 15.620 | 0.431 | 674636 | 51542174 |
| 3 | 3.648 | 15.378 | 0.452 | 672636 | 51542174 |
| 4 | 3.363 | 14.574 | 0.451 | 674692 | 51542174 |
| 5 | 3.628 | 15.588 | 0.419 | 676020 | 51542175 |

Median wall time was 3.56 seconds, or about 140,450 sales lines per second.
Median peak RSS was about 659 MiB. Each run processed 500,000 sales lines
and 500 invoice summaries with zero unresolved rows. Aggregate variance
against the rate card was 122.57 and net header variance was 7.55.

The measurement starts at process launch and includes recipe validation,
planning, reconciliation, and bundle writing. Compilation and output
cleanup are outside the measurement. Each run used a fresh output directory
and the OS file cache was left in its normal state. Wall time was measured
with Python's monotonic performance clock and CPU and peak RSS with Linux
`wait4`. These measurements cover the whole command and do not isolate
individual phases.
