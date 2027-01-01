"""Name the file each source is read from, by its type.

Pass them to ``iresiphi.run`` by source name::

    rsp.run(recipe, {"lines": rsp.json("invoices.json"), "rates": rsp.csv("rates.csv")})

A relative path is taken from the current directory when it is named here.

A list of paths is read as one source, in the order given, as when each month has a file::

    rsp.csv(["sales-01.csv", "sales-02.csv"])
    rsp.csv(sorted(Path("sales").glob("*.csv")))

Every option then applies to every file. Each record's evidence says which file it is in.

``json`` also takes JSON held in memory, as bytes or as a parsed value, so that an API
response needs no file::

    rsp.run(recipe, {"fixtures": rsp.json(response.read())})

Dates are read as ``2026-12-31`` and numbers as ``-1234.50``, unless the file is said to
write them another way. JSON, NDJSON, CSV and Excel files take two options for that.

``date_format`` is a pattern such as ``"DD/MM/YYYY"``, ``"D MMM YYYY"`` or
``"YYYY-MM-DDTHH:mm:ss"``. A time is checked and left out of the date, and the date is not
moved to another time zone.

``number_format`` says what may be written around the digits: ``thousands``, ``decimal``,
``symbol`` and ``negative``, which is ``"brackets"`` or ``"trailing_minus"``. So
``{"thousands": ",", "symbol": "$", "negative": "brackets"}`` reads ``($1,234.50)``.
Use ``{"percent": "fraction"}`` to read ``12.5%`` as ``0.125`` and leave
``0.05`` as ``0.05``. The older ``{"symbol": "%"}`` format strips the sign
and reads ``12.5%`` as ``12.5``.

Each applies to every date or number field of the file. To format fields apart, name them:
``date_format={"sold": "DD/MM/YYYY", "paid": "MM/DD/YYYY"}``.

``leave_out`` names the rows of a CSV or Excel file, or of a table in a PDF, that are not records, such as totals,
by what a column holds: ``{"Invoice": "Total"}``, or a list of texts. A column is named as
in the file. ``{"Invoice": {"starts_with": "Printed on"}}`` takes the start of a text, and
``{"Invoice": ""}`` the rows where the column is blank. The manifest counts these rows.
"""
from __future__ import annotations

import os
from collections.abc import Iterable, Iterator, Mapping, Sequence
from contextlib import contextmanager
from decimal import Decimal
from pathlib import Path as LocalPath
from tempfile import TemporaryDirectory
from typing import Any, Literal, NotRequired, TypedDict, overload

from . import _native
from . import build as b

type Path = str | os.PathLike[str]
type Files = Path | Sequence[Path]
type Parsed = Mapping[str, Any] | Sequence[Any] | int | float | Decimal | None
type Json = Path | bytes | bytearray | memoryview | Parsed
type DateFormat = str | Mapping[str, str]
type LeaveOut = Mapping[str, str | Sequence[str] | Mapping[str, str | Sequence[str]]]
type Length = int | str | Decimal
type Continuation = Literal["none", "repeated_header", "same_columns"]
type TableStrategy = Literal["lines", "lines_strict", "text", "explicit"]
type LabelDirection = Literal["right", "below", "left", "above"]
type NumberFormat = Mapping[str, str] | Mapping[str, Mapping[str, str]]


class FieldLocation(TypedDict):
    """Where on a page of a PDF a value comes from, in ``field_locations`` of an evidence record."""
    bbox: list[str]
    """The left, top, right and bottom edges, from the top left of the visible page, in the
    ``units`` that the binding asks for."""
    origin: Literal["native"]
    """``native`` for text that the file itself has."""
    page: int
    """The number of the page, from 1."""
    confidence: NotRequired[str]
    """From 0 to 1. Only for text that was recognized."""


type PageContent = Literal["native_text", "native_text_and_images", "only_images", "neither"]


class PageGroup(TypedDict):
    """Pages of one PDF that follow each other and are alike, in what ``inspect`` says."""
    file: int
    """The number of the file in the source, from 1."""
    first: int
    last: int
    """The numbers of the first and last page in the file, from 1."""
    width_pt: str
    height_pt: str
    """The size of the visible area as it is read, in points, whatever ``units`` the binding has."""
    rotation: Literal[0, 90, 180, 270]
    """By how many degrees the page is turned clockwise to be read."""
    content: PageContent
    invisible_text: bool
    """Whether it has text that is not to be seen, such as what a scanner recognized. It is not
    read."""


