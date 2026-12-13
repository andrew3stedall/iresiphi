"""Name the file each source is read from, by its type.

Pass them to ``iresiphi.run`` by source name::

    rsp.run(recipe, {"lines": rsp.json("invoices.json"), "rates": rsp.csv("rates.csv")})

A relative path is taken from the current directory when it is named here.
"""
from __future__ import annotations

import os
from collections.abc import Mapping, Sequence
from typing import Any

from . import build as b

type Path = str | os.PathLike[str]


def _file(path: Path, adapter: str, **settings: Any) -> dict[str, Any]:
    return b.binding(os.path.abspath(path), adapter,
                     **{name: value for name, value in settings.items() if value is not None})


def json(path: Path) -> dict[str, Any]:
    """A JSON file. The recipe's source says where its rows are."""
    return _file(path, "json")


def ndjson(path: Path) -> dict[str, Any]:
    """An NDJSON file: one JSON value on each line, and each line is a row."""
    return _file(path, "ndjson")


def csv(path: Path, *, delimiter: str | None = None, quote: str | None = None,
        null_tokens: str | Sequence[str] | None = None) -> dict[str, Any]:
    r"""A CSV file with one header row, read as UTF-8.

    An empty cell is a missing value, except in a text field, where it is empty text.
    ``null_tokens`` are the cells that mean a missing value in any field, instead of
    ``\N``. Include ``""`` when blank text is missing too."""
    return _file(path, "csv", delimiter=delimiter, quote=quote,
                 null_tokens=None if null_tokens is None else b._list(null_tokens))


def xlsx(path: Path, *, sheet: str, header_row: int = 1,
         decimal_quantization: Mapping[str, Mapping[str, Any]] | None = None,
         excel_dates: str | Sequence[str] | None = None) -> dict[str, Any]:
    """One sheet of an Excel workbook, with its column names in ``header_row``.

    Excel stores numbers as binary, so a decimal field read from numeric cells needs an
    entry such as ``{"amount": {"scale": 2, "rounding": "half_even"}}``. ``excel_dates``
    lists the date fields stored as Excel dates and not as text."""
    return _file(path, "xlsx", sheet=sheet, header_row=header_row,
                 decimal_quantization=None if decimal_quantization is None else dict(decimal_quantization),
                 excel_dates=None if excel_dates is None else b._list(excel_dates))


def sqlite(path: Path, *, table: str) -> dict[str, Any]:
    """One table or view of a SQLite database."""
    return _file(path, "sqlite", table=table)
