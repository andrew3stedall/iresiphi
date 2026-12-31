# PDF sources

A source can be the words, lines or blocks of one or more PDF files. The recipe does not change: the adapter is named in the binding. Only the text that the file itself has is read. Nothing is recognized in scanned pages yet.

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
| `mode` | `"words"`, `"lines"` or `"blocks"`, required | What each record is. See [What a record has](#what-a-record-has) |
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

Images are found without being unpacked, so one that is damaged counts too. Any image that is at least partly on the page counts, also a small logo, one that is covered, and one that a clipping path cuts off. Images in patterns, masks and the letters of a font do not count, and neither do drawings that are made of lines.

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
| `pdf_tokens` | 250,000 | The bytes of text that one page shows, as its content has them. Many fonts take two for each letter. Text that also cuts out a shape counts 16 times |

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

A record is located as `page:2 word:14`, `page:2 line:3` or `page:2 block:1`, with the file before it when the source has [several](#several-files). Evidence also says where on the page each field comes from, for the lines, lookup candidates and detail records that the evidence level keeps:

```json
"field_locations": {
  "text": [{"bbox": ["72.00", "63.38", "83.33", "74.48"], "origin": "native", "page": 1}]
}
```

`bbox` has the left, top, right and bottom edges, as in the columns. Sources that are not PDF files have no `field_locations`.