class PdfPages(TypedDict):
    """The pages of all files of a PDF source, in ``pages`` of what ``inspect`` says."""
    count: int
    content: dict[PageContent, int]
    """How many pages there are of each kind that there is."""
    invisible_text: int
    groups: list[PageGroup]
    """The first 10,000. All pages are counted."""


class LabelRule(TypedDict, total=False):
    """How a label of a document is found, and its value, in ``labels`` of ``pdf``."""
    direction: LabelDirection
    """Where the value is from the label. To the right when left out."""
    text: str | Sequence[str]
    """How the page writes the label, when that is not the name that the recipe reads."""
    regex: str
    """A pattern for the label, in place of ``text``."""
    box: Sequence[Length]
    """Where the value is, in ``units``: the nearest and the furthest place from the label, and from
    where to where across that."""
    area: Sequence[Length]
    """A fixed rectangle on the first page of the document, in binding units."""
    below: str | Sequence[str]
    """Start the search area below this text landmark on the page."""
    above: str | Sequence[str]
    """End the search area above this text landmark on the page."""
    right_of: str | Sequence[str]
    """Start the search area to the right of this text landmark on the page."""
    left_of: str | Sequence[str]
    """End the search area to the left of this text landmark on the page."""
    lines: int
    """The most lines the value has. Defaults to all lines for an area or relative bounds, and 1 for a label."""
    stop_at: str
    """The text before which the value ends."""
    value_regex: str
    """A pattern that picks the value of what is there. Its group, if it has one, is the value."""
    take: Literal["only", "first", "last"]
    """Which one counts when the label is there several times. With ``only``, all have to say the
    same."""


class ProposedLabel(TypedDict):
    """A text that can be a label, in ``labels`` of what ``inspect`` says of documents."""
    name: str
    found: int
    """How many places have it."""
    right: NotRequired[str]
    below: NotRequired[str]
    """What is beside it and below it, where the policy sets ``diagnostic_values``."""


type FieldLocations = dict[str, list[FieldLocation]]


def _location(path: Path) -> str:
    name = os.fspath(path)
    if name.lower().startswith(("az://", "abfss://", "s3://", "gs://", "postgres://", "postgresql://")):
        return name
    return os.path.abspath(name)


def _document(each: Any, listed: bool) -> str | dict[str, Any]:
    """A path, or JSON held in memory as bytes that later changes do not reach.

    ``listed`` says that ``each`` is from a list, which may have been meant as one document."""
    if isinstance(each, (str, os.PathLike)):
        return _location(each)
    if isinstance(each, (bytes, bytearray, memoryview)):
        return {"memory": bytes(each)}
    written = _native.json_document(each)
    if isinstance(written, str):
        return {"refused": written}
    return {"memory": written, "listed": listed and not isinstance(each, (list, tuple))}


def _binding(path: Any, adapter: str, settings: Mapping[str, Any]) -> dict[str, Any]:
    return b.binding(path, adapter, **{name: value for name, value in settings.items() if value is not None})


def _file(path: Files, adapter: str, **settings: Any) -> dict[str, Any]:
    one = isinstance(path, (str, os.PathLike))
    return _binding(_location(path) if one else [_location(each) for each in path], adapter, settings)


def _leave_out(rows: LeaveOut | None) -> dict[str, Any] | None:
    """``rows`` with plain lists and dicts, which is what a binding holds."""
    def plain(texts: Any) -> Any:
        if isinstance(texts, Mapping):
            return {rule: plain(value) for rule, value in texts.items()}
        return texts if isinstance(texts, str) else list(texts)
    return None if rows is None else {column: plain(texts) for column, texts in rows.items()}


def _names(names: str | Sequence[str] | None) -> list[str] | None:
    if names is None:
        return None
    return [names] if isinstance(names, str) else list(names)


