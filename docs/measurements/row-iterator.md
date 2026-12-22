# Row iterator measurements

`RowIterator` used to copy a batch of up to 8,192 rows and hand them out one by one.
It now claims and copies one row per call, so that threads can share it. This record
checks that a single thread does not pay for that.

Recorded 2026-12-22 on Linux x86_64 (Intel Core i7-8750H), CPython 3.14.8. "Before" is
`71f3888`; "after" is the same commit with this change. Both extensions were release
builds with the `python-abi3` feature. The table has 200,000 rows of `id` (string) and
`amount` (decimal). One pass is `sum(1 for _ in result.rows("o"))` on one thread.

Other builds ran on the host and moved the time of a pass by a factor of three. So one
process per build was pinned to the same CPU and the two took turns, pass by pass, for
60 passes each. Which build went first alternated.

| Metric | Before | After | After / before |
| --- | ---: | ---: | ---: |
| Best pass of 60 | 173.6 ms | 165.3 ms | 0.95 |
| Best of five, median of 12 groups | 443.3 ms | 434.7 ms | 0.98 |
| Median pass | 454.6 ms | 459.8 ms | 1.01 |

The median ratio of the 60 pairs was 0.998, with quartiles 0.934 and 1.072. The ratio of
each group's best of five was between 0.95 and 1.15, and 11 of the 12 were at most 1.06.
The limit was 1.1 times the time before, so rows are claimed one at a time and not in
blocks.

A first version that built a list and looked up the column order for each row took about
1.3 to 1.4 times as long. The iterator therefore keeps the column order and copies the row
without a list.
