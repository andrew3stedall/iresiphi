# Memory of a run over one SQLite file

Recorded 2026-12-22. These are observations of a few runs on one shared development
machine, not benchmarks and not promises about any other machine.

A run used to hold a SQLite file up to three times: the bytes it read, SQLite's own copy
and one more copy for each later read of a streamed source. It now holds one image, which
every connection reads in place. "Before" is commit `6c3e661`, "after" is that commit with
this change.

## Results

The run has one source, a table of `id` (integer), `net` (text, read as a decimal) and
`note` (text). An output keeps ten of its records, so the results take almost no memory.
The increase is the process's peak resident set (`VmHWM`) less its resident set just
before `run` (27 to 28 MB). The limits `file_bytes`, `input_bytes` and `retained_bytes`
were 1 GiB, and the others had their defaults. Each cell gives the lowest and highest of
three runs.

| File | Records | Fields read | Outputs | Increase before | Increase after | After, in files |
| ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 61.6 MB | 60,023 | `id`, `net`; `note` has 1,000 characters | 1 | 208 to 223 MB | 82 to 99 MB | 1.33 to 1.60 |
| 95.0 MB | 92,568 | `id`, `net`; `note` has 1,000 characters | 1 | 309 to 312 MB | 117 to 119 MB | 1.24 to 1.25 |
| 61.8 MB | 499,172 | all; `note` has 100 characters | 1 | 224 to 242 MB | 100 to 117 MB | 1.61 to 1.89 |
| 95.4 MB | 769,827 | all; `note` has 100 characters | 1 | 334 to 349 MB | 142 to 159 MB | 1.48 to 1.66 |
| 61.8 MB | 499,172 | all; `note` has 100 characters | 2 | 304 to 325 MB | 134 to 139 MB | 2.17 to 2.24 |

The target was an increase under 1.5 times the file. The 95.0 MB file with long records
meets it in every run. The 61.6 MB file with long records meets it in two runs of three,
and the files with many short records mostly do not.

The part over one file is not another copy of it. The same run over a 2.0 MB file with
short records grew by 32 to 34 MB, and that does not depend on the size of the file. The
rest grows with the number of records: the run holds the keys of each one.

## Reproduction

Build the extension of each commit and place it in a copy of the Python package:

```sh
cargo build --release --locked --lib --features python-abi3
mkdir -p after && cp -r python/iresiphi after/
cp target/release/libiresiphi.so after/iresiphi/_native.abi3.so
PYTHONPATH=after python3 sqlite_rss.py long-62.db 61.6 1000
PYTHONPATH=after python3 sqlite_rss.py short-62.db 61.6 100
OUTPUTS=2 PYTHONPATH=after python3 sqlite_rss.py short-62.db 61.6 100
```

`sqlite_rss.py` creates the file when it does not exist, and runs on Linux:

```python
import os, sqlite3, sys
import iresiphi
from iresiphi import build as b

path, size, note = os.path.abspath(sys.argv[1]), float(sys.argv[2]) * 1e6, int(sys.argv[3])
if not os.path.exists(path):
    db = sqlite3.connect(path)
    db.execute("CREATE TABLE orders (id INTEGER, net TEXT, note TEXT)")
    rows = int(size / (note + 16) * (0.94 if note < 500 else 0.99))
    db.executemany("INSERT INTO orders VALUES (?, ?, ?)",
                   ((n, f"{n % 9973}.25", f"{n:0{note}}") for n in range(rows)))
    db.commit()
    db.close()

def rss(name):
    return next(int(line.split()[1]) * 1024 for line in open("/proc/self/status")
                if line.startswith(name))

fields = {"id": b.field("id", b.int64_type()), "net": b.field("net", b.decimal_type())}
if note < 500:
    fields["note"] = b.field("note", b.string_type())
outputs = [b.output(name, "orders", [b.column(f, b.ref("orders", f)) for f in fields],
                    eligibility=b.less_equal(b.ref("orders", "id"), b.lit(9)))
           for name in ("first", "second")[:int(os.environ.get("OUTPUTS", 1))]]
recipe = iresiphi.Recipe(b.recipe("rss", [b.source("orders", fields, ["id"])], outputs))
bindings = {"orders": b.binding(path, "sqlite", table="orders")}
policy = b.policy(limits={n: 1 << 30 for n in ("file_bytes", "input_bytes", "retained_bytes")})
before = rss("VmRSS")
result = iresiphi.run(recipe, bindings, policy)
grown, file = rss("VmHWM") - before, os.path.getsize(path)
print(f"file {file / 1e6:.1f} MB, increase {grown / 1e6:.0f} MB = {grown / file:.2f} files, "
      f"rows {len(list(result.rows('first')))}")
```