def json(path: Json | Iterable[Json], *, allow_absent_fields: str | Sequence[str] | None = None, date_format: DateFormat | None = None,
         timestamp_format: DateFormat | None = None,
         timezone: DateFormat | None = None,
         number_format: NumberFormat | None = None) -> dict[str, Any]:
    """A JSON file, or JSON held in memory. The recipe's source says where its rows are.

    ``path`` can be the ``bytes`` of a document, such as the body of a response, or what
    ``json.loads`` returns. A ``str`` is always a path: pass JSON text as ``text.encode()``.
    What is given is copied, so changing it later does not change a run.

    A list always means several inputs, each a path, bytes or a parsed value. A parsed
    document that is itself a list is one input, so wrap it: ``rsp.json([response])``.

    Bytes keep every digit. ``json.loads`` makes ``1.10`` the float ``1.1`` before it gets
    here, and a float is read by its shortest decimal form. A ``Decimal``, from
    ``parse_float=Decimal``, is read exactly.

    ``number_format`` is for numbers held as text. A JSON number is always read as it is."""
    one = isinstance(path, (str, os.PathLike, bytes, bytearray, memoryview, Mapping)) or not isinstance(path, Iterable)
    return _binding(_document(path, False) if one else [_document(each, True) for each in path], "json",
                    {"allow_absent_fields": _names(allow_absent_fields), "date_format": date_format, "timestamp_format": timestamp_format,
                     "timezone": timezone, "number_format": number_format})


def ndjson(path: Files, *, allow_absent_fields: str | Sequence[str] | None = None, date_format: DateFormat | None = None,
           timestamp_format: DateFormat | None = None,
           timezone: DateFormat | None = None,
           number_format: NumberFormat | None = None) -> dict[str, Any]:
    """An NDJSON file: one JSON value on each line, and each line is a row.

    ``number_format`` is for numbers held as text. A JSON number is always read as it is."""
    return _file(path, "ndjson", allow_absent_fields=_names(allow_absent_fields), date_format=date_format,
                 timestamp_format=timestamp_format, timezone=timezone, number_format=number_format)


def csv(path: Files, *, header_row: int | None = None, encoding: str | None = None,
        delimiter: str | None = None, quote: str | None = None,
        null_tokens: str | Sequence[str] | None = None,
        leave_out: LeaveOut | None = None, date_format: DateFormat | None = None,
        timestamp_format: DateFormat | None = None,
        timezone: DateFormat | None = None,
        number_format: NumberFormat | None = None) -> dict[str, Any]:
    r"""A CSV file, with its column names on line 1 unless ``header_row`` says which.

    It is read as UTF-8 unless ``encoding`` names another, such as ``"windows-1252"`` or
    ``"utf-16"``. Lines above the column names are not read.

    An empty cell is a missing value, except in a text field, where it is empty text.
    ``null_tokens`` are the cells that mean a missing value in any field, instead of
    ``\N``. Include ``""`` when blank text is missing too.

    Any other data cell that starts with two backslashes loses one, as the tables of a bundle need, so
    ``\\server`` reads as ``\server``."""
    return _file(path, "csv", header_row=header_row, encoding=encoding, delimiter=delimiter, quote=quote,
                 leave_out=_leave_out(leave_out),
                 null_tokens=None if null_tokens is None else b._list(null_tokens),
                 date_format=date_format, timestamp_format=timestamp_format,
                 timezone=timezone, number_format=number_format)


def xlsx(path: Files, *, sheet: str | int | None = None, range: str | None = None, header_row: int = 1,
         decimal_quantization: Mapping[str, Mapping[str, Any]] | None = None,
         excel_dates: str | Sequence[str] | None = None, leave_out: LeaveOut | None = None,
         date_format: DateFormat | None = None,
         timestamp_format: DateFormat | None = None,
         timezone: DateFormat | None = None,
         number_format: NumberFormat | None = None) -> dict[str, Any]:
    """One sheet of an Excel workbook, or a range in it, with its column names in ``header_row``.

    A run needs a ``sheet`` or a ``range``. ``rsp.inspect`` looks at every sheet without one.
    ``sheet`` is a name, or a position among the worksheets, where the first is 1. ``range``
    is the name of a named range or an Excel table, and nothing outside of it is a record.
    ``header_row`` counts from 1 at the top of the sheet, or of the range when there is one.

    Excel stores numbers as binary, so a decimal field read from numeric cells needs an
    entry such as ``{"amount": {"scale": 2, "rounding": "half_even"}}``. ``excel_dates``
    lists the date fields stored as Excel dates and not as text. ``date_format`` and
    ``number_format`` are for the cells that hold text."""
    return _file(path, "xlsx", sheet=sheet, range=range, header_row=header_row,
                 decimal_quantization=None if decimal_quantization is None else dict(decimal_quantization),
                 excel_dates=None if excel_dates is None else b._list(excel_dates),
                 leave_out=_leave_out(leave_out),
                 date_format=date_format, timestamp_format=timestamp_format,
                 timezone=timezone, number_format=number_format)


