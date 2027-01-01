# PDF sources

A source can be the words, lines or blocks of one or more PDF files, [the rows of their tables](#tables), or [the values of labels](#documents-with-labels) such as an invoice number. The recipe does not change: the adapter is named in the binding. Only the text that the file itself has is read. Nothing is recognized in scanned pages yet.

PDF sources are experimental. The Python wheels and the Node package read them. A Rust program turns on the optional `pdf` feature:

```toml
[dependencies]
iresiphi = { path = "/path/to/iresiphi", features = ["pdf"] }
```

A build without it refuses a PDF binding with `UNSUPPORTED_CAPABILITY`. The feature adds only Rust code, and no system library.

## Binding a file

```python
rsp.pdf("invoice.pdf", mode="words", ocr="never")
```

In TypeScript, write `rsp.pdf('invoice.pdf', {mode: 'words', ocr: 'never'})`. As plain data, a binding is:

```json
{"path": "/data/invoice.pdf", "adapter": "pdf", "settings": {"mode": "words", "ocr": "never"}}
```

The [Python reference](wiki/builders/runtime-bindings-policy.md#pdf) has an example to run.

| Setting | Values | Meaning |
| --- | --- | --- |
| `mode` | `"words"`, `"lines"`, `"blocks"`, `"table"` or `"document"`, required | What each record is. See [What a record has](#what-a-record-has) and, for the settings that only they have, [Tables](#tables) and [Documents with labels](#documents-with-labels) |
| `ocr` | `"never"`, required | Read only the text that the file has. The default will be `"auto"`, which does not work yet, so leaving it out fails with `UNSUPPORTED_OPERATION`, as do `"auto"` and `"always"` |
| `field_bboxes` (`fieldBboxes` in TypeScript) | `true` (default), `false` | Whether each record keeps its place on the page for the evidence. The places count toward `limits.retained_bytes` |
| `units` | `"points"` (default), `"normalized"` | What the edges of a record are measured in. See [Places on a page](#places-on-a-page) |

Other settings and other values fail with `INVALID_BINDING`. `validate` and `explain` check the settings, the read roots and the file size, and do not read the document. [`inspect`](#see-what-a-file-has) reads it.

## See what a file has

`inspect` tells what a PDF has before there is a recipe for it. It takes the same binding as a run, and has the same limits and errors:

```python
found = rsp.inspect(rsp.pdf("invoice.pdf", mode="words", ocr="never"), key=["page", "word_id"])
found["pages"]["content"]   # {"native_text": 3, "only_images": 1}
found["tables"][0]["key"]["unique"]
```

The columns of the mode, the types that read them and the key are in the one table of the report, as for [other files](wiki/functions/README.md#inspect). `pages` has what the pages are:

| Key | Meaning |
| --- | --- |
| `count` | The pages of all files |
| `content` | How many pages there are of each kind: `native_text`, `native_text_and_images`, `only_images` or `neither`. A page with `only_images` is a scan, and no record is read of it |
| `invisible_text` | How many pages have [text that is not to be seen](#what-is-not-read), which is skipped |
| `groups` | The pages in order, with those that follow each other and are alike as one: `file`, the `first` and `last` page, `width_pt` and `height_pt`, `rotation`, `content` and `invisible_text` |

The size is that of the [visible page](#places-on-a-page) after it is turned. It is always in points, also with `units="normalized"`. `rotation` is 0, 90, 180 or 270 degrees clockwise.

When pages would give no records because they are scans or have only invisible text, the note `PAGES_NOT_READ` says how many, and where the first are. The report lists at most 10,000 groups, and the note `PAGES_NOT_LISTED` says when there are more. The totals are always those of all pages. `inspect` reads as many records as the largest of `anchor_rows`, `component_rows` and `lookup_rows` allows.

With `mode="document"`, the report also has `labels`: texts that can be [labels](#documents-with-labels), in the order of the pages. Each has its `name`, how many places have it as `found`, and what is `right` of it and `below` it. These two are data, so they are only there where the policy sets `diagnostic_values`. Without it, only texts with a colon after them are listed, because any other text can be data itself. Not every text in the list is a label. At most 1,000 are listed. The labels that the binding names in `labels` and `starts_at` are columns of the one table, and the note `DOCUMENT_REFUSED` says what a run would refuse about them.

Images are found without being unpacked, so one that is damaged counts too. Any image that is at least partly on the page counts, also a small logo, one that is covered, and one that a clipping path cuts off. Images in patterns, masks and the letters of a font do not count, and neither do drawings that are made of lines.

### View bounding boxes

Ask for `layout=True` to see geometry on every selected page. The viewer reconstructs the page from detected
words and lets you toggle box layers, select and join multiple boxes into a grouped box, build a rule
relative to other items on the page, or remap and join misidentified table columns.

```python
from pathlib import Path

import iresiphi as rsp
from iresiphi.pdf_layout import html

found = rsp.inspect(
    rsp.pdf("invoice.pdf", mode="document", ocr="never"),
    policy=rsp.policy(diagnostic_values=True),
    layout=True,
)
Path("invoice-layout.html").write_text(html(found), encoding="utf-8")
```

Open `invoice-layout.html` in a browser. The viewer runs offline. Omit `diagnostic_values=True`
to see the boxes without the word text. In document mode, it also shows proposed labels and
the label, search area and extracted line boxes for fields you configure. In table mode,
it shows detected tables, their columns (with column numbers and headings) and their cells,
including merged and empty cells. Native word, line and block boxes show the whole selected page,
even outside any extraction crop. If a document is refused, the report notes the reason and still
shows text and anchored label boxes on later pages. Fixed areas depend on knowing where each
document starts.

To adapt a recipe to similar future documents without overfitting to exact coordinates:

- **Group multiple boxes:** Shift+click (or drag over) several lines or words, such as a multi-line
  address, and click **Join into group**.
- **Capture relative to other items:** the **Relative** tab suggests surrounding text landmarks
  (`below`, `above`, `right_of`, `left_of`) and previews the dynamic search region and every word
  it captures. Pick any box on the page to refine a landmark, or use **Anchor box** for offsets
  from one landmark.
- **Fix table columns:** when a table column was named or split wrongly, edit its name, mark it to
  skip, or join adjacent columns in the **Table columns** panel to copy the `columns` and
  `explicit_vertical_lines` binding update.

The data is in `found["layout"]`, with `units` and a list of `pages`. Each page has its file and
page numbers, dimensions in points and a list of `boxes`. A box has a `kind` and `bbox`
in the binding's units, ordered left, top, right, bottom, and table boxes also carry `table`,
`column` and `row` numbers. TypeScript returns the same data with `await inspect(binding, {layout: true})`.
Layout reports are bounded by `limits.retained_bytes`. Select a representative file or use `pages`
when working with many pages.

## Tables

With `mode="table"`, each row of a table is a record, and a field reads a column by its name. This table has lines around its cells:

| Item | Qty | Amount |
| --- | --- | --- |
| Hex bolt | 4 | 1,250.50 |
| Washer | 10 | 3.00 |

```python
class Line(rsp.Record, identity=["page", "table", "row"]):
    page = rsp.integer()
    table = rsp.integer()
    row = rsp.integer()
    item = rsp.text("Item")
    amount = rsp.decimal("Amount")

rsp.pdf("invoice.pdf", mode="table", ocr="never", number_format={"thousands": ","})
```

**Lines divide the cells, unless the binding says otherwise.** There have to be drawn lines, or colored areas, between the columns and between the rows. For a table that is set apart only by space, see [Tables without lines](#tables-without-lines). A table that goes on over several pages is a table on each of them, unless the binding [joins them](#tables-over-several-pages).

Beside its columns, a table has `file`, `page`, `table` and `row`, all `int64`. `table` counts the tables of a page from the top down, also those that are not read. `row` counts the rows of the table with its headings, so the first record is usually row 2. If the table itself has a column with one of these names and the recipe reads that name, the run fails: name the columns with a list in `columns`.

A cell without text is null. Texts in one cell are joined with a space, also when they are on several lines.

### Column names

| Setting | Meaning |
| --- | --- |
| `header_row` | The first row with names, from 1, which is the default. Rows above it, such as a title, are not read |
| `header_rows` | How many rows the names have. 1 by default |
| `columns`, as names | How the table writes a name for which the recipe has another, as `{"item": "Item code"}`. So a recipe does not change when its next file is a PDF. The other settings name columns as the table does |
| `columns`, as a list | The names of all columns from the left, in place of `header_row` and `header_rows`. `None` is a column that is not read. All rows are then records. A table with another number of columns is not read |

With `header_rows=2`, a heading over several columns is joined to those below it, and a heading that covers both rows is one name:

```text
+-------+---------------+
|       |     Price     |
| Order +-------+-------+      Order,  Price / Unit,  Price / Total
|       | Unit  | Total |
+-------+-------+-------+
```

A name that several columns have, and a heading that reaches below the rows with the names, fail with `INVALID_PDF` when the recipe reads such a column.

### Merged cells

**What a merged cell says counts once.** It is the value of the first row and the first column that the cell covers, and the others are null. So no amount is added up twice, and a field that is not `nullable` fails with `NULL_REQUIRED`.

To have the value in every row that the cell covers, name the column in `repeated_columns`:

```python
rsp.pdf("orders.pdf", mode="table", ocr="never", header_rows=2, repeated_columns=["Order"])
```

The evidence of each of these rows points to the whole merged cell. A value is never repeated over columns.

Without lines, a merged cell looks like a cell with text and empty ones below it. So there, an empty cell of a column in `repeated_columns` has the last value above it in the table, also where nothing was meant to be there. The text of a row that `leave_out` names is never repeated.

### Rows that are not records

`leave_out` names rows such as subtotals by what a column holds, as for [CSV and Excel files](wiki/builders/runtime-bindings-policy.md#json-ndjson-csv-xlsx-and-sqlite): `leave_out={"Item": {"starts_with": "Subtotal"}}`. The manifest counts them in `left_out`. A merged cell counts as text of its first column, and of all its rows when the column is in `repeated_columns`.

No row is left out by itself. These fail with `INVALID_PDF`, and the message names the page, table and row:

- a row that is one cell across the whole table, such as a title or a remark. Leave it out by its text in the first column
- a row with text that is in no closed cell
- text that goes over the line between two columns, when the recipe reads one of them

### Which tables are read

Every table that has all columns the recipe and the binding name is read. Other tables are passed over, and the manifest counts both in `tables`: `{"read": 3, "passed_over": 1}`. **A table without the names that is as wide as one that is read fails** with `INVALID_PROJECTION`, because it may be the rest of that table on the next page. [Join the two](#tables-over-several-pages), or leave the table out:

| Setting | Meaning |
| --- | --- |
| `pages` | Which pages of each file are read: numbers and ranges such as `[1, "3-5", "8-"]`, in order. Others are not looked at |
| `table_index` | Read only this table of each page, from 1. A page that does not have it, or where it lacks a column, fails |
| `crop` | Read what is in this box: `[left, top, right, bottom]`, in `units`. A word counts by its middle, and lines are cut at the edges |
| `within_bbox` | Read only words and lines that are completely in this box |
| `outside_bbox` | Read only words and lines that are completely outside of this box |

A file without any table fails with `INVALID_PDF`, and one where no table has the columns with `INVALID_PROJECTION`. `inspect` lists the tables that have the same columns together, with where each is in `drawn`.

### Tables without lines

With `"text"` for both strategies, the space between the texts divides the table:

```text
Item  Description        Qty    Amount
A1    Hex bolt M8          4  1,250.50
      zinc plated
B2    Washer             150     10.00
```

```python
rsp.pdf("invoice.pdf", mode="table", ocr="never",
        vertical_strategy="text", horizontal_strategy="text",
        wrapped_columns=["Description"], number_format={"thousands": ","})
```

No pattern or position is needed. The table starts at the line with the names that the recipe and the binding read, in any order. So the record can leave out columns, but name at least two that tell the line apart from other text. To see the names, call `inspect` without a recipe: it proposes the headings it finds, with the note `HEADINGS_PROPOSED`. Names on two lines, and headings over several columns, are read with `header_rows` as above. `header_row` is not for these tables.

| Setting | Meaning |
| --- | --- |
| `vertical_strategy="text"` | The columns are divided where all rows have space between the texts |
| `horizontal_strategy="text"` | Each line of text is a row, apart from lines that go on with a text of `wrapped_columns` |
| `"explicit"` | The columns are divided at `explicit_vertical_lines`, such as `[50, 110, "290.5"]`, or the rows at `explicit_horizontal_lines`. The places are in `units` from the left or the top of the page, and the first and last are the edges of the table |
| `wrapped_columns` | The columns whose text can go on over several lines. A line with text only in these belongs to the row it is nearest to, and to the row above when it is as near to both. `[]` says that every line is a row |

The two strategies do not have to be the same: `vertical_strategy="text"` with lines between the rows is common on invoices. A table with only `columns` and no row of names needs at least two of them.

The table ends at a gap that is much higher than those between its rows. What is below is not read. The manifest counts it in `tables` as `lines_below`, and `inspect` has the note `TEXT_BELOW_TABLE`. A total directly below the rows is a row: leave it out by a column that it does not fill, such as `leave_out={"Item": ""}`.

**What is not clear fails, and is never guessed.** The message names the page, and the table and row where there is one:

- the space between two columns is no wider than a space between two words, or could be in several places. Give the places with `explicit_vertical_lines`
- two texts of a row are so close that they can be one, or a text goes over the place between two columns
- a line has text in only one column, and `wrapped_columns` does not say whether it goes on with a row
- text is beside the table, on the same line as a row. Leave it out with `crop`
- a line below the gap fits the columns, so the table may go on there
- a later page has text that fits the columns, but not the names. Join the pages with `continuation`, or leave it out with `pages`
- a text by itself is further below the last row than the rows are from each other, so it can be the foot of the page

### Tables over several pages

`continuation` says when the first table of a page goes on with the last one of the page before:

| `continuation` | The two are one table when |
| --- | --- |
| `"none"` | Never, which is the default |
| `"repeated_header"` | the names of the columns are there again, and are all the same |
| `"same_columns"` | the columns are at the same places. The names can be there again or not |

```python
rsp.pdf("orders.pdf", mode="table", ocr="never", continuation="same_columns",
        repeated_columns=["Order"], wrapped_columns=["Item"],
        leave_out={"Order": {"starts_with": "Carried forward"}}, stop_at={"Order": "Total"})
```

`stop_at` names the row that ends the table, in the same way as `leave_out`. That row and all below it in the table are not read, and no later page goes on with it. Without it, two tables with the same names on pages after each other are joined, also when both are complete.

**What a page break cuts is put together:**

- An empty cell at the top of a page has the last value of the page before, for a column in `repeated_columns`. With lines drawn, that is only the top cell and the rows it covers.
- A row at the top of a page that only has text in `wrapped_columns` is the rest of the last row before it. For this, `wrapped_columns` can be set for tables with lines between the rows too.

`page` and `table` of all records are those of the place where the table starts, and `row` counts on over the pages, with the names once. The [evidence](#evidence) has the page where each record really is. The manifest counts in `tables` how many parts were joined (`continued_parts`), how many of them had the names again (`repeated_headers`), the rows that were put together (`joined_rows`), and the tables that `stop_at` ended (`stopped`) with the rows not read there (`stopped_rows`). `lines_above` counts the lines of text above the later parts of a table without lines. `inspect` shows the joined parts as one table.

These fail, and nothing is joined by a guess:

- the first rows of a page have some of the names of the table before, but not all
- the texts of a page are not in the columns of the table that they seem to go on with
- a line has text where the columns are, but too few texts to tell that it is a row. So a page with only the rest of a row fails when the table has no lines
- text at the top of a page can belong to the row below it as well as to the last one of the page before

A single text where the first column starts looks like any other text of a page. If a page has nothing else of a table without lines, it is not read, and counts in `lines_below`.

### How the lines are found

| Setting | Default | Meaning |
| --- | --- | --- |
| `vertical_strategy`, `horizontal_strategy` | `"lines"` | `"lines"` takes drawn lines, thin rectangles and the sides of colored areas. `"lines_strict"` leaves out the sides of colored areas, for a table whose shading does not follow its cells. `"text"` and `"explicit"` are for [tables without lines](#tables-without-lines). Where lines are drawn through most of the table, the shading beside them divides nothing, so a merged cell can be on striped rows |
| `snap_tolerance` | 3 | Lines beside each other that are at most so far apart are one line |
| `join_tolerance` | 3 | Lines with at most such a gap between them go on with each other |
| `intersection_tolerance` | 3 | A line that ends at most so far from another one meets it |
| `edge_min_length` | 3 | Shorter lines do not count |

The tolerances are always in points, from 0 to 100. Like the edges of a box, they are whole numbers or decimals written as text, such as `"2.5"`. Python takes a `Decimal` too. A `float` is refused.

White and dashed lines count. Lines that are transparent, clipped off or beside the page do not, and neither do lines in patterns. Where at least two lines across a table end at the same place without a line there, as on many invoices, the table is closed at that place. One line is enough where there is text beside it. A table with rounded corners that are larger than the tolerances can stay open: raise `intersection_tolerance`.

## Documents with labels

With `mode="document"`, each file is one record, and a field reads the value of a label by its name. Nothing else is needed when the values are to the right of their labels:

```text
Bill to                        Invoice number     INV-7
Jane Citizen                   Invoice date       2026-12-31
7 Long street                  Total due       1,250.50
```

```python
class Invoice(rsp.Record, identity="file"):
    file = rsp.integer()
    number = rsp.text("Invoice number")
    date = rsp.date("Invoice date")
    buyer = rsp.text("Bill to")
    total = rsp.decimal("Total due")

rsp.pdf("invoice.pdf", mode="document", ocr="never", labels={"Bill to": "below"},
        number_format={"thousands": ","})
```

To read the table of the same invoice too, give the recipe a second source with `mode="table"`. Its rows can [have the labels too](#labels-on-the-rows-of-a-table), such as the invoice number to look the invoice up by. The file is read once for both.

Beside its labels, a document has `file`, `page` and `last_page`, all `int64`. The last two are its first and last page.

**A label is written as on the page**, with the same capital letters. Spaces do not count, and neither does a colon or `#` after it. It can go on over two lines. When the recipe reads both `Total` and `Total due`, the longer one is not taken for the shorter one.

**The value is the text beside the label**, up to a wide gap, to a text that ends with a colon, or to another label that the recipe reads. It can be up to 216 points (3 inches) away. Say anything else for that label in `labels`: a direction such as `"below"`, or these settings together, such as `{"direction": "below", "lines": 4}`:

| Setting | Meaning |
| --- | --- |
| `direction` | Where the value is: `"right"`, which is the default, `"below"`, `"left"` or `"above"` |
| `text` | How the page writes the label, or a list of several ways, when that is not the name in the recipe |
| `regex` | A pattern for the label, in place of `text` |
| `box` | The place of the value: how far from the label it starts and ends, and from where to where it is across that, in `units`. With the value to the right, `[0, 400, -2, 14]` goes from the right edge of the label to 400 points from there, and from 2 points above the top of the label to 14 below it. A value below is measured from the bottom and the left edge |
| `below`, `above`, `right_of`, `left_of` (`rightOf`, `leftOf` in TypeScript) | Text landmarks (each a text or a list of alternatives) that enclose a dynamic search region on each page where all specified landmarks appear, with no fixed coordinates |
| `area` | A fixed rectangle for a field with no printed label or surrounding landmarks |
| `lines` | The most lines that the value has. The default is 1 for an anchored label and all lines for relative bounds or an `area`. Lines are separated by a newline |
| `stop_at` (`stopAt` in TypeScript) | The text before which the value ends |
| `value_regex` (`valueRegex`) | A pattern that picks the value of the text that is there: its group, or all that it matches without one. It also looks behind wide gaps |
| `take` | Which one counts when the label is there several times: `"only"`, which is the default and wants all to say the same, `"first"` or `"last"` |

`pages`, `crop`, `within_bbox` and `outside_bbox` say what is read of the file, as for [tables](#which-tables-are-read).

### Read an address with no heading

When a field such as an address has no printed heading, prefer bounding it relative to other items
on the page so future documents still match if the address moves higher or lower or changes height:

```python
rsp.pdf(
    "invoice.pdf", mode="document", ocr="never",
    labels={
        "Buyer": {
            "below": "Example Fasteners Pty Ltd",
            "above": "Item",
            "left_of": "Invoice number",
        }
    },
)
```

Each side (`below`, `above`, `right_of`, `left_of`) names a text landmark (or a list of
alternatives, such as `["Item", "Item code"]`). On every page where all specified landmarks appear
once, the dynamic rectangle is computed from their edges (`below` sets the top, `above` the bottom,
`right_of` the left, `left_of` the right; omitted sides reach the visible page edge). Words whose
centers fall inside that rectangle are joined line by line, with a separate evidence box for each
line. If a landmark appears more than once on a page, or the landmarks do not enclose an area, the
run fails with `INVALID_PDF` rather than guessing.

Use the [layout viewer](#view-bounding-boxes) to select the address lines, join them into a grouped
box, and auto-suggest or pick the surrounding landmarks.

When a layout has no surrounding text landmarks at all (for example, a fixed window-envelope box),
you can fall back to a fixed page `area`:

```python
rsp.pdf(
    "invoice.pdf", mode="document", ocr="never",
    labels={"Buyer": {"area": ["40.00", "90.00", "300.00", "160.00"]}},
)
```

An `area` takes the words whose centers fall inside the rectangle on the first selected page of
each document. With `starts_at`, that is the page where each new document starts. Without it,
each file is one document. Both relative bounds and `area` work for labels repeated onto table rows.
An empty region is a missing value. Evidence identifies each extracted line on the page.

Use `lines` to cap the capture, `stop_at` to stop at following text, or `value_regex` to select
part of the text. Relative bounds also support `take`. `text`, `regex`, `direction` and `box`
apply to single-anchor labels.

### Several documents in one file

`starts_at` (`startsAt` in TypeScript) names the label that has another value for each document, such as `starts_at="Invoice number"`. A page with the same value, or without the label, belongs to the document before it. The identity is then `["file", "page"]`, or the number itself. A line of a table finds its document by a [label on its row](#labels-on-the-rows-of-a-table), or with a range:

```python
lines.lookup(invoices, on={"file": lines.file},
             when=rsp.in_range(lines.page, invoices.page, invoices.last_page, bounds="inclusive"))
```

A table that goes on over pages of several documents must not be [joined](#tables-over-several-pages) by its columns alone: end it with `stop_at`, or its rows have the page of the first document. With labels on the rows and `starts_at`, no table is joined to that of another document.

### Labels on the rows of a table

An export as CSV often has the invoice number on every line, and a JSON file has it once, around the lines. In a PDF it stands above the table. A source with `mode="table"` puts such labels on each row, so the same recipe reads all three:

```python
lines = rsp.source("lines", Line, array="/lines", header={"invoice": "/invoice", "date": "/date"})

rsp.csv("lines.csv")
rsp.json("invoice.json")
rsp.pdf("invoice.pdf", mode="table", ocr="never", starts_at="invoice",
        labels={"invoice": {"text": "Invoice number"}, "date": {"text": "Invoice date"}},
        columns={"item": "Item code", "amount": "Line total"})
```

A field is read as a label when the recipe has it in `header`, or when `labels` or `starts_at` names it. Every other field is a column. For CSV and PDF files, the `/` at the start of a name does not count, and neither does `array`. The rules of [labels](#documents-with-labels) hold here too, and `starts_at` is needed when a file has several documents.

**A label repeats on every row, so adding it up is refused** with `GRAIN_VIOLATION`, as for [any value from an outer level](modeling.md). That also holds when only the binding says that the field is a label: `validate`, `explain` and a run with that binding refuse the sum, and the hash of the recipe stays the same. Add up the total due in a source with `mode="document"`.

- `crop`, `within_bbox`, `outside_bbox` and `table_index` say where the table is. Labels are read from the whole of each page in `pages`.
- The rows of a document wait until it ends, as a label can be on its last page. They count toward `limits.retained_bytes`.
- A page can only have rows of one document. A table above the label at which another document starts is refused with `INVALID_PDF`, unless the first document has that label below its table too.
- In the evidence, a label has its place on the page of the row, or else on the first page that has it.
- The manifest counts in `tables` the `documents`, and the `documents_without_rows`.
- `inspect` does not show these labels with the tables. Give it a binding with `mode="document"` for them.

### When a value is missing or not clear

A label that is not there, and one without a value, give null. A field that is not `nullable` fails with `NULL_REQUIRED`, and says which of the two it is.

These fail with `INVALID_PDF`, and the message names the page and the label:

- the label is there several times with other values, or once with a value and once without. Set `take`, leave pages out, or name it in `starts_at`
- the label and the text beside it can be two headings, with their values below them. This is asked only of a text field, when the text beside it has no digit and other text is below. Say `"right"` or `"below"`
- a text without a digit follows the label after only a space, as in `Order number` for the label `Order`. Write the whole label, or say `"right"`
- a value below or above is under two labels
- another label seems to start in the value, and it is not clear where. Set `stop_at`
- `value_regex` matches more than once

A place where the label is followed by a colon or a wide gap counts more than one in a sentence, such as `Total due within 30 days`. The manifest counts for each label in `labels`: the places that were `found`, the documents where it is `missing`, the places `without_value`, those in sentences that were `passed_over`, and the `more_lines` beyond a value that were not read.
When a line limit leaves detectable continuation text, the run also emits a
`PDF_LABEL_TRUNCATED` warning in its diagnostics.

**Some layouts cannot be told apart, and are read without an error.** Look at the values once for each kind of document, with `inspect` or a run:

- Two headings beside each other that both have nothing below them: the second is read as the value of the first. With `"below"` it is null.
- A heading with a digit, such as `Address 2`, is read as the value of the one before it.
- With only a space between a value and the next label, as in `Order PO-9 Terms Net 30`, the value goes on to the end when the recipe does not read `Terms`. Set `stop_at`.
- A label in the middle of such a line is found only with a colon after it and a digit in the word before it. Otherwise it counts as missing.

## Several files

A list of files is read as one source, in the order of the list and page by page:

```python
rsp.pdf(["january.pdf", "february.pdf"], mode="words", ocr="never")
```

Every file starts again at page 1. So a recipe for more than one file needs the column `file` in the identity of the source: `["file", "page", "word_id"]`. Without it, two files with the same words on their first page fail with `DUPLICATE_IDENTITY`. Records are located as `file:2 page:1 word:14`.

When something is wrong with a file, the run fails, and the message names the file and the page, such as `file 2 of 3: page 2: ...`. That is always the first of what is wrong, however many threads read the files.

**Several sources that read the same file read it once**, also when they have other files besides, or another `mode`, `units` or `field_bboxes`. A file is the same when its path is written the same way. The manifest names the others in `shared_read` of each of these sources. What counts toward the limits is:

- `limits.file_bytes`: each file.
- `limits.input_bytes`: a file once, for the first source of the recipe that reads it. `bytes_read` in the manifest still has its size for each source.
- `limits.retained_bytes`, `limits.field_bytes` and the limits on rows: what each source keeps, by itself.

While files are read, each thread also holds an open file, a copy of it for a moment, and what it takes to draw one page. Only the [limits](#limits) for one file and one page bound that.

A damaged file can say of an object that it is somewhere else than it is. Then all objects are looked for in the whole file, and the last copy of each counts, on every page. So the text can be that of a later or an older version of a page, and it is the same in every run.

## What a record has

Each mode has these columns:

| Column | Type | Meaning |
| --- | --- | --- |
| `file` | `int64` | The number of the file in the list of the source, from 1. Always 1 for a source of one file |
| `page` | `int64` | The number of the page in its file, from 1 |
| `block_id` | `int64` | The number of the block, from 1 on each page |
| `line_id` | `int64` | The number of the line, from 1 on each page. Not for blocks |
| `word_id` | `int64` | The number of the word, from 1 on each page. Only for words |
| `text` | `string` | The word, or all words of the line or block |
| `x0`, `y0`, `x1`, `y1` | `decimal` | The left, top, right and bottom edges, from the top left of the [visible page](#places-on-a-page) |
| `confidence` | `decimal` | Null, because nothing was recognized. Declare it `nullable` |
| `origin` | `string` | `native`, for text that the file has |

In one file, a word is identified by `page` and `word_id`, a line by `page` and `line_id`, and a block by `page` and `block_id`. A field that reads any other column, or one that the mode does not have, fails with `INVALID_PROJECTION`.

Lines and blocks are made of the same words as in `"words"`, and have the same numbers. So records of one mode can be looked up from another, when a recipe has a source for each. The words of a line have one space between them, and the lines of a block are separated by a newline (`\n`). The box of a line or block encloses the boxes of its words. `limits.field_bytes` holds for the whole text of a record.

**A line goes across the whole page.** Where columns of text are beside each other, it has words of all of them, and so does a block.

A box is as tall as the font says its text is, and as wide as the text moves on by. So `..` has the same height as `WW`. When several fonts of a page and its forms fit a text equally well, the box is as tall as the tallest of them.

## Places on a page

Places are measured on the page as a person sees it: rotated as the page says, without what its boxes cut off, and scaled by its user unit. They count from the top left corner. So two files that look the same give the same places, however each was made. An edge that lies within a ten-thousandth of a point of a rounding step can still differ by one in its last digit.

- `"points"` gives points of 1/72 inch, with 2 decimal places.
- `"normalized"` gives parts of the width for `x0` and `x1`, and of the height for `y0` and `y1`: from 0 to 1, with 6 decimal places.

The columns and the evidence always have the same units, and the manifest names them under `sources.<id>.formats.units`. The units change nothing else, such as which letters make a word.

The visible page is the part that the `MediaBox` and the `CropBox` have in common. A page takes over both, and `Rotate`, from the lists of pages around it.

A letter whose box is at least partly on the visible page is read, and one that is outside or only touches the edge is not. So a word that the edge cuts is read without its other letters: `12.50` can become `12.5`. No box goes beyond the page.

The text of an annotation, such as a stamp or a form field, is placed as part of the page. **On a rotated page, an annotation that is marked to stay upright gets the wrong place**, as if it were rotated too.

## How words, lines and blocks are put together

- A word ends at a space, and where the gap to the next letter is more than a tenth of the font size. Letters that are moved closer together stay in one word.
- Text that is drawn again at almost the same place, to make it bold, is read once.
- A line starts with the highest word that is on no line yet. Words are on it when their baselines are at most half a font size below that of its first word, and the smaller of the two sizes counts. Smaller text that is raised or lowered beside a word, such as the number of a note, is on the line of that word, but is a word of its own. So `12.50` with a note 2 is not read as `12.502`.
- Text that runs up or down the page is put in order like all other text, from the top down. So its words are usually lines of their own, and those of a line that runs up come last first. Texts beside each other that start at the same height, such as the turned headings of a table, are on one line.
- A block ends where the gap to the next line is higher than the taller of the two lines.
- Lines are read from the top down, and each from the left. **Columns of text beside each other are read across, row by row.** Use the coordinates to tell them apart.

Letters that are joined in one glyph, such as `ﬁ` and `ﬄ` (U+FB00 to U+FB06), are read as plain letters, so that a word equals the same word in other data. All other characters stay as the file has them. A letter that the file does not name is read as `�` (U+FFFD).

## What is not read

With `mode="table"`, text beside the tables is not read either, and with `mode="document"` only the labels and their values are.

**Invisible text is skipped.** Programs that make a scan searchable put the recognized words behind the picture as invisible text. Such a file gives no words at all, and the run does not fail. If a source has fewer records than you expect, check whether the file is a scan.

Text that lies outside the [visible page](#places-on-a-page) is skipped too. Text that is on the page but covered, or cut off by a clipping path, is read.

These fail with `UNSUPPORTED_OPERATION`, and the message names the page:

- vertical text
- an encrypted file, which has no page to name. That includes one that opens without a password but has restrictions. Save it again without them

A file that is no PDF, that lacks pages it should have, or that has a page whose content is cut off or damaged, fails with `INVALID_PDF`. So does a page without a `MediaBox`, with a box that is not four numbers, with a rotation that is not a multiple of 90 degrees, with a user unit that is not a number above 0, without any visible area, or with a side of more than 21,474,836 points. A form that a page or a visible annotation draws must be whole too: one that is cut off, that has no box, that draws itself, or that is inside of more than 31 others fails with `INVALID_PDF`.

Some damage is not noticed. A font that cannot be read gives `�` or the letters of another font, and content with an operator of more than 33 values ends there.

## Limits

A small PDF can unpack to any size, and one that is made to do harm does. These limits in the policy are checked before the memory is taken, and a file that goes over one fails with `RESOURCE_LIMIT`:

| Limit | Default | What it bounds |
| --- | --- | --- |
| `pdf_pages` | 100,000 | The pages of one file |
| `pdf_stream_bytes` | 256 MiB | What the tables of one file unpack to, with 64 bytes for each object they list and 32 for each that is packed with others. And by itself, for each page: its content, each form each time that it is drawn, with 1 KiB more, the fonts and other data that it can use, at least 256 bytes for each use of a font, color, image, form, pattern, shading or graphics state, and what is kept while it is drawn, such as the points of a long path. Data that takes more memory once it is read counts as that, and data that is read several times counts each time. So does the search for the ends of images that are in the content itself |
| `pdf_tokens` | 250,000 | The bytes of text that one page shows, as its content has them. Many fonts take two for each letter. Text that also cuts out a shape counts 16 times. For tables, also by itself, the crossings of the lines on a page and the cells that they can make |

Images are not unpacked, so a large scan counts only toward `file_bytes`. Pages are read on several threads, and each has its own page, so the memory of a run can be several times `pdf_stream_bytes`. A run stops soon after it is cancelled: before the next file, page or packed object.

The limits do not cover everything:

- A file with very many places that look like the start of an object without an end fails with `INVALID_PDF`, even if other programs open it. A large program that is attached without compression can have such places.
- A file whose table of objects is lost, and that has an encrypted PDF attached to it without compression, can be refused as encrypted.
- A file with very many streams that have no end takes time that grows with the square of its size. `file_bytes` bounds it, and the run can be cancelled.
- Text that cuts out a shape counts the same whatever its font is. A font with extremely complex letters takes more.
- The limits are for each page. Many pages that share one large content take time for each of them.
- One part of a page is always drawn to its end before a cancelled run stops.

For files that you do not trust, run Iresiphi in a process that the system limits, as the [preview guide](preview.md#resource-profile) says.

## Evidence

A record is located as `page:2 word:14`, `page:2 line:3`, `page:2 block:1`, `page:2 table:1 row:7` or, for a document that starts on page 2, `page:2 document:1`, with the file before it when the source has [several](#several-files). Evidence also says where on the page each field comes from, for the lines, lookup candidates and detail records that the evidence level keeps:

```json
"field_locations": {
  "text": [{"bbox": ["72.00", "63.38", "83.33", "74.48"], "origin": "native", "page": 1}]
}
```

`bbox` has the left, top, right and bottom edges, as in the columns. For a table it is that of the cell, and of the whole row for `file`, `page`, `table` and `row`. A row that goes over a page break has a place on each page for these, and for the columns with text on both. For a label it is that of its value, with one place for each line and each page that says it. On a row of a table, it is only that on one page. A label without a value has the place where that was looked for. One that is missing has none, and neither do `file`, `page` and `last_page` of a document. Sources that are not PDF files have no `field_locations`.
