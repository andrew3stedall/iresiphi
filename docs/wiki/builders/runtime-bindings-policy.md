# Runtime Bindings & Policy Builders

[Home](../README.md) · [Builders](README.md) · **Runtime Bindings & Policy**

Runtime inputs kept strictly outside the `.iresiphi` recipe document so the same recipe can be re-run against different files, formats, and environments without changing its [`Recipe.hash`](../classes/recipe.md#hash).

| Builder | Summary |
| --- | --- |
| [`json`, `ndjson`, `csv`, `xlsx`, `sqlite`](#json-ndjson-csv-xlsx-and-sqlite) | Name the file or files a source is read from, by their type. |
| [`pdf`](#pdf) | Experimental binding for the words, lines, blocks or table rows of PDF files. |
| [`parquet`, `arrow`, `arrow_table`, `postgres`, `snowflake`](#experimental-sources-parquet-arrow-arrow_table-postgres-and-snowflake) | Experimental bindings for Parquet, Arrow IPC, Python dataframes, PostgreSQL, and Snowflake. |
| [`binding`](#binding) | Bind one recipe source ID to a concrete source with adapter settings. |
| [`policy`](#policy) | Declare allowed read/output roots, resource budgets, placement, key transfers, and evidence policy. |

---

## `json`, `ndjson`, `csv`, `xlsx` and `sqlite`

Name the file a source is read from, or a list of files. `json` also reads [JSON held in memory](#json-held-in-memory). `iresiphi` exports them at the top level.

### Syntax

```python
iresiphi.json(path, *, allow_absent_fields=None, date_format=None, timestamp_format=None, timezone=None, number_format=None)
iresiphi.ndjson(path, *, allow_absent_fields=None, date_format=None, timestamp_format=None, timezone=None, number_format=None)
iresiphi.csv(path, *, header_row=None, encoding=None, delimiter=None, quote=None,
             null_tokens=None, leave_out=None, date_format=None, timestamp_format=None,
             timezone=None, number_format=None)
iresiphi.xlsx(path, *, sheet=None, range=None, header_row=1, decimal_quantization=None,
              excel_dates=None, leave_out=None, date_format=None, timestamp_format=None, timezone=None,
              number_format=None)
iresiphi.sqlite(path, *, table=None, timezone=None)
```

Each returns the same dict as [`binding`](#binding) with that adapter, whose settings are described there. A relative path is taken from the current directory at the time of the call. All but `sqlite` take a list of paths, to [read several files as one source](#several-files-as-one-source).

A run needs the `sheet` of a workbook, or a named `range` or table in it, and the `table` of a database. Without them, [`inspect`](../functions/README.md#inspect) looks at every one.

### Example

```python
import iresiphi as rsp

files = {
    "a": rsp.json("supplier_a.json"),
    "orders_log": rsp.ndjson("orders.ndjson"),
    "rates": rsp.csv("rates.csv", null_tokens=["NULL", "\\N"]),
    "enrichment": rsp.xlsx("enrichment.xlsx", sheet="Review"),
    "first_tab": rsp.xlsx("enrichment.xlsx", sheet=1, header_row=2),
    "named_tbl": rsp.xlsx(
        "enrichment.xlsx",
        range="Orders",
        decimal_quantization={"amount": {"scale": 2, "rounding": "half_even"}},
        excel_dates=["booked"],
    ),
    "orders": rsp.sqlite("sales.sqlite", table="orders", timezone="UTC"),
    "invoices": rsp.csv("invoices.csv", date_format="DD/MM/YYYY",
                        number_format={"thousands": ",", "symbol": "$"},
                        delimiter=";", quote='"', encoding="windows-1252",
                        header_row=4, leave_out={"Invoice": "Total"}),
    "sales": rsp.csv(["sales-01.csv", "sales-02.csv"]),
}
with rsp.run(recipe, files) as result:
    ...
```

---

## `pdf`

*(Experimental)* Read the words, lines or blocks of one or more PDF files, or the rows of their tables. Each is a record with its page and its box. [PDF sources](../../pdf.md) lists the columns, and says how they are put together and what is refused.

### Syntax

```python signature
rsp.pdf(path, *, mode, ocr, field_bboxes=True, units="points", header_row=None, header_rows=None, columns=None, repeated_columns=None, wrapped_columns=None, leave_out=None, pages=None, table_index=None, crop=None, within_bbox=None, outside_bbox=None, vertical_strategy=None, horizontal_strategy=None, explicit_vertical_lines=None, explicit_horizontal_lines=None, continuation=None, stop_at=None, labels=None, starts_at=None, snap_tolerance=None, join_tolerance=None, intersection_tolerance=None, edge_min_length=None, date_format=None, timestamp_format=None, timezone=None, number_format=None)
```

### Arguments

- **`path`** *(required)*: Path to a PDF file, or a list of paths read as one source. The column `file` tells their records apart. See [Several files](../../pdf.md#several-files).
- **`mode`** *(required)*: What each record is: `"words"`, `"lines"`, `"blocks"`, `"table"` for the rows of [tables](../../pdf.md#tables), or `"document"` for the [labels](../../pdf.md#documents-with-labels) of a whole file. A line goes across all columns of text on the page.
- **`ocr`** *(required)*: `"never"`, which reads only the text that the file itself has. Text in scanned pages is not recognized yet.
- **`field_bboxes`** *(optional, default `True`)*: Whether [evidence](../classes/run-result.md#evidence) has `field_locations`, which says where on the page each field comes from. `False` takes less memory.
- **`units`** *(optional, default `"points"`)*: `"points"` gives places in points from the top left of the visible page, with 2 decimal places. `"normalized"` gives them as parts of its width and height, from 0 to 1, with 6. See [Places on a page](../../pdf.md#places-on-a-page).

These are for `mode="document"`, and for labels that the [rows of a table](../../pdf.md#labels-on-the-rows-of-a-table) have. [PDF sources](../../pdf.md#documents-with-labels) explains them:

- **`labels`** *(optional)*: Where the value of a label is, when it is not to the right: `{"Bill to": "below"}`, or a dict with `direction`, `text`, `regex`, `box`, `lines`, `stop_at`, `value_regex` and `take`.
- **`starts_at`** *(optional)*: The label that has another value for each document of a file. Without it, each file is one document.

On the rows of a table a label repeats, so adding it up is refused with `GRAIN_VIOLATION`.

`pages`, `crop`, `within_bbox`, `outside_bbox` and the formats are for documents and tables. All others are only for `mode="table"`, and [PDF sources](../../pdf.md#tables) explains them:

- **`header_row`**, **`header_rows`**, **`columns`** *(optional)*: Where the column names are, or the names themselves: a list of them from the left, or `{"item": "Item code"}` where the table has another name than the recipe. A heading over several columns gives names such as `Price / Unit`.
- **`repeated_columns`** *(optional)*: The columns in which every row that a merged cell covers has its value. In others only the first row has it. Without lines, an empty cell has the last value above it.
- **`wrapped_columns`** *(optional)*: The columns whose text can go on over several lines of a row, for tables without lines between the rows, or cut by a page break.
- **`leave_out`** *(optional)*: Rows that are not records, such as subtotals, as for `csv`.
- **`continuation`** *(optional, default `"none"`)*: Whether the first table of a page goes on with the last one of the page before: `"repeated_header"` when both have the same names, or `"same_columns"` when the columns are at the same places, also without names. See [Tables over several pages](../../pdf.md#tables-over-several-pages).
- **`stop_at`** *(optional)*: The row where a table ends, written as in `leave_out`. It and what is below it are not read.
- **`pages`**, **`table_index`**, **`crop`**, **`within_bbox`**, **`outside_bbox`** *(optional)*: Which pages, tables or parts of a page are read.
- **`vertical_strategy`**, **`horizontal_strategy`** *(optional)*: What divides the columns and the rows: `"lines"`, `"lines_strict"`, `"text"` for the space between texts, or `"explicit"` for the places in **`explicit_vertical_lines`** and **`explicit_horizontal_lines`**. See [Tables without lines](../../pdf.md#tables-without-lines).
- **`snap_tolerance`**, **`join_tolerance`**, **`intersection_tolerance`**, **`edge_min_length`** *(optional)*: What counts as a line of a table. Lengths are `int`, `Decimal` or text, and never `float`.
- **`date_format`**, **`timestamp_format`**, **`timezone`**, **`number_format`** *(optional)*: How values are written, as for `csv`.

A scan that was made searchable holds its words as invisible text. That is left out, so such a file gives no records and **no error**.

### Example

With the file [pdf_words.pdf](../../../tests/fixtures/pdf_words.pdf):

```python
import iresiphi as rsp


class Word(rsp.Record, identity=["page", "word_id"]):
    page = rsp.integer()
    word_id = rsp.integer()
    text = rsp.text()
    x0 = rsp.decimal()


words = rsp.source("words", Word)
found = rsp.output("found", one_row_per=words,
                   columns={"page": words.page, "text": words.text, "x0": words.x0})
with rsp.run(rsp.recipe("words", found),
             {"words": rsp.pdf("pdf_words.pdf", mode="words", ocr="never")},
             rsp.policy(evidence="full")) as result:
    for row in result.rows("found"):
        print(row["page"], row["text"], row["x0"])
    print(result.evidence()[0]["field_locations"]["text"])
```

```text
1 Invoice 72.00
1 INV-7 113.35
1 Freight 72.00
1 12.50 112.68
2 Freight 72.00
2 1.10 112.68
2 café 300.00
[{'bbox': ['72.00', '63.38', '110.02', '74.48'], 'origin': 'native', 'page': 1}]
```

The file [pdf_tables.pdf](../../../tests/fixtures/pdf_tables.pdf) has a table on each page, in which `Price` is a heading over `Unit` and `Total`, and one cell with an order covers two rows:

```python
class Line(rsp.Record, identity=["page", "table", "row"]):
    page = rsp.integer()
    table = rsp.integer()
    row = rsp.integer()
    order = rsp.text("Order")
    total = rsp.decimal("Price / Total")


lines = rsp.source("lines", Line)
found = rsp.output("found", one_row_per=lines,
                   columns={"page": lines.page, "order": lines.order, "total": lines.total})
binding = rsp.pdf("pdf_tables.pdf", mode="table", ocr="never", header_rows=2,
                  repeated_columns=["Order"], leave_out={"Order": {"starts_with": "Subtotal"}})
with rsp.run(rsp.recipe("lines", found), {"lines": binding}, rsp.policy(evidence="full")) as result:
    for row in result.rows("found"):
        print(row["page"], row["order"], row["total"])
    print(result.evidence()[1]["source"]["location"])
```

```text
1 A1 10.00
1 A1 5.00
2 A1 10.00
2 A1 5.00
page:1 table:1 row:4
```

The table in [pdf_text_tables.pdf](../../../tests/fixtures/pdf_text_tables.pdf) has no lines. It is found by the names of its columns:

```python
class Item(rsp.Record, identity=["page", "table", "row"]):
    page = rsp.integer()
    table = rsp.integer()
    row = rsp.integer()
    description = rsp.text("Description")
    amount = rsp.decimal("Amount")


items = rsp.source("items", Item)
found = rsp.output("found", one_row_per=items,
                   columns={"description": items.description, "amount": items.amount})
binding = rsp.pdf("pdf_text_tables.pdf", mode="table", ocr="never", vertical_strategy="text",
                  horizontal_strategy="text", wrapped_columns=["Description"],
                  leave_out={"Description": ""}, number_format={"thousands": ","})
with rsp.run(rsp.recipe("items", found), {"items": binding}) as result:
    for row in result.rows("found"):
        print(row["description"], row["amount"])
    print(result.manifest["sources"]["items"]["left_out"])
```

```text
Hex bolt M8 zinc plated 1250.50
Washer 3.00
Wall anchor 10.00
1
```

The table in [pdf_long_tables.pdf](../../../tests/fixtures/pdf_long_tables.pdf) goes over three pages. The last one does not have the names, and a page break goes through a row:

```python
class Part(rsp.Record, identity=["page", "table", "row"]):
    page = rsp.integer()
    table = rsp.integer()
    row = rsp.integer()
    order = rsp.text("Order")
    item = rsp.text("Item")
    amount = rsp.decimal("Amount")


parts = rsp.source("parts", Part)
found = rsp.output("found", one_row_per=parts,
                   columns={"order": parts.order, "item": parts.item, "amount": parts.amount})
binding = rsp.pdf("pdf_long_tables.pdf", mode="table", ocr="never", continuation="same_columns",
                  repeated_columns=["Order"], wrapped_columns=["Item"], stop_at={"Order": "Total"},
                  leave_out={"Order": {"starts_with": "Carried"}}, number_format={"thousands": ","})
with rsp.run(rsp.recipe("parts", found), {"parts": binding}, rsp.policy(evidence="full")) as result:
    for row in result.rows("found"):
        print(row["order"], row["item"], row["amount"])
    print([place["page"] for place in result.evidence()[1]["field_locations"]["item"]])
```

```text
A1 Hex bolt M8 4.00
A1 Threaded rod zinc plated 1250.50
A1 Washer 3.00
B2 Wall anchor 10.00
B2 Drill 20.00
[1, 2]
```

The file [pdf_documents.pdf](../../../tests/fixtures/pdf_documents.pdf) has two invoices, and the first one goes over two pages. Each line of their tables finds the labels of its invoice:

```python
class Invoice(rsp.Record, identity=["file", "page"]):
    file = rsp.integer()
    page = rsp.integer()
    last_page = rsp.integer()
    number = rsp.text("Invoice number")
    date = rsp.date("Invoice date")
    buyer = rsp.text("Bill to")


class Detail(rsp.Record, identity=["file", "page", "table", "row"]):
    file = rsp.integer()
    page = rsp.integer()
    table = rsp.integer()
    row = rsp.integer()
    item = rsp.text("Item")
    amount = rsp.decimal("Amount")


details = rsp.source("details", Detail)
invoices = rsp.source("invoices", Invoice)
invoice = details.lookup(invoices, on={"file": details.file},
                         when=rsp.in_range(details.page, invoices.page, invoices.last_page,
                                           bounds="inclusive"))
found = rsp.output("found", one_row_per=details,
                   columns={"number": invoice.number, "date": invoice.date, "buyer": invoice.buyer,
                            "item": details.item, "amount": details.amount})
file = "pdf_documents.pdf"
bindings = {
    "details": rsp.pdf(file, mode="table", ocr="never", number_format={"thousands": ","}),
    "invoices": rsp.pdf(file, mode="document", ocr="never", labels={"Bill to": "below"},
                        starts_at="Invoice number", date_format="DD/MM/YYYY"),
}
with rsp.run(rsp.recipe("invoices", found), bindings) as result:
    for row in result.rows("found"):
        print(row["number"], row["date"], row["buyer"], row["item"], row["amount"])
```

```text
INV-7 2026-12-31 Jane Citizen Hex bolt 1250.50
INV-7 2026-12-31 Jane Citizen Washer 3.00
INV-8 2027-01-01 Hilltop Stores Wall anchor 10.00
```

The rows of the table can have the labels themselves, so a recipe that reads the same lines from CSV or JSON needs no change for a PDF. The file [pdf_invoices.pdf](../../../tests/fixtures/pdf_invoices.pdf) has two invoices, and the table of the first goes over two pages:

```python
class Line(rsp.Record, identity=["invoice", "line"]):
    invoice = rsp.text()
    line = rsp.integer()
    item = rsp.text()
    amount = rsp.decimal()


lines = rsp.source("lines", Line, array="/lines", header={"invoice": "/invoice"})
found = rsp.output("found", one_row_per=lines,
                   columns={"invoice": lines.invoice, "item": lines.item, "amount": lines.amount})
binding = rsp.pdf("pdf_invoices.pdf", mode="table", ocr="never", continuation="repeated_header",
                  labels={"invoice": {"text": "Invoice number"}}, starts_at="invoice",
                  columns={"line": "No.", "item": "Item code", "amount": "Line total"},
                  number_format={"thousands": ","})
with rsp.run(rsp.recipe("lines", found), {"lines": binding}) as result:
    for row in result.rows("found"):
        print(row["invoice"], row["item"], row["amount"])
```

```text
INV-7 BOLT 1250.00
INV-7 WASHER 5.50
INV-7 GLUE 3.00
INV-8 BOLT 26.00
INV-8 WASHER 4.00
```

---

## Experimental sources: `parquet`, `arrow`, `arrow_table`, `postgres` and `snowflake`

These bindings are exported at the top level of `iresiphi` as experimental paths: release wheel checks do not run them because they need PyArrow or a live server. See the [support matrix](../../support.md#sources) and [preview guide](../../preview.md#parquet-and-arrow-sources) for their memory and access limits.

### Syntax

```python
iresiphi.parquet(path, *, date_format=None, timestamp_format=None, timezone=None, number_format=None)
iresiphi.arrow(path, *, date_format=None, timestamp_format=None, timezone=None, number_format=None)
iresiphi.arrow_table(table, *, directory=None, date_format=None, timestamp_format=None,
                     timezone=None, number_format=None)  # context manager
iresiphi.postgres(socket, *, database, user, table, schema="public", timezone=None,
                  sslmode=None, password_env=None)
iresiphi.snowflake(config, *, profile, database, table, schema="PUBLIC")
```

- **`parquet(path, *, date_format=None, timestamp_format=None, timezone=None, number_format=None)`** and **`arrow(path, *, date_format=None, timestamp_format=None, timezone=None, number_format=None)`**: Read Parquet or Arrow IPC files/streams using flat column projections matched by name. `path` accepts one path or a sequence of paths (including cloud object URIs). `date_format`, `timestamp_format`, and `number_format` apply to fields stored as text; `timezone` is required for timestamp columns stored without one. Nested values and floating-point columns cannot be projected.

  ```python
  files = {
      "sales": rsp.parquet("sales.parquet", timezone="UTC"),
      "events": rsp.arrow("events.arrow", timestamp_format="YYYY-MM-DD HH:mm:ss", timezone="UTC"),
  }
  ```

- **`arrow_table(table, *, directory=None, date_format=None, timestamp_format=None, timezone=None, number_format=None)`**: Context manager accepting a PyArrow `Table`, a Polars `DataFrame`, or a pandas `DataFrame` (requires `pyarrow` installed). Writes a temporary Arrow IPC snapshot under `directory` (which must be inside `allowed_read_roots` when using an explicit policy) and removes it on exit. Supports the same `date_format`, `timestamp_format`, `timezone`, and `number_format` options as `arrow()`:

  ```python
  with rsp.arrow_table(frame, timezone="UTC") as source:
      with rsp.run(recipe, {"items": source}) as result:
          rows = list(result.rows("out"))
  ```

- **`postgres(socket, *, database, user, table, schema="public", timezone=None, sslmode=None, password_env=None)`**: Reads one PostgreSQL table or view. `socket` is a `postgresql://` URI for TCP, or on Linux the path of a Unix socket. `database`, `user`, and `table` are required; `schema` defaults to `"public"`; `timezone` interprets offset-free `TIMESTAMP` columns; `sslmode` is `"verify-full"` (TCP default), `"verify-ca"`, `"require"`, or `"disable"` (Unix socket default); `password_env` names the environment variable holding the password (URIs must not embed passwords). TCP connections require an `allowed_database_targets` entry in the policy.

  ```python
  items = rsp.postgres(
      "postgresql://db.example.com:5432",
      database="analytics", user="reader", schema="public", table="items",
      timezone="UTC", sslmode="verify-full", password_env="PG_READER_PASSWORD",
  )
  ```

- **`snowflake(config, *, profile, database, table, schema="PUBLIC")`**: Reads one Snowflake table through a named `profile` in a Snowflake CLI TOML file (`config`). `database` and `table` are required; `schema` defaults to `"PUBLIC"`. The TOML file and any key or token file it names must be under an allowed read root. See [Snowflake sources](../../snowflake.md). The PyPI wheels have no Snowflake connector.

  ```python
  txns = rsp.snowflake(
      "/home/user/.snowflake/config.toml",
      profile="analytics", database="FINANCE", schema="PUBLIC", table="TRANSACTIONS",
  )
  ```

---

## `binding`

Bind a single declared [`source`](sources-and-schema.md#source) ID to a local file or database table at runtime.

### Syntax

```python
iresiphi.build.binding(
    path: str | os.PathLike | list[str | os.PathLike],
    adapter: str,
    **settings,
) -> dict
```

### Arguments

- **`path`** *(required)*: Path to the local file or SQLite database, or a list of files to [read as one source](#several-files-as-one-source). Each must be absolute, and inside `policy["allowed_read_roots"]` when the policy has roots. For [JSON held in memory](#json-held-in-memory), use `iresiphi.json`.
- **`adapter`** *(required)*: One of the five release-supported adapters (`"json"`, `"ndjson"`, `"csv"`, `"xlsx"`, `"sqlite"`), or an experimental one (`"pdf"`, `"parquet"`, `"arrow"`, `"postgres"`, `"snowflake"`). An unknown adapter is refused with `UNSUPPORTED_ADAPTER` before anything is checked or run.
- **`**settings`** *(optional, adapter-specific)*: Explicit dialect and source settings. Unknown or misspelled settings fail immediately with `INVALID_BINDING` rather than silently falling back.

### Supported Adapters & Settings

| Adapter | Required Settings | Optional Settings | Notes |
| --- | --- | --- | --- |
| `"json"` | *(none)* | `allow_absent_fields` (`list[str]`, nullable fields that this delivery may lack), `date_format`, `timestamp_format`, `timezone`, `number_format` ([below](#dates-and-numbers)), `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | Rejects duplicate JSON keys (`DUPLICATE_JSON_KEY`). Use `array="/..."` on [`source`](sources-and-schema.md#source) for nested arrays and `header=True` on [`field`](sources-and-schema.md#field) for header fields. A UTF-8 byte order mark at the start of a file is left out, and is still part of its fingerprint. |
| `"ndjson"` | *(none)* | `allow_absent_fields` (`list[str]`), `date_format`, `timestamp_format`, `timezone`, `number_format`, `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | One JSON value on each line, and each line is a row. Give the source no `array` or `header`; `nested` starts from `""`. Blank lines may only end the file, and a value may not be split over lines (`INVALID_JSON`, with the line). Evidence locates a record as `line:2`. A UTF-8 byte order mark may start the file, as in `"json"`, but not another line. |
| `"csv"` | *(none)* | `header_row` (`int`, the line of the column names, default 1), `encoding` (`str`, default UTF-8), `leave_out` ([below](#rows-that-are-not-records)), `delimiter` (`str`, e.g. `","`, `"\t"`), `quote` (`str`), `null_tokens` (`list[str]`, e.g. `["NULL", "\\N"]`; default `["\\N"]`), `date_format`, `timestamp_format`, `timezone`, `number_format`, `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | Header names must match declared `field(path=...)`. An empty cell is null, except in a text field, where it is empty text unless `null_tokens` contains `""`. Any other data cell that starts with two backslashes loses one, so `\\server` reads as `\server`. |
| `"xlsx"` | `sheet` (`str`, exact worksheet name, or `int`, 1-based position among the worksheets) or `range` (`str`, exact name of a named range or Excel table), or both; `header_row` (`int`, 1-based row of the column headers, counted from the top of the `range` if there is one) | `decimal_quantization` (`{field: {"scale": 0..38, "rounding": ...}}`), `excel_dates` (`list[str]` of date/timestamp field names; a timestamp is rounded to the millisecond), `leave_out`, `date_format`, `timestamp_format`, `timezone`, `number_format` (for text cells or offset-free timestamps), `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | Formulas are **never** evaluated; formula cells require an unambiguous stored cached value (`FORMULA_CACHE_MISSING` / `FORMULA_CACHE_UNCERTAIN`). Error cells fail with `XLSX_CELL_ERROR`. A field that would read a merged cell other than the top-left one fails with `XLSX_MERGED_CELL`. |
| `"sqlite"` | `table` (`str`, ordinary rowid table name) | `timezone` (for offset-free timestamp text) | Views, virtual tables, and `WITHOUT ROWID` tables are rejected (`INVALID_BINDING`). Multiple sources pointing to the same SQLite file share one immutable read snapshot. A database with an unfinished write in its rollback journal is refused (`INVALID_SQLITE`); see [SQLite sources](../../sqlite.md#binding-a-table). |
| `"pdf"` *(experimental)* | `mode` (`"words"`, `"lines"`, `"blocks"` or `"table"`), `ocr` (`"never"`) | `field_bboxes` (`bool`, default `true`), `units` (`"points"`, the default, or `"normalized"`), and [those of tables](../../pdf.md#tables) | See [`pdf`](#pdf). |
| `"parquet"` *(experimental)* | *(none)* | `date_format`, `timestamp_format`, `timezone`, `number_format`, `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | Parquet file(s) with flat column projection. Local columnar reads hold the encoded file once; record fallback copies it once more while decoding. See [support matrix](../../support.md#parquet-and-arrow-limits). |
| `"arrow"` *(experimental)* | *(none)* | `date_format`, `timestamp_format`, `timezone`, `number_format`, `prefix` (`bool`) or `storage` (`{"prefix": bool}`) for cloud URIs | Arrow IPC file(s) or streams with flat column projection. Also used by `arrow_table(...)`. |
| `"postgres"` *(experimental)* | `database`, `user`, `table` | `schema` (default `"public"`), `host`, `port`, `timezone`, `sslmode`, `sslrootcert`, `sslcert`, `sslkey`, `auth_mode`, `service`, `service_file`, `password_env`, `password_file`, `pgpass_file`, `aws_region`, `tenant_id`, `client_id`, `client_secret_env`, `token_env`, `token_file` | `path` is a `postgresql://` URI, or a Unix socket on Linux. See the [support matrix](../../support.md#postgresql-limits). |
| `"snowflake"` *(experimental)* | `profile`, `database`, `schema`, `table` | `timezone` | `path` is a Snowflake CLI TOML file whose profile uses key-pair or OAuth authentication. `rsp.snowflake()` exposes the required settings plus `schema`; raw `build.binding` also accepts `timezone`. The profile holds the authentication settings. A direct Rust build needs `--features snowflake`. See [Snowflake sources](../../snowflake.md). |

### Several files as one source

`path` may be a list of files with the same kind of records, such as one for each month:

```python
rsp.csv(sorted(Path("sales").glob("*.csv")), date_format="DD/MM/YYYY")
```

- The records are read in the order of the list. `glob` gives files in any order, so sort them.
- Every setting applies to every file. Each file has its own header, and its columns may be in another order or have more besides.
- Identities and unique keys are checked over all the files together, so a record that is in two of them is refused with `DUPLICATE_IDENTITY`.
- A file is named once. The same content under two names is not noticed, unless the identities repeat.
- The sources of a nested JSON file take the same list.
- `limits.file_bytes` applies to each file. The other limits count all of them.
- A list of one file is the same as that file.

Evidence, errors and the manifest name a file by its place in the list, counted from 1, and not by its path. Keep the list with the results to know which file is which. The location of a record is `file:2 record:5`, and an error says `file 2, record 5`. The manifest's `sources` entry has `files`, with the `fingerprint`, `bytes_read` and `rows` of each. The fingerprint in a record's evidence is that of its own file. The `fingerprint` of the source is the SHA-256 of theirs, written one after another.

### JSON held in memory

`iresiphi.json` reads a response of an API without a file in between:

```python
rsp.json(response.read())                             # bytes: read exactly as received
rsp.json(response.json())                             # what json.loads returns
rsp.json([fetch(f"weeks/{week}") for week in weeks])  # several documents as one source
```

- Fetching stays with you. `iresiphi` makes no HTTP request.
- A `str` is always a path. Pass JSON text as `text.encode()`.
- **A list always means several inputs**, each a path, bytes or a parsed value, in the order given. A parsed document that is itself a list is one input, so wrap it: `rsp.json([response.json()])`. When a source's `array` does not fit an item of a list that was not wrapped, the error says so.
- **Pass bytes when exact digits matter.** `json.loads` turns `1.10` into the float `1.1`, so the last digit is lost before `iresiphi` sees it. A finite `float` is read by its shortest decimal form. A `Decimal`, which `json.loads(text, parse_float=Decimal)` gives, is read exactly.
- NaN, infinity and values that JSON cannot hold, such as a `datetime`, are refused with `INVALID_BINDING`. The error comes when the binding is used, so that it can name the source.
- The input is copied when it is bound. Changing the object or the `bytearray` later does not change a run.
- `limits.file_bytes` and `limits.input_bytes` count it as they count a file. It needs no entry in `allowed_read_roots`, and the policy still decides on every path in the same run.
- Evidence and errors name a document by its place in the list, as they do a file. Its fingerprint is the SHA-256 of the bytes, or of the JSON that a parsed value was written as.
- The recipe does not change, so neither does its hash.
- Only `json` does this. Write CSV, NDJSON and Excel contents to a file.

### JSON fields that a delivery leaves out

A nullable field that no record of a JSON or NDJSON source has stops the run with `INVALID_PROJECTION`, because a renamed key would otherwise read as null everywhere. One record in any file of the source is enough, and an explicit `null` anywhere on the path counts. A source without records passes.

When a delivery leaves a field out on purpose, name it on the binding: `rsp.json(path, allow_absent_fields="discount")`, or a list of names. Each must be a different nullable field of the source, or the binding is refused with `INVALID_BINDING`. The list belongs to the delivery, so the recipe and its hash stay the same.

### CSV text above the header, and other encodings

`header_row` is the line of the file that holds the column names, counted from 1 as a text editor does. Nothing above it is read, so a title may hold anything. A record's evidence counts on from there: with `header_row=4`, the first record is `record:5`.

`encoding` is a name from the [WHATWG list](https://encoding.spec.whatwg.org/#names-and-labels), such as `"windows-1252"`, `"iso-8859-15"`, `"shift_jis"` or `"utf-16"`. The file is refused when it holds bytes that the encoding has no character for, or starts with the byte order mark of another one. `"utf-16"` needs that mark; without it, use `"utf-16le"` or `"utf-16be"`. Many wrong encodings still give readable text with the wrong accents, so check a few names after you declare one. The text may take up to `limits.file_bytes` once it is UTF-8.

CSV counts a blank line outside quotes as one empty field, also at the end of the file. Unless `leave_out` skips it, it adds a record in a file with one column and fails the width check in a wider one. The line ending of the last record adds nothing. CSV booleans are lowercase `true` or `false`. NDJSON ignores blank lines at the end and refuses them before or between records.

### Rows that are not records

`leave_out` names the rows of a CSV file or a sheet to leave out, by what one column holds:

| Write | Leaves out rows where `Invoice` |
| --- | --- |
| `{"Invoice": "Total"}` | is `Total` |
| `{"Invoice": ["Total", "Subtotal"]}` | is either |
| `{"Invoice": ""}` | is blank. A blank line is blank in every column. |
| `{"Invoice": {"starts_with": "Printed on"}}` | starts with `Printed on` |
| `{"Invoice": {"equals": ["Total", ""], "starts_with": "Printed on"}}` | is any of these |

- The column has the name that the file gives it, which need not be a field of the recipe.
- With more than one column, a row is left out when any of them matches.
- A cell is compared exactly as written, capitals and spaces included. In a sheet, only a text or blank cell can match, and never one with a formula.
- A left-out row may have fewer cells than the header, as a printed footer does. Any other such row is refused.

The manifest's `sources` entry counts them as `left_out`, apart from `rows`. Check that count: a rule that matches nothing gives 0, and is not an error.

### Dates and numbers

A date is read as `2026-12-31` and a number as `-1234.50`. `date_format` and `number_format` say that a file writes them another way. Each value must then be written that way, or the run stops and names the record and field. Nothing is guessed from the data.

`date_format` is a pattern with one year, one month and one day:

| Write | For |
| --- | --- |
| `YYYY`, `YY` | `2026`, or `26`, which is always 2026 and never 1926 |
| `MM`, `M`, `MMM`, `MMMM` | `02`; `2` or `02`; `Feb`; `February`. Names are English, in capitals or not. |
| `DD`, `D` | `05`; `5` or `05` |
| `HH`, `H` | An hour from 0 to 23, with two digits or with one or two |
| `hh`, `h`, with `A` | An hour from 1 to 12, with `AM` or `PM` |
| `mm`, `ss`, `S` | Minutes, seconds and the digits of a fraction of a second |
| `Z` | `Z`, or an offset such as `+10:00` |
| `T`, spaces and punctuation | Themselves |

So `YYYY-MM-DDTHH:mm:ssZ` reads `2026-12-31T23:30:00+10:00` as 31 December 2026. The time must make sense, and is then left out. The date is the one written, whatever the offset says.

`number_format` holds any of these rules:

| Rule | Value | Reads |
| --- | --- | --- |
| `thousands` | `","`, `"."`, `" "` or `"'"` | `1,234,567`, and `1234567` too. `1,23` is refused. |
| `decimal` | `"."`, the default, or `","` | `1234,50` |
| `symbol` | Text without digits, signs or brackets | `$10`, `10 $` and `10`. It is ignored, so it says nothing about the currency. |
| `percent` | `"fraction"` | A trailing percent sign scales `12.5%` to `0.125`. An unmarked `0.05` stays `0.05`. |
| `negative` | `"minus"`, the default, `"brackets"` or `"trailing_minus"` | `(10)` or `10-`. A minus in front is always read. |

Use `percent` for decimal fields, by itself or with separator and sign rules. Existing bindings that
declare `symbol: "%"` still read `12.5%` as `12.5`. Excel numeric cells that display
12.5% already store 0.125, which the binding reads with its declared quantization.

A format applies to every date field, every timestamp field, or every decimal and integer field. `timestamp_format` uses the same pattern tokens as `date_format` for timestamp text (preserving time and offset), and `timezone` supplies an IANA zone name (such as `"UTC"` or `"Australia/Sydney"`) or fixed offset (`"+10:00"`) for offset-free timestamps or Excel timestamp serials. Name the fields in a dictionary to give each its own rule, and those not named are read the usual way:

```python
rsp.csv(
    "orders.csv",
    date_format={"sold": "DD/MM/YYYY", "paid": "MM/DD/YYYY"},
    timestamp_format={"logged_at": "YYYY-MM-DD HH:mm:ss"},
    timezone={"logged_at": "Australia/Sydney"},
    number_format={"amount": {"decimal": ",", "thousands": "."}},
)
```

In JSON, `number_format` is for numbers held as text, and a JSON number is read as it is. Database bindings (`sqlite`, `postgres`, `snowflake`) do not accept `date_format` or `number_format`; they accept `timezone` for offset-free timestamps.

The manifest's `sources` entry records the format of each field under `formats`, with every setting of a CSV binding and the `leave_out` of a sheet. [`explain`](../classes/recipe.md) shows the same before a run, and the evidence keeps the text the file held.

### Returns

`{"path": path, "adapter": adapter, "settings": settings}`.

### Example

```python
from pathlib import Path
from iresiphi import build as b

root = Path("/data/reconciliation")
bindings = {
    "a": b.binding(root / "supplier_a.json", "json"),
    "rates": b.binding(root / "rates.csv", "csv", delimiter=",", null_tokens=["NULL", "\\N"]),
    "enrichment": b.binding(root / "enrichment.xlsx", "xlsx", sheet="Review", header_row=1),
    "orders": b.binding(root / "sales.sqlite", "sqlite", table="orders"),
}
```

### See Also

- [`policy`](#policy) · [`source`](sources-and-schema.md#source) · [SQLite sources](../../sqlite.md)

---

## `policy`

Declare runtime security boundaries (allowed read/output roots), memory and size budgets, execution placement, key-transfer permission, diagnostic value redaction, and per-line evidence detail.

### Syntax

```python
iresiphi.build.policy(
    read_roots: str | os.PathLike | Sequence[str | os.PathLike] | None = None,
    output_roots: str | os.PathLike | Sequence[str | os.PathLike] = (),
    limits: Mapping[str, int] | None = None,
    diagnostic_values: bool = False,
    placement: str | None = None,
    transfers: str | None = None,
    evidence: str | None = None,
    *,
    allowed_read_uris: Sequence[str] | None = None,
    allowed_output_uris: Sequence[str] | None = None,
    allowed_database_targets: Sequence[str] | None = None,
) -> dict
```

`iresiphi.policy` is the same function.

### Arguments

- **`read_roots`** *(optional)*: One path, or a sequence of them, that source bindings are permitted to read from. Each is an absolute path to a directory or to one file. Without `read_roots` and `output_roots`, a run may read the files its bindings name and write to its `destination`, and nothing else. Accessing any path outside `read_roots` fails with `POLICY_DENIED`.
- **`output_roots`** *(optional, default `()`)*: One directory path, or a sequence of them, where bundle runs (`destination=...`) and [`cleanup_staging`](../functions/README.md#cleanup_staging) are permitted to write. It needs `read_roots`.
- **`limits`** *(optional, default `None`)*: Dictionary overriding any subset of the resource and timeout limits (see table below). Exceeding a limit fails with `RESOURCE_LIMIT` rather than truncating results.
- **`diagnostic_values`** *(optional, default `False`)*: When `False`, diagnostic records never include raw source data values. Set `True` to opt in to populating `record["values"]` on diagnostics. An error that has them prints the first three on a `Found:` line.
- **`placement`** *(optional, default `None`, effective `"local"`)*: Where eligible operations may run (never changes recipe meaning):
  - `"local"` *(default)*: every operation runs in the local Rust executor.
  - `"prefer_source"`: pushes eligible operations (PostgreSQL `eligibility` filters; also planned for Snowflake) to the source when supported, otherwise runs locally.
  - `"require_source"`: eligibility on a capable source must run at the source, or planning fails (`PLACEMENT_INFEASIBLE`).
- **`transfers`** *(optional, default `None`, effective `"none"`)*: Whether lookup keys may be sent to a lookup target's source to reduce transferred rows:
  - `"none"` *(default)*: nothing moves between sources.
  - `"keys"`: allows sending delivered lookup key values to a capable PostgreSQL target up to `limits["transfer_keys"]`.
- **`evidence`** *(optional, default `None`, effective `"problems"`)*: Controls per-line evidence retention (never changes output rows, counts, totals, or diagnostics):
  - `"problems"` *(default)*: records primary, candidate, and detail evidence for lines whose `_status != "matched"` and for resolved lines matched through agreeing duplicate candidates.
  - `"full"`: records full evidence (including candidate snapshots) for every selected line.
  - `"full_compact"`: records evidence for every selected line while referencing primary lookup candidates without repeating full snapshots.
- **`allowed_read_uris`** *(keyword-only, optional)*: Sequence of cloud URI prefixes (such as `"s3://bucket/prefix/"`, `"gs://..."`, `"az://..."`, `"abfss://..."`) that remote file bindings may read.
- **`allowed_output_uris`** *(keyword-only, optional)*: Sequence of allowed remote output URI prefixes (reserved; bundle delivery currently writes local directories only).
- **`allowed_database_targets`** *(keyword-only, optional)*: Sequence of authorized database target endpoints required for TCP PostgreSQL bindings.

### Resource Limits (`limits`)

When limits are omitted, the byte budget is one quarter of available memory, with a 16 MiB minimum and a 256 MiB fallback when memory cannot be measured. Iresiphi samples available memory on the first policy in each process. On Linux it also checks cgroup v2 memory limits. The row budget starts at 1 million and grows by 1 million for each full 128 MiB above 256 MiB. Explicit values override the corresponding defaults.

| Key | Default | Description |
| --- | --- | --- |
| `engine_bytes` | Byte budget | Overall engine memory budget. |
| `file_bytes` | Byte budget | Maximum encoded size of a single input file. |
| `input_bytes` | Byte budget | Aggregate input bytes across all bindings in a run. |
| `xlsx_bytes` | `268_435_456` (256 MiB) | Maximum decompressed bytes across XLSX archive parts. |
| `worksheet_cells` | `10_000_000` | Maximum cell count / declared range cells per XLSX worksheet. |
| `field_bytes` | `1_048_576` (1 MiB) | Maximum byte length of a single decoded field value. |
| `json_depth` | `64` | Maximum nesting depth in JSON inputs. |
| `anchor_rows` | Row budget | Maximum anchor rows (or population members) per output. |
| `component_rows` | 10 × the row budget | Maximum one-to-many detail / component rows. |
| `lookup_rows` | Row budget | Maximum rows per lookup target source. |
| `candidate_pairs` | 10 × the row budget | Maximum lookup candidate pairs evaluated. |
| `output_bytes` | Twice the byte budget | Maximum serialized output bytes written. |
| `retained_bytes` | Byte budget | Maximum memory for all sources of a run together, with the rows of outputs that later outputs read, and for the results of an in-memory `RunResult`. Its evidence counts at about the memory it takes, often ten times its serialized size; a run with a `destination` keeps none. |
| `batch_rows` | `8_192` | Per-batch row limit for [`RunResult.batch`](../classes/run-result.md#batch) (clamped to `1..=MAX_BATCH_ROWS`). |
| `batch_bytes` | `16_777_216` (16 MiB) | Per-batch decoded byte budget for Python batch copies. |
| `transfer_keys` | `10_000` | Maximum distinct key values sent in one key transfer (`transfers="keys"`). |
| `connect_timeout_secs` | `15` (optional) | Connection timeout in seconds for remote database and cloud adapters (minimum 1). |
| `statement_timeout_secs` | `60` (optional) | Statement or request timeout in seconds for remote database and cloud adapters (minimum 1). |
| `pdf_pages` | `100_000` (optional) | Maximum pages of one PDF file. |
| `pdf_stream_bytes` | `268_435_456` (256 MiB, optional) | Maximum bytes that the tables of one PDF file unpack to, and by itself that each page takes to draw. See [PDF sources](../../pdf.md#limits). |
| `pdf_tokens` | `250_000` (optional) | Maximum bytes of text that one page of a PDF shows, and by itself the crossings and cells of its table lines. |

### Returns

A runtime policy `dict`.

### Usage Notes

- Policy never alters semantic results (output values, totals, or recipe hash); it only governs security boundaries, operational budgets, execution placement, and diagnostic/evidence verbosity.
- All sources of a run are held in memory. When they take more than `limits["retained_bytes"]`, the run stops with `RESOURCE_LIMIT`; raise the limit for larger sources.

### When naming a file gives access

With all five access lists absent, a local binding grants access to its file and
a destination grants access to its parent. Supplying any list disables both
defaults. An empty list grants nothing. Remote access always needs an explicit
entry. Choose the table format with `rsp.run(..., bundle_format="parquet")`.
A policy containing `output_format` fails with `INVALID_POLICY`, even for null.

| Python policy | Local access |
| --- | --- |
| `rsp.policy()` | Named inputs and destination |
| `rsp.policy(read_roots=[])` | None |
| `rsp.policy(read_roots="/in", output_roots=[])` | Read under /in only |
| `rsp.policy(allowed_read_uris=[])` | None |
| `rsp.policy(allowed_output_uris=[])` | None |
| `rsp.policy(allowed_database_targets=[])` | None |
| `rsp.policy([], "/out", allowed_read_uris=["s3://example/in/"])` | Write under /out, with remote reads under the named prefix |

### Example

```python
from pathlib import Path
from iresiphi import build as b

data_dir = Path("/data/inputs")
out_dir = Path("/data/outputs")

policy = b.policy(
    read_roots=[data_dir],
    output_roots=[out_dir],
    limits={"anchor_rows": 2_000_000, "batch_rows": 1000},
    diagnostic_values=False,
    placement="prefer_source",
    transfers="keys",
    evidence="problems",
)
```

### See Also

- [`binding`](#binding) · [`ExecutionContext.run`](../classes/execution-context.md#run) · [`cleanup_staging`](../functions/README.md#cleanup_staging) · [`RunResult.batch_row_limit`](../classes/run-result.md#batch_row_limit)