def sqlite(path: Path, *, table: str | None = None, timezone: DateFormat | None = None) -> dict[str, Any]:
    """One table of a SQLite database.

    A run needs the name of the ``table``. ``rsp.inspect`` looks at every table without one."""
    return _file(path, "sqlite", table=table, timezone=timezone)


@overload
def pdf(path: Files, *, mode: Literal["words", "lines", "blocks"], ocr: Literal["never"],
        field_bboxes: bool = True,
        units: Literal["points", "normalized"] = "points") -> dict[str, Any]: ...
@overload
def pdf(path: Files, *, mode: Literal["table"], ocr: Literal["never"],
        field_bboxes: bool = True,
        units: Literal["points", "normalized"] = "points",
        header_row: int | None = None, header_rows: int | None = None,
        columns: Sequence[str | None] | Mapping[str, str] | None = None,
        repeated_columns: str | Sequence[str] | None = None,
        wrapped_columns: str | Sequence[str] | None = None,
        leave_out: LeaveOut | None = None,
        pages: Sequence[int | str] | None = None, table_index: int | None = None,
        crop: Sequence[Length] | None = None, within_bbox: Sequence[Length] | None = None,
        outside_bbox: Sequence[Length] | None = None,
        vertical_strategy: TableStrategy | None = None,
        horizontal_strategy: TableStrategy | None = None,
        explicit_vertical_lines: Sequence[Length] | None = None,
        explicit_horizontal_lines: Sequence[Length] | None = None,
        continuation: Continuation | None = None, stop_at: LeaveOut | None = None,
        labels: Mapping[str, LabelDirection | LabelRule] | None = None,
        starts_at: str | None = None,
        snap_tolerance: Length | None = None, join_tolerance: Length | None = None,
        intersection_tolerance: Length | None = None, edge_min_length: Length | None = None,
        date_format: DateFormat | None = None, timestamp_format: DateFormat | None = None,
        timezone: DateFormat | None = None,
        number_format: NumberFormat | None = None) -> dict[str, Any]: ...
@overload
def pdf(path: Files, *, mode: Literal["document"], ocr: Literal["never"],
        field_bboxes: bool = True,
        units: Literal["points", "normalized"] = "points",
        labels: Mapping[str, LabelDirection | LabelRule] | None = None,
        starts_at: str | None = None, pages: Sequence[int | str] | None = None,
        crop: Sequence[Length] | None = None, within_bbox: Sequence[Length] | None = None,
        outside_bbox: Sequence[Length] | None = None,
        date_format: DateFormat | None = None, timestamp_format: DateFormat | None = None,
        timezone: DateFormat | None = None,
        number_format: NumberFormat | None = None) -> dict[str, Any]: ...
