"""Iresiphi: source-preserving local recipes over the shared Rust core.

Rust owns validation, planning, serialization, execution and diagnostics. This
package is a thin layer over opaque handles:

* ``recipe`` — write one from records (``Record``, ``source``), lookups and
  expressions, and ``output`` tables. See ``iresiphi.authoring``.
* ``Recipe`` — a validated recipe, as ``recipe`` returns it. Or load one from a
  ``.iresiphi`` document or from plain data built with ``iresiphi.build``; ``to_json`` writes the compact document
  Rust writes, ``save`` writes the same document readable in Git, and ``hash`` is the same canonical SHA-256.
* ``inspect`` — says what a file holds before there is a recipe for it: its tables and
  columns, the types that read each column, and whether a key is unique.
* ``run`` (or ``ExecutionContext.run``) — executes over the files you name with
  ``json``, ``csv``, ``xlsx`` and ``sqlite``, with the interpreter released, and
  returns a ``RunResult``. It reads those files and writes to ``destination``, and
  nothing else, unless you pass a ``policy`` with other roots. Failures raise ``IresiphiError``;
  cancellation raises ``RunCancelled``; Ctrl-C raises ``RunInterrupted`` (a
  ``KeyboardInterrupt``). Each carries the run report.
* ``RunResult`` — ``rows(output)`` iterates over copied rows, and ``batches`` over
  lists of at most 8192 of them. Values are exact Python values: ``int``, ``decimal.Decimal``, ``datetime.date``,
  ``str``, ``bool`` and ``None``. Use ``close()`` or ``with``; access after close
  raises ``HandleClosedError`` (code ``HANDLE_CLOSED``), repeated close is
  harmless, and values already returned stay valid.
"""

import os
from copy import deepcopy

from . import build
from . import _native
from .authoring import (
    Expr, Field, Output, Record, allocate, boolean, case, coalesce, constant, count, date, decimal, graduated, in_month, in_period, in_range,
    integer, join_text, month, output, period, population, recipe, source, stack, status, text, timestamp, valid_on, window,
)
from .build import policy
from .files import (
    FieldLocation, FieldLocations, LabelRule, PageContent, PageGroup, PdfPages, ProposedLabel, arrow, arrow_table, csv, json, ndjson, parquet, pdf, postgres, snowflake, sqlite, xlsx,
)
from .errors import HandleClosedError, IresiphiError, RunCancelled, RunInterrupted

__all__ = [
    # Writing a recipe
    "Record",
    "text",
    "decimal",
    "integer",
    "boolean",
    "date",
    "timestamp",
    "month",
    "period",
    "source",
    "population",
    "valid_on",
    "in_range",
    "in_month",
    "in_period",
    "count",
    "status",
    "constant",
    "coalesce",
    "join_text",
    "case",
    "allocate",
    "graduated",
    "output",
    "stack",
    "window",
    "recipe",
    "Field",
    "Expr",
    "Output",
    # Running one
    "json",
    "ndjson",
    "arrow",
    "arrow_table",
    "parquet",
    "postgres",
    "snowflake",
    "csv",
    "xlsx",
    "sqlite",
    "pdf",
    "FieldLocation",
    "FieldLocations",
    "LabelRule",
    "PageContent",
    "PageGroup",
    "PdfPages",
    "ProposedLabel",
    "policy",
    "inspect",
    "Recipe",
    "Pipeline",
    "plan",
    "Catalog",
    "ExecutionContext",
    "RunResult",
    "CancellationToken",
    "IresiphiError",
    "HandleClosedError",
    "RunCancelled",
    "RunInterrupted",
    "build",
    "validate",
    "explain",
    "run",
    "load",
    "save",
    "read_bundle",
    "cleanup_staging",
    "from_tagged",
    "FORMAT_VERSION",
    "MAX_BATCH_ROWS",
]

__version__ = _native.__version__
FORMAT_VERSION = _native.FORMAT_VERSION
MAX_BATCH_ROWS = _native.MAX_BATCH_ROWS

