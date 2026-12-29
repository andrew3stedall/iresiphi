# 0.1.0 workflow replay

`scripts/release/replay.py` ran on the Linux x86_64 wheels of [Wheels run 52427092352](https://github.com/andrew3stedall/iresiphi/actions/runs/52427092352),
built from `6bb2c52fb7966a5924f5015fffab247cefeb3fa6`. Their hashes are in [go-no-go.md](go-no-go.md). Each wheel was installed
offline in a fresh container of the pinned manylinux_2_28 image. The data and the expected
rows are private, so this page shows only verdicts.

| Case | cp312 | cp313 | cp314 | cp315 |
| --- | --- | --- | --- | --- |
| Four saved recipes keep their hash | passed | passed | passed | passed |
| Freight 1 | passed | passed | passed | passed |
| Freight 2 | passed | passed | passed | passed |
| Freight 3, with the repaired recipe | passed | passed | passed | passed |
| Support 1 | passed | passed | passed | passed |
| Support 2 | passed | passed | passed | passed |
| The broken delivery is refused in validation and in the run | passed | passed | passed | passed |
| The minimum charge edit changes only the reviewed rows | passed | passed | passed | passed |

The workflows are those of the [two-workflow validation](two-workflow-validation.md). The
replay does not measure how easy the library is to learn.