def pdf(path: Files, *, mode: str, ocr: str, field_bboxes: bool = True, units: str = "points",
        header_row: int | None = None, header_rows: int | None = None,
        columns: Sequence[str | None] | Mapping[str, str] | None = None,
        repeated_columns: str | Sequence[str] | None = None,
        wrapped_columns: str | Sequence[str] | None = None,
        leave_out: LeaveOut | None = None,
        pages: Sequence[int | str] | None = None, table_index: int | None = None,
        crop: Sequence[Length] | None = None, within_bbox: Sequence[Length] | None = None,
        outside_bbox: Sequence[Length] | None = None,
        vertical_strategy: str | None = None, horizontal_strategy: str | None = None,
        explicit_vertical_lines: Sequence[Length] | None = None,
        explicit_horizontal_lines: Sequence[Length] | None = None,
        continuation: str | None = None, stop_at: LeaveOut | None = None,
        labels: Mapping[str, str | LabelRule] | None = None, starts_at: str | None = None,
        snap_tolerance: Length | None = None, join_tolerance: Length | None = None,
        intersection_tolerance: Length | None = None, edge_min_length: Length | None = None,
        date_format: DateFormat | None = None, timestamp_format: DateFormat | None = None,
        timezone: DateFormat | None = None,
        number_format: NumberFormat | None = None) -> dict[str, Any]:
    """The words, lines or blocks of PDF files, the rows of their tables, or whole documents with
    the values of their labels, each a record with its page and its box::

        rsp.pdf("invoice.pdf", mode="table", ocr="never", repeated_columns=["Order"])
        rsp.pdf("invoice.pdf", mode="document", ocr="never", labels={"Bill to": "below"})
        rsp.pdf("invoice.pdf", mode="table", ocr="never", labels={"Invoice number": "right"})

    Experimental. Only text that the file itself has is read, which ``ocr="never"`` says.
    Invisible text is left out, so a scan that was made searchable gives no words and no
    error. With ``field_bboxes=False`` the evidence does not say where on the page each
    field comes from, which takes less memory. Places are in ``points`` with 2 decimal
    places, or ``normalized``: parts of the visible page from 0 to 1, with 6.

    ``mode="document"`` makes one record of each file, or of each part of it that starts with
    another value of the label ``starts_at``. A field reads a label by its name, such as
    ``rsp.text("Invoice number")``, and has the value to the right of it. ``labels`` says it when
    the value is ``"below"``, ``"left"`` or ``"above"``, or gives a ``LabelRule``.

    ``mode="table"`` reads tables whose cells are
    divided by lines. With ``"text"`` as ``vertical_strategy`` or ``horizontal_strategy``, the
    space between texts divides the columns or rows, and with ``"explicit"`` the places in
    ``explicit_vertical_lines`` or ``explicit_horizontal_lines``. The columns have the names in
    ``header_row``, or in ``header_rows`` rows from there, joined as ``Price / Unit`` where one heading is over several. Where the recipe has other
    names, ``columns={"item": "Item code"}`` says how the table writes them. A list in ``columns``
    names them from the left instead, with ``None`` for one that is not read. A merged cell gives its
    value to the first of its rows, and to all of them in ``repeated_columns``. Without lines, an
    empty cell in these has the last value above it. Text in ``wrapped_columns`` can go on over
    several lines of a row.

    A table on each page is one of its own. ``continuation="repeated_header"`` joins the first one
    of a page to the last one of the page before when both have the same names, and
    ``"same_columns"`` when its columns are at the same places, also without names. ``stop_at``
    names the row where a table ends, in the same way as ``leave_out``.

    Rows can have the labels of their document too, such as the invoice number above the table. A
    field in ``header`` of ``rsp.source``, or one that ``labels`` names, is read as a label and not
    from a column. It repeats on every row, so adding it up is refused.

    ``pages`` holds numbers and ranges such as ``"2-5"`` or ``"3-"``. A tolerance, or an edge in
    ``crop=[left, top, right, bottom]``, is an ``int``, a ``Decimal`` or its text, and never a
    ``float``. See docs/pdf.md."""
    def rule(own: Any) -> Any:
        if not isinstance(own, Mapping):
            return own
        listed = {
            key: list(own[key])
            for key in ("text", "below", "above", "right_of", "left_of")
            if own.get(key) is not None and not isinstance(own[key], str)
        }
        boxes = {
            key: edges(own[key])
            for key in ("box", "area")
            if own.get(key) is not None
        }
        return {**own, **listed, **boxes}

    def exact(length: Any) -> Any:
        return str(length) if isinstance(length, Decimal) else length

    def edges(places: Sequence[Length] | None) -> list[Any] | None:
        return None if places is None else [exact(place) for place in places]

    return _file(path, "pdf", mode=mode, ocr=ocr, field_bboxes=field_bboxes, units=units,
                 header_row=header_row, header_rows=header_rows,
                 columns=None if columns is None else dict(columns) if isinstance(columns, Mapping) else list(columns),
                 repeated_columns=_names(repeated_columns),
                 wrapped_columns=_names(wrapped_columns), leave_out=_leave_out(leave_out),
                 pages=None if pages is None else list(pages), table_index=table_index,
                 crop=edges(crop), within_bbox=edges(within_bbox),
                 outside_bbox=edges(outside_bbox), vertical_strategy=vertical_strategy,
                 horizontal_strategy=horizontal_strategy,
                 explicit_vertical_lines=edges(explicit_vertical_lines),
                 explicit_horizontal_lines=edges(explicit_horizontal_lines),
                 continuation=continuation, stop_at=_leave_out(stop_at),
                 labels=None if labels is None else {name: rule(own) for name, own in labels.items()},
                 starts_at=starts_at,
                 snap_tolerance=exact(snap_tolerance),
                 join_tolerance=exact(join_tolerance),
                 intersection_tolerance=exact(intersection_tolerance),
                 edge_min_length=exact(edge_min_length), date_format=date_format,
                 timestamp_format=timestamp_format, timezone=timezone,
                 number_format=number_format)


