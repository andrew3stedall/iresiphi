# Bundle write calls

`manifest.json` and `schema.json` used to be written one JSON token at a time, each in
its own write call. They now go through a 64 KiB buffer.

Recorded 2026-12-23 on Linux x86_64, release builds, counted for the whole process with
strace 7.2:

```sh
strace -f -c -e trace=write PROGRAM
```

| Bundle | Before | After |
| --- | ---: | ---: |
| Allocation, 4,000 output rows, 3.0 MB | 340,033 | 58 |
| `examples/store-invoice-fixture`, 800 sales lines, 0.1 MB | 9,383 | 33 |

The first bundle comes from a Python program (CPython 3.14.8). It reads 2,000 stores and
4,000 monthly goals and allocates each goal to the store with
`allocate(..., residual="largest_remainder")`. Its manifest is 856 KB. "Before" is
`7c23c98`, where the run alone, without the program's own printing, made 340,027 write
calls. The second is `examples/run.rs` on the fixture. "Before" is `ec2cdfd`. "After" is
`ec2cdfd` with this change in both rows.

In the first bundle, the tables and `schema.json` were identical byte for byte before and
after. `manifest.json` differed only in the run ID, the timings and the peak memory.
