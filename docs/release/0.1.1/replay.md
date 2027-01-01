# 0.1.1 workflow replay

`scripts/release/replay.py` ran on the Linux x86_64 wheels of [Wheels run 52527898021](https://github.com/andrew3stedall/iresiphi/actions/runs/52527898021),
built from `e44a46940d792a6349fa0b956d6a0836ea826ba4`. Their hashes are in [go-no-go.md](go-no-go.md). Each wheel was installed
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

The workflows are those of the [two-workflow validation](../0.1.0/two-workflow-validation.md). The
replay does not measure how easy the library is to learn.