def parquet(path: Files, *, date_format: DateFormat | None = None,
            timestamp_format: DateFormat | None = None,
            timezone: DateFormat | None = None,
            number_format: NumberFormat | None = None) -> dict[str, Any]:
    """Read a local Parquet file. Formats apply to fields stored as text.

    Experimental: the release checks do not run it on the installed wheel. The whole
    file is held in memory, twice while it is decoded, and the decoder's own buffers
    count toward no limit. See docs/support.md."""
    return _file(path, "parquet", date_format=date_format, timestamp_format=timestamp_format,
                 timezone=timezone, number_format=number_format)


def arrow(path: Files, *, date_format: DateFormat | None = None,
          timestamp_format: DateFormat | None = None,
          timezone: DateFormat | None = None,
          number_format: NumberFormat | None = None) -> dict[str, Any]:
    """Read a local Arrow IPC file or stream. Formats apply to fields stored as text.

    Experimental: the release checks do not run it on the installed wheel. The whole
    file is held in memory. See docs/support.md."""
    return _file(path, "arrow", date_format=date_format, timestamp_format=timestamp_format,
                 timezone=timezone, number_format=number_format)


@contextmanager
def arrow_table(table: Any, *, directory: Path | None = None,
                date_format: DateFormat | None = None,
                timestamp_format: DateFormat | None = None,
                timezone: DateFormat | None = None,
                number_format: NumberFormat | None = None) -> Iterator[dict[str, Any]]:
    """Bind a PyArrow table or a pandas or Polars DataFrame for the lifetime of the context.

    Experimental: the release checks do not install PyArrow, so they do not run it.

    Requires PyArrow. A temporary IPC snapshot is written under `directory`, which
    must be in an allowed read root when the run supplies an explicit policy. The
    table is held in memory while it is written, and the snapshot is read back under
    the Arrow limits in docs/support.md. See docs/support.md.
    """
    import pyarrow as pa

    if not isinstance(table, pa.Table):
        if hasattr(table, "to_arrow"):
            table = table.to_arrow()
        elif hasattr(table, "__arrow_c_stream__"):
            table = pa.table(table)
        else:
            table = pa.Table.from_pandas(table, preserve_index=False)
    with TemporaryDirectory(dir=directory) as folder:
        path = LocalPath(folder) / "table.arrow"
        with pa.OSFile(str(path), "wb") as sink, pa.ipc.new_file(sink, table.schema) as writer:
            writer.write_table(table, max_chunksize=512)
        yield arrow(path, date_format=date_format, timestamp_format=timestamp_format,
                    timezone=timezone, number_format=number_format)


def postgres(socket: Path, *, database: str, user: str, table: str,
             schema: str = "public", timezone: DateFormat | None = None, sslmode: str | None = None,
             password_env: str | None = None) -> dict[str, Any]:
    """Bind a PostgreSQL table by Unix socket path or PostgreSQL URI.

    TCP connections require an explicit database target allowlist. Use
    ``password_env`` to name an environment variable that holds the password.
    """
    return _file(socket, "postgres", database=database, user=user, schema=schema, table=table,
                 timezone=timezone, sslmode=sslmode, password_env=password_env)


def snowflake(config: Path, *, profile: str, database: str, table: str,
              schema: str = "PUBLIC") -> dict[str, Any]:
    """Bind a Snowflake table through a named profile in an external TOML file."""
    return _file(config, "snowflake", profile=profile, database=database, schema=schema, table=table)