Recipe = _native.Recipe
Catalog = _native.Catalog
ExecutionContext = _native.ExecutionContext
RunResult = _native.RunResult
CancellationToken = _native.CancellationToken
read_bundle = _native.read_bundle
cleanup_staging = _native.cleanup_staging
from_tagged = _native.from_tagged


def inspect(file, *, key=(), policy=None, layout=False):
    """What ``file`` holds, for writing a recipe that reads it::

        found = rsp.inspect(rsp.csv("lines.csv"), key=["invoice", "line"])
        for column in found["tables"][0]["columns"]:
            print(column["name"], column["reads_as"])

    Leave out the ``sheet`` of a workbook or the ``table`` of a database to look at all of
    them. ``reads_as`` lists every type that reads all values of a column, the likeliest
    first, with the options the file then needs. Several can fit, and nothing is chosen for
    you. ``key`` is a column, or a list of them, to check for being unique. ``notes`` are
    the rows and columns that a run would refuse or might misread.

    Of PDF files it also says what the ``pages`` are: how large, and whether each has text that
    can be read or only images, as a scan has. With ``mode="document"`` it proposes ``labels``.

    Set ``layout=True`` to include a PDF's bounding boxes. Pass the report to
    ``iresiphi.pdf_layout.html`` to view the boxes and draw extraction areas.

    The report has no values of the file, unless ``policy`` sets ``diagnostic_values``.
    Each column then has ``samples``."""
    return _native.inspect(file, build._list(key), policy, layout)


def load(path):
    """Open a saved ``.iresiphi`` document. Rust validates it fully before return."""
    with open(os.fspath(path), "r", encoding="utf-8") as handle:
        return Recipe.from_json(handle.read())


def save(recipe, path):
    """Write ``recipe`` as a new ``.iresiphi`` file, as ``recipe.save(path)`` does."""
    recipe.save(path)


def validate(recipe, bindings=None, policy=None, data_checks="none"):
    """Validation report: static, or bound with ``data_checks`` ``none``/``full``."""
    return recipe.validate(bindings, policy, data_checks)


def explain(recipe, bindings=None, policy=None):
    return recipe.explain(bindings, policy)


def run(recipe, bindings, policy=None, cancel=None, destination=None, *, bundle_format="csv"):
    """Run ``recipe`` over ``bindings``, which gives each source's file by the source's name::

        with rsp.run(recipe, {"lines": rsp.csv("lines.csv")}) as result:
            for row in result.rows("review"):
                print(row)

    ``destination`` writes the outputs to a new directory, which ``read_bundle`` reads,
    instead of keeping them in the result. Set ``bundle_format`` to ``"parquet"`` or
    ``"arrow"`` for typed columnar tables. Without a ``policy`` that lists roots, the run
    reads the files in ``bindings`` and writes to ``destination``, and nothing else."""
    return ExecutionContext().run(recipe, bindings, policy, cancel=cancel,
                                  destination=destination, bundle_format=bundle_format)


class Pipeline:
    """Deferred recipe, bindings and policy; no sources open until collect/run.

    Each execution observes current sources. collect retains its results;
    run(destination) writes rows to the bundle as they are produced and keeps
    none. Both currently hold source rows in memory while they run.
    """

    def __init__(self, recipe, bindings, policy=None):
        self._recipe = Recipe.from_json(recipe.to_json())
        self._bindings = deepcopy(bindings)
        self._policy = deepcopy(policy)

    def explain(self):
        return self._recipe.explain(self._bindings, self._policy)

    def collect(self, cancel=None):
        return run(self._recipe, self._bindings, self._policy, cancel=cancel)

    def run(self, destination, cancel=None, *, bundle_format="csv"):
        return run(self._recipe, self._bindings, self._policy,
                   cancel=cancel, destination=destination, bundle_format=bundle_format)


def plan(recipe, bindings, policy=None):
    """Bind a recipe without source access or execution."""
    return Pipeline(recipe, bindings, policy)
