# Disk-backed join measurements

Linux x86_64, Rust 1.94.0, comparing the DataFusion baseline at `492d055`
with the disk-backed join at `8d36855`. Each cold build used an empty target
directory and ran `cargo build --locked --release --example workload`. These
are single build measurements on the same host.

| Metric | DataFusion | Disk-backed join |
| --- | ---: | ---: |
| Cold release build | 634.71 s | 416.17 s |
| Release workload executable | 133,346,080 bytes | 21,981,224 bytes |
| Python wheel | 40,714,916 bytes | 8,681,438 bytes |

The wheel baseline is the CPython 3.12 manylinux wheel from the
[0.1.0 qualification](../release/0.1.0/final-qualification.md). The measured
replacement is a local `cp312-abi3-linux_x86_64` wheel built with maturin 1.16.0.
The wheel sizes include differences in ABI and platform packaging.

The [workload runner](../../scripts/bench/workloads.py) alternated the two
release executables over the same generated fixtures, three times per
executable, pinned to CPUs 8–11. Other builds and tests were active on the host.
The runner verified matching statuses, row counts and bundle file digests
after normalizing run-specific manifest fields.

| Invoices | Build | Median wall | Min–max wall | Median user CPU | Max peak RSS |
| --- | --- | ---: | ---: | ---: | ---: |
| 100,000 | DataFusion | 2,275 ms | 2,272–2,791 ms | 2,995 ms | 118 MiB |
| 100,000 | Disk-backed join | 2,675 ms | 2,381–3,304 ms | 2,997 ms | 108 MiB |
| 400,000 | DataFusion | 10,145 ms | 10,009–10,885 ms | 11,986 ms | 261 MiB |
| 400,000 | Disk-backed join | 10,406 ms | 9,611–11,446 ms | 11,976 ms | 253 MiB |

The workload comparison measures whole invoice runs. The focused Rust join
tests force the fallback and cover multi-run merges, skewed keys, exact
decimals, candidate limits, cancellation and temporary-file cleanup.
