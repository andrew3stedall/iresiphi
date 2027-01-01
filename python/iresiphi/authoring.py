"""Write a recipe as records, lookups and expressions.

Everything here is exported from ``iresiphi``. A ``Record`` names the fields one row
holds, ``source`` gives rows of it, ``.lookup()`` and ``.details()`` reach related rows,
and ``output`` and ``recipe`` assemble the result. docs/authoring.md is the guide.

This layer only builds documents. It compiles to the same ``.iresiphi`` format 0.1 as
``iresiphi.build``, and Rust validates and runs the result. A mistake that can be seen
while the recipe is written raises ``TypeError``, ``ValueError`` or ``AttributeError``
on the line that holds it.
"""
from __future__ import annotations

import datetime
import difflib
from collections.abc import Callable, Iterable, Mapping, Sequence
from dataclasses import dataclass
from decimal import Decimal
from typing import TYPE_CHECKING, Any, NoReturn, overload

from . import build as b
from ._native import Recipe
from .errors import IresiphiError

type Constant = str | int | Decimal | datetime.date | datetime.datetime | bool
"""A value written into the recipe. Floats and naive datetimes are refused."""

type On = Mapping[str, Expr] | Sequence[tuple[str | Expr, Expr]]
"""What rows match on: each target field and its value, or pairs of a target's key and its value."""

_NUMBERS = ("decimal", "int64")
_ROUNDINGS = ("half_even", "toward_zero", "ceiling", "away_from_zero", "half_away_from_zero")
# How this module's vocabulary names each type of the recipe format.
_KINDS = {"string": "text", "int64": "integer"}


# ---------------------------------------------------------------- which row a value belongs to

@dataclass(frozen=True, eq=False)
class _Source:
    """A declared source, or a population when it has ``recipients``."""

    id: str
    record: type[Record]
    declared: dict[str, Any]
    recipients: _Source | None = None
    periods: _Source | None = None  # the source a population reads its months from


@dataclass(frozen=True)
class _Relationship:
    declared: dict[str, Any]
    origin: _Source
    target: _Source
    uses: tuple[_Relationship, ...]  # lookups its keys are read through
    complete: bool

    @property
    def id(self) -> str:
        return self.declared["id"]


@dataclass(frozen=True)
class _Scope:
    """The rows a value is computed for: one value for each of them."""

    name: str
    of: _Source | Output
    through: _Relationship | None = None  # set for detail rows
    parent: _Scope | None = None  # the rows that totals of these rows belong to

    def is_group_of(self, rows: _Scope) -> bool:
        return rows.parent == self and rows.through is None


def _suggest(name: str, known: Iterable[str]) -> str:
    known = list(known)
    close = difflib.get_close_matches(name, known, 1)
    return f"; did you mean {close[0]!r}?" if close else f"; it has {', '.join(known)}"


def _mapping(given: object, what: str, write: str) -> None:
    if not isinstance(given, Mapping):
        raise TypeError(f"{what} takes a dictionary such as {write}, not {given!r}")


def _known_fields(names: Iterable[str], record: type[Record], owner: str) -> None:
    for name in names:
        if not isinstance(name, str):
            raise TypeError(f"fields are given by name, and {name!r} is not a name; write it as text")
        if name not in record._fields:
            raise TypeError(f"{owner} has no field {name!r}{_suggest(name, record._fields)}")


# ---------------------------------------------------------------- values

class Expr:
    """A value a recipe computes for each row.

    Combine values with ``+ - *``, ``-value`` and ``abs(value)``, divide with ``.divide()``,
    compare with ``== != < <= > >=`` and join conditions with ``& | ~``. Constants stand
    beside values as they are."""

    def __init__(self, kind: str, declared: dict[str, Any], text: str, scope: _Scope | None = None,
                 uses: tuple[_Relationship, ...] = ()):
        self._kind, self._declared, self._text = kind, declared, text
        self._scope, self._uses = scope, uses

    # -- arithmetic ----------------------------------------------------------

    def __add__(self, other: Expr | int | Decimal) -> Expr: return self._number(b.add, "+", other)
    def __sub__(self, other: Expr | int | Decimal) -> Expr: return self._number(b.subtract, "-", other)
    def __mul__(self, other: Expr | int | Decimal) -> Expr: return self._number(b.multiply, "*", other)
    def __radd__(self, other: int | Decimal) -> Expr: return self._operand(other) + self
    def __rsub__(self, other: int | Decimal) -> Expr: return self._operand(other) - self
    def __rmul__(self, other: int | Decimal) -> Expr: return self._operand(other) * self

    def __neg__(self) -> Expr:
        """The same size with the other sign."""
        return self._signed(self._zero("-") - self, f"-({self})")

    def __abs__(self) -> Expr:
        """The size without the sign, such as a variance in either direction."""
        zero = self._zero("abs")
        return self._signed(case(self < zero, zero - self, self), f"abs({self})")

    def __truediv__(self, other: object) -> NoReturn:
        raise TypeError(f"a division says how many decimal places it keeps; write {self}.divide({other!r}, scale=2)")

    def __rtruediv__(self, other: object) -> NoReturn:
        shown = f'Decimal("{other}")' if self._kind == "decimal" else repr(other)
        raise TypeError(f"a division says how many decimal places it keeps; write constant({shown}).divide({self}, scale=2)")

    def divide(self, other: Expr | int | Decimal, scale: int, rounding: str = "half_even",
               on_zero: str = "error") -> Expr:
        """This value over ``other``, as a decimal with ``scale`` decimal places.

        The exact quotient is rounded once, as ``round`` does. Dividing by zero fails the
        run; with ``on_zero="null"`` it gives a missing value."""
        _rounds(scale, rounding)
        if on_zero not in ("error", "null"):
            raise ValueError(f'on_zero is "error" or "null", not {on_zero!r}')
        if self._kind not in _NUMBERS:
            raise TypeError(f"cannot write {self}.divide(...): {self} is {_kind(self)}, not a number")
        right = self._operand(other)
        return self._beside(lambda above, below: b.divide(above, below, scale, rounding, on_zero),
                            f"{self}.divide({right}, scale={scale})", right, "decimal")

    def round(self, scale: int, rounding: str = "half_even") -> Expr:
        """Round to ``scale`` decimal places.

        An exact half goes to the even digit, so 0.125 becomes 0.12. With
        ``"half_away_from_zero"``, which is how many invoices round, it becomes 0.13. The
        other values of ``rounding`` round in one direction: ``"toward_zero"``,
        ``"ceiling"`` and ``"away_from_zero"``, with which 0.121 becomes 0.13."""
        if self._kind != "decimal":
            raise TypeError(f"{self} is {_kind(self)}; only a decimal is rounded")
        _rounds(scale, rounding)
        return self._with("decimal", b.quantize(self._declared, scale, rounding), f"{self}.round({scale})")

    # -- comparisons and conditions ------------------------------------------

    def __eq__(self, other: Expr | Constant) -> Expr:  # type: ignore[override]
        return self._compare(b.equal, "==", other)

    def __ne__(self, other: Expr | Constant) -> Expr:  # type: ignore[override]
        return ~(self == other)

    def __lt__(self, other: Expr | Constant) -> Expr: return self._compare(b.less, "<", other)
    def __le__(self, other: Expr | Constant) -> Expr: return self._compare(b.less_equal, "<=", other)
    def __gt__(self, other: Expr | Constant) -> Expr: return self._operand(other) < self
    def __ge__(self, other: Expr | Constant) -> Expr: return self._operand(other) <= self
    def __and__(self, other: Expr) -> Expr: return self._join(b.and_, "&", other)
    def __or__(self, other: Expr) -> Expr: return self._join(b.or_, "|", other)
    # `a > 1 & b > 1` first asks for `1 & b`.
    def __rand__(self, other: object) -> NoReturn: _condition(other, "&"); raise AssertionError
    def __ror__(self, other: object) -> NoReturn: _condition(other, "|"); raise AssertionError

    def __invert__(self) -> Expr:
        _condition(self, "~")
        return self._with("boolean", b.not_(self._declared), f"~({self})")

    def is_in(self, values: Iterable[Expr | Constant]) -> Expr:
        """Whether this value equals one of ``values``, such as ``line.code.is_in(["A", "B"])``."""
        if isinstance(values, (str, Expr)):
            raise TypeError(f"{self}.is_in() takes a list of values, not {values!r}; write .is_in([{values!r}])")
        listed = [self._operand(value) for value in values]
        if not listed:
            raise TypeError(f"{self}.is_in() needs at least one value")

        def any_of(matches: list[Expr]) -> Expr:
            # In halves, because a document may nest only so deep.
            half = len(matches) // 2
            return any_of(matches[:half]) | any_of(matches[half:]) if half else matches[0]
        found = any_of([self == value for value in listed])
        return Expr("boolean", found._declared, f"{self}.is_in([{', '.join(map(str, listed))}])", found._scope, found._uses)

    def is_null(self) -> Expr:
        """Whether the value is missing."""
        return self._with("boolean", b.is_null(self._declared), f"{self}.is_null()")

    __hash__ = object.__hash__

    def __bool__(self) -> NoReturn:
        raise TypeError(f"{self} has no value until the recipe runs; join conditions with & and |, "
                        "negate with ~, ask for one of several values with .is_in([...]), "
                        "and put each comparison in parentheses")

    # -- text ----------------------------------------------------------------

    def trim(self) -> Expr:
        """The text without the spaces, tabs and line ends at either end."""
        return self._as_text("trim()", b.trim)

    def upper(self) -> Expr:
        """The text in capital letters."""
        return self._as_text("upper()", b.upper)

    def lower(self) -> Expr:
        """The text in small letters."""
        return self._as_text("lower()", b.lower)

    def slice(self, start: int, end: int | None = None) -> Expr:
        """The characters from ``start`` up to but not including ``end``, as ``text[start:end]``.

        Both count from 0, or back from the end of the text when negative, so
        ``.slice(0, 3)`` is the first three characters and ``.slice(-4)`` the last four."""
        for name, position in (("start", start), ("end", end)):
            if not _whole(position) and not (name == "end" and position is None):
                raise TypeError(f"{name} is a whole number of characters, not {position!r}")
        shown = f"slice({start})" if end is None else f"slice({start}, {end})"
        return self._as_text(shown, b.slice, start, end)

    def part(self, separator: str, index: int) -> Expr:
        """One of the parts between separators, such as ``.part("-", 0)`` for the first.

        Parts count from 0, or back from the last when negative. A text without that
        part gives null."""
        if not _whole(index):
            raise TypeError(f"index is the whole number of a part, where 0 is the first, not {index!r}")
        return self._as_text(f"part({separator!r}, {index})", b.part, _plain("separator", separator), index)

    def replace(self, old: str, new: str) -> Expr:
        """The text with every ``old`` in it replaced by ``new``. Neither is a pattern."""
        return self._as_text(f"replace({old!r}, {new!r})", b.replace, _plain("old", old), _plain("new", new, empty=True))

    def regex_match(self, pattern: str) -> Expr:
        """Whether any part of the text matches the literal regular expression."""
        return self._as_text(f"regex_match({pattern!r})", b.regex_match,
                             _plain("pattern", pattern, empty=True), kind="boolean")

    def regex_extract(self, pattern: str, group: int = 0) -> Expr:
        """Capture group from the first match, or null. Zero returns the whole match."""
        if not _whole(group) or group < 0:
            raise TypeError("group must be a nonnegative whole number")
        return self._as_text(f"regex_extract({pattern!r}, {group})", b.regex_extract,
                             _plain("pattern", pattern, empty=True), group)

    def regex_replace(self, pattern: str, replacement: str) -> Expr:
        """Replace the first regular-expression match with literal replacement text."""
        return self._as_text(f"regex_replace({pattern!r}, {replacement!r})", b.regex_replace,
                             _plain("pattern", pattern, empty=True),
                             _plain("replacement", replacement, empty=True))

    def pad_start(self, length: int, fill: str) -> Expr:
        """The text made ``length`` characters long by putting ``fill`` before it.

        ``.pad_start(6, "0")`` makes ``"42"`` into ``"000042"``. A longer text is unchanged."""
        return self._pad("pad_start", length, fill, "start")

    def pad_end(self, length: int, fill: str) -> Expr:
        """The text made ``length`` characters long by putting ``fill`` after it."""
        return self._pad("pad_end", length, fill, "end")

    # -- dates ---------------------------------------------------------------

    def add_days(self, days: Expr | int) -> Expr:
        """The date ``days`` later, or earlier when negative.

        ``days`` can be a value of each row, such as a customer's payment terms."""
        return self._moved("add_days", b.add_days, "days", days)

    def add_months(self, months: Expr | int) -> Expr:
        """The same day of the month ``months`` later, or earlier when negative.

        A month too short to have that day gives its last day, so a month after
        31 January is 28 or 29 February."""
        return self._moved("add_months", b.add_months, "months", months)

    def days_since(self, earlier: Expr | datetime.date) -> Expr:
        """How many days this date is after ``earlier``, as an integer. Negative when it is before."""
        if self._kind != "date":
            raise TypeError(f"cannot write {self}.days_since(...): {self} is {_kind(self)}, not a date")
        start = self._operand(earlier)
        return self._beside(lambda end, start: b.days_between(start, end), f"{self}.days_since({start})", start, "int64")

    def add_seconds(self, seconds: Expr | int) -> Expr:
        """The UTC timestamp ``seconds`` later, or earlier when negative."""
        if self._kind != "timestamp":
            raise TypeError(f"cannot write {self}.add_seconds(...): {self} is {_kind(self)}, not a timestamp")
        if not isinstance(seconds, Expr) and not _whole(seconds):
            raise TypeError(f"seconds is a whole number or an integer value, not {seconds!r}")
        by = seconds if isinstance(seconds, Expr) else _constant(seconds)
        if by._kind != "int64":
            raise TypeError(f"seconds is a whole number, and {by} is {_kind(by)}; convert it with .to_integer()")
        return Expr("timestamp", b.add_seconds(self._declared, by._declared),
                    f"{self}.add_seconds({by})", _same_rows(self, by), self._uses + by._uses)

    def seconds_since(self, earlier: Expr | datetime.datetime) -> Expr:
        """How many whole seconds this timestamp is after ``earlier``, as an integer."""
        if self._kind != "timestamp":
            raise TypeError(f"cannot write {self}.seconds_since(...): {self} is {_kind(self)}, not a timestamp")
        start = self._operand(earlier)
        return self._beside(lambda end, start: b.seconds_between(start, end),
                            f"{self}.seconds_since({start})", start, "int64")

    def year(self, timezone: str | None = None) -> Expr:
        """Calendar year of a date, or of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("year", b.year, timezone)

    def quarter(self, timezone: str | None = None) -> Expr:
        """Calendar quarter (1 to 4) of a date, or of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("quarter", b.quarter, timezone)

    def month(self, timezone: str | None = None) -> Expr:
        """Calendar month (1 to 12) of a date, or of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("month", b.month, timezone)

    def week(self, timezone: str | None = None) -> Expr:
        """ISO 8601 week number (1 to 53) of a date, or of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("week", b.week, timezone)

    def day(self, timezone: str | None = None) -> Expr:
        """Day of month (1 to 31) of a date, or of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("day", b.day, timezone)

    def day_of_week(self, timezone: str | None = None) -> Expr:
        """ISO 8601 day of week (1 = Monday to 7 = Sunday) of a date or timestamp."""
        return self._date_part("day_of_week", b.day_of_week, timezone)

    def hour(self, timezone: str | None = None) -> Expr:
        """Hour of day (0 to 23) of a timestamp in ``timezone`` (UTC when omitted)."""
        return self._date_part("hour", b.hour, timezone, hour_only=True)

    def truncate(self, unit: str, timezone: str | None = None) -> Expr:
        """Truncate a date or timestamp to the start of ``unit``."""
        valid_units = ("year", "quarter", "month", "week", "day", "hour", "minute", "second")
        if unit not in valid_units:
            raise ValueError(f"truncate unit must be one of {', '.join(map(repr, valid_units))}, not {unit!r}")
        if self._kind not in ("date", "timestamp"):
            raise TypeError(f"cannot write {self}.truncate({unit!r}): {self} is {_kind(self)}, not a date or timestamp")
        if self._kind == "date":
            if unit in ("hour", "minute", "second"):
                raise TypeError(f"cannot truncate a calendar date to {unit!r}; only timestamps have sub-day units")
            if timezone is not None:
                raise TypeError("timezone applies only to timestamps; a calendar date has no time zone")
        elif timezone is not None:
            _plain("timezone", timezone)
        shown = f"{self}.truncate({unit!r})" if timezone is None else f"{self}.truncate({unit!r}, {timezone!r})"
        return self._with(self._kind, b.truncate(self._declared, unit, timezone), shown)

    # -- conversions ---------------------------------------------------------

    def to_text(self) -> Expr: return self._cast("string")
    def to_integer(self) -> Expr: return self._cast("int64")
    def to_decimal(self) -> Expr: return self._cast("decimal")

    def to_date(self, timezone: str | None = None) -> Expr:
        """Convert to a calendar date. Converting a timestamp requires an explicit ``timezone``."""
        if self._kind == "timestamp":
            if timezone is None:
                raise TypeError(
                    f"converting timestamp {self} to a calendar date requires an explicit timezone, "
                    "such as .to_date('UTC') or .to_date('America/New_York')"
                )
            _plain("timezone", timezone)
            return self._with("date", b.to_date(self._declared, timezone), f"{self}.to_date({timezone!r})")
        if timezone is not None:
            raise TypeError("timezone applies only when converting a timestamp with .to_date(timezone)")
        return self._cast("date")

    def to_timestamp(self, timezone: str | None = None) -> Expr:
        """Convert to a UTC timestamp. Converting a date requires an explicit ``timezone``."""
        if self._kind == "date":
            if timezone is None:
                raise TypeError(
                    f"converting calendar date {self} to a timestamp requires an explicit timezone, "
                    "such as .to_timestamp('UTC') or .to_timestamp('America/New_York')"
                )
            _plain("timezone", timezone)
            return self._with("timestamp", b.to_timestamp(self._declared, timezone), f"{self}.to_timestamp({timezone!r})")
        if timezone is not None:
            if self._kind != "string":
                raise TypeError("timezone applies only when converting a date or text to timestamp")
            _plain("timezone", timezone)
            return self._with("timestamp", b.to_timestamp(self._declared, timezone), f"{self}.to_timestamp({timezone!r})")
        return self._cast("timestamp")

    def to_boolean(self) -> Expr: return self._cast("boolean")

    # -- totals --------------------------------------------------------------

    def sum(self, where: Expr | None = None, *, per_line: bool = False) -> Expr:
        """Add this value up over detail rows, or over the rows of a group.

        ``where`` picks the rows that count toward this total only. Set ``per_line=True``
        when the charge applies once per row of an output, even if it uses a lookup."""
        if self._kind not in _NUMBERS:
            raise TypeError(f"{self} is {_kind(self)}, not a number to sum")
        if not isinstance(per_line, bool):
            raise TypeError("per_line must be a boolean")
        return _total("sum", self, self._scope, where, per_line=per_line)

    def min(self, where: Expr | None = None) -> Expr:
        """The smallest value over detail rows, or over the rows of a group."""
        return _total("min", self, self._scope, where)

    def max(self, where: Expr | None = None) -> Expr:
        """The largest value over detail rows, or over the rows of a group."""
        return _total("max", self, self._scope, where)

    def median(self, *, scale: int, interpolation: str = "linear",
               rounding: str = "half_even", where: Expr | None = None) -> Expr:
        """Reduce to the middle value using exact rank interpolation."""
        return self._order_statistic("median", None, scale, interpolation, rounding, where)

    def percentile(self, fraction: Decimal | str, *, scale: int, interpolation: str = "linear",
                   rounding: str = "half_even", where: Expr | None = None) -> Expr:
        """Reduce to the given exact fraction of the sorted non-null values."""
        if not isinstance(fraction, (Decimal, str)):
            raise TypeError("percentile fraction must be exact decimal text or Decimal")
        return self._order_statistic("percentile", b.tagged(Decimal(fraction)), scale, interpolation, rounding, where)

    def _order_statistic(self, function, fraction, scale, interpolation, rounding, where) -> Expr:
        if self._kind not in _NUMBERS:
            raise TypeError(f"{self} is {_kind(self)}, not numeric")
        options = {"scale": scale, "interpolation": interpolation, "rounding": rounding}
        if fraction is not None:
            options["fraction"] = fraction
        return _total(function, self, self._scope, where, order_statistic=options)

    def count_distinct(self, where: Expr | None = None) -> Expr:
        """How many different values there are over detail rows, or over the rows of a group.

        A null is not counted. Decimals that differ only in trailing zeros, such as
        ``10.5`` and ``10.50``, are one value."""
        return _total("count_distinct", self, self._scope, where)

    def average(self, scale: int, rounding: str = "half_even", where: Expr | None = None) -> Expr:
        """The mean over detail rows, or over the rows of a group, with ``scale`` decimal places.

        It is the sum divided by the count of values that are not null, and the recipe
        holds it that way. Rows without a value are left out, and with none it is null."""
        if self._kind not in _NUMBERS:
            raise TypeError(f"{self} is {_kind(self)}, not a number to average")
        counted = count(self, where)
        if self._kind == "decimal":
            counted = counted.to_decimal()
        mean = self.sum(where).divide(counted, scale, rounding, on_zero="null")
        return Expr(mean._kind, mean._declared, f"{self}.average(scale={scale})", mean._scope, mean._uses)

    def single(self) -> Expr:
        """The one value every row of a group shares. The run fails if they differ.

        Use it for a value read through a lookup, which is context and not added up."""
        if self._scope is not None and self._scope.through is not None:
            raise TypeError(f"{self}.single() works on the rows of a group; use min() or max() over detail rows")
        return _total("min", self, self._scope, None, context=True)

    # -- internals -----------------------------------------------------------

    def _with(self, kind: str, declared: dict[str, Any], text: str) -> Expr:
        return Expr(kind, declared, text, self._scope, self._uses)

    def _cast(self, kind: str) -> Expr:
        return self._with(kind, b.cast(self._declared, {"kind": kind}), f"{self}.to_{_KINDS.get(kind, kind)}()")

    def _as_text(self, call: str, build: Callable[..., dict[str, Any]], *given: object, kind: str = "string") -> Expr:
        if self._kind != "string":
            raise TypeError(f"cannot write {self}.{call}: {self} is {_kind(self)}, not text; "
                            "convert it with .to_text()")
        return self._with(kind, build(self._declared, *given), f"{self}.{call}")

    def _date_part(self, name: str, build: Callable[..., dict[str, Any]],
                   timezone: str | None, hour_only: bool = False) -> Expr:
        if hour_only:
            if self._kind != "timestamp":
                raise TypeError(f"cannot write {self}.{name}(): {self} is {_kind(self)}, not a timestamp")
        elif self._kind not in ("date", "timestamp"):
            raise TypeError(f"cannot write {self}.{name}(): {self} is {_kind(self)}, not a date or timestamp")
        if self._kind == "date" and timezone is not None:
            raise TypeError("timezone applies only to timestamps; a calendar date has no time zone")
        if timezone is not None:
            _plain("timezone", timezone)
        shown = f"{self}.{name}()" if timezone is None else f"{self}.{name}({timezone!r})"
        return self._with("int64", build(self._declared, timezone), shown)

    def _moved(self, method: str, build: Callable[[Any, Any], dict[str, Any]], name: str, count: Expr | int) -> Expr:
        if self._kind != "date":
            raise TypeError(f"cannot write {self}.{method}(...): {self} is {_kind(self)}, not a date; "
                            "convert text with .to_date()")
        if not isinstance(count, Expr) and not _whole(count):
            raise TypeError(f"{name} is a whole number or an integer value, not {count!r}")
        by = count if isinstance(count, Expr) else _constant(count)
        if by._kind != "int64":
            raise TypeError(f"{name} is a whole number, and {by} is {_kind(by)}; convert it with .to_integer()")
        return Expr("date", build(self._declared, by._declared), f"{self}.{method}({by})", _same_rows(self, by),
                    self._uses + by._uses)

    def _pad(self, method: str, length: int, fill: str, side: str) -> Expr:
        if not _whole(length) or not 1 <= length <= 1000:
            raise ValueError(f"length is a whole number of characters from 1 to 1000, not {length!r}")
        if len(_plain("fill", fill)) != 1:
            raise ValueError(f"fill is one character, not {fill!r}")
        return self._as_text(f"{method}({length}, {fill!r})", b.pad, length, fill, side)

    def _operand(self, other: Expr | Constant) -> Expr:
        if isinstance(other, Expr):
            return other
        if other is None:
            raise TypeError(f"use {self}.is_null() to ask whether a value is missing")
        if self._kind == "decimal" and type(other) is int:
            other = Decimal(other)  # exact, and the only type that could be meant
        return _constant(other)

    def _pair(self, build: Callable[[Any, Any], dict[str, Any]], sign: str, other: Expr | Constant,
              kind: str) -> Expr:
        right = self._operand(other)
        return self._beside(build, f"{self} {sign} {right}", right, kind)

    def _beside(self, build: Callable[[Any, Any], dict[str, Any]], text: str, right: Expr, kind: str) -> Expr:
        if right._kind != self._kind:
            mixed = {self._kind, right._kind} == set(_NUMBERS)
            raise TypeError(f"cannot write {text}: {self} is {_kind(self)}, but {right} is {_kind(right)}"
                            + ("; convert the integer with .to_decimal()" if mixed else ""))
        return Expr(kind, build(self._declared, right._declared), text, _same_rows(self, right),
                    self._uses + right._uses)

    def _zero(self, what: str) -> Expr:
        if self._kind not in _NUMBERS:
            raise TypeError(f"cannot write {what}({self}): {self} is {_kind(self)}, not a number")
        return self._operand(0)

    def _signed(self, value: Expr, text: str) -> Expr:
        return Expr(self._kind, value._declared, text, self._scope, self._uses)

    def _number(self, build: Callable[[Any, Any], dict[str, Any]], sign: str, other: Expr | int | Decimal) -> Expr:
        if self._kind not in _NUMBERS:
            hint = (
                "; use .add_days(), .add_months() or .days_since()"
                if self._kind == "date"
                else "; use .add_seconds() or .seconds_since()"
                if self._kind == "timestamp"
                else ""
            )
            raise TypeError(f"cannot write {self} {sign} ...: {self} is {_kind(self)}, not a number{hint}")
        return self._pair(build, sign, other, self._kind)

    def _compare(self, build: Callable[[Any, Any], dict[str, Any]], sign: str, other: Expr | Constant) -> Expr:
        return self._pair(build, sign, other, "boolean")

    def _join(self, build: Callable[[Any, Any], dict[str, Any]], sign: str, other: Expr) -> Expr:
        _condition(self, sign)
        _condition(other, sign)
        return self._pair(build, sign, other, "boolean")

    def __repr__(self) -> str:
        return self._text if len(self._text) <= 80 else f"{self._text[:77]}..."


def _kind(value: Expr) -> str:
    return _KINDS.get(value._kind, value._kind)


def _constant(value: Constant) -> Expr:
    if isinstance(value, Field):
        raise TypeError(f"{value.name} is read from the record class; read it from rows, "
                        "which source() and .lookup() return")
    if isinstance(value, float):
        raise TypeError(f"the float {value!r} is not exact; write Decimal(\"{value!r}\")")
    try:
        declared = b.lit(value)
    except IresiphiError as error:
        raise TypeError(f"{value!r} cannot stand in a recipe: {error.message}") from None
    return Expr(declared["value"]["kind"], declared, str(value) if isinstance(value, Decimal) else repr(value))


def constant(value: Constant) -> Expr:
    """A constant as a value, for where no other value stands before it.

    ``constant(1).divide(line.quantity, scale=4)`` is one over each line's quantity. Write a
    decimal as a ``Decimal``."""
    return _constant(value)


def _whole(value: object) -> bool:
    return type(value) is int


def _plain(name: str, value: object, empty: bool = False) -> str:
    """``value``, which has to be text written into the recipe."""
    if not isinstance(value, str):
        raise TypeError(f"{name} is text written in the recipe, such as \"-\", not {value!r}")
    if not value and not empty:
        raise ValueError(f"{name} needs at least one character")
    return value


def _rounds(scale: object, rounding: object) -> None:
    """Refuse a number of decimal places or a rounding the format does not have."""
    if type(scale) is not int or not 0 <= scale <= 38:
        raise ValueError(f"scale is a whole number of decimal places from 0 to 38, not {scale!r}")
    if rounding not in _ROUNDINGS:
        raise ValueError(f"there is no rounding {rounding!r}; it is one of {', '.join(map(repr, _ROUNDINGS))}")


def _condition(value: object, where: str) -> None:
    if not isinstance(value, Expr) or value._kind != "boolean":
        raise TypeError(f"{where} takes a condition, and {value!r} is not one; "
                        "put each comparison in parentheses, as in (a > 1) & (b > 1)")


def _same_rows(*values: Expr) -> _Scope | None:
    """The rows that all of ``values`` belong to."""
    first: Expr | None = None
    for value in values:
        if value._scope is None:
            continue
        if first is None or first._scope is None or value._scope.is_group_of(first._scope):
            first = value  # a group's filter may read its keys beside its totals
        elif value._scope != first._scope and not first._scope.is_group_of(value._scope):
            hint = ""
            for one, other in ((first, value), (value, first)):
                if one._scope and one._scope.parent == other._scope:
                    hint = f"; total {one} first, such as {one}.sum()"
            if not hint and all(isinstance(rows.of, _Source) and rows.through is None
                                for rows in (first._scope, value._scope)):
                hint = f"; match them with .lookup(), and read {value} from the rows it returns"
            raise TypeError(f"cannot combine {first} and {value}: one is a value of each {first._scope.name} row, "
                            f"the other of each {value._scope.name} row{hint}")
    return first._scope if first is not None else None


_COUNTS = ("count_records", "count_non_null")


def _total(function: str, value: Expr | None, scope: _Scope | None, where: Expr | None,
           context: bool = False, order_statistic: dict[str, Any] | None = None, *, per_line: bool = False) -> Expr:
    text = f"{value}.{function}()"
    if scope is None or scope.parent is None:
        raise TypeError(f"{value} has one value per row, so there is nothing to total; "
                        "total .details() rows, or a column of another output")
    if function in _COUNTS:
        text = f"count({scope.name if value is None else value})"
    uses = value._uses if value is not None else ()
    if where is not None:
        _condition(where, "where")
        if where._scope not in (None, scope):
            raise TypeError(f"where reads {where}, which is not a value of each {scope.name} row")
        uses += where._uses
    kind = "int64" if function.startswith("count") else value._kind  # type: ignore[union-attr]
    reads = value._declared if value is not None else None
    condition = where._declared if where is not None else None
    if scope.through is None:
        if value is not None and not function.startswith("count") and not context and (repeats := _repeats(value)):
            if repeats == "window":
                raise TypeError(f"{value} comes from a window, whose columns are not totalled; total a column of the "
                                "output the window is over, or count the rows with count()")
            if repeats == "context" and per_line:
                raise TypeError(f"{value} already reduced a context value; sum the original charges by line")
            if not per_line:
                if function == "sum":
                    raise TypeError(f"{value} comes from a lookup, so rows may repeat part of its value. Use "
                                    ".sum(per_line=True) if the charge applies once per line, or sum at its original grain")
                raise TypeError(f"{value} comes from a lookup, so rows repeat it; read the one value they share with "
                                ".single(), or total it in an output of the rows it comes from")
        declared = {"op": "total", "function": function, "value": reads, "where": condition, "context": context}
        if per_line:
            declared["per_line"] = True
    else:
        if per_line:
            raise TypeError("per_line applies to a sum of output rows")
        for part in (value, where):
            if part is not None and part._uses:
                raise TypeError(f"a total over detail rows reads their own fields, and {part} reads a lookup or another "
                                f"total; make an output with one_row_per the {scope.through.target.id} source, "
                                "then total its column")
        plain = reads is not None and reads["op"] == "field"
        declared = b.aggregate(scope.through.id, function, reads["field"] if plain else None, condition,
                               None if plain else reads)
        uses += (scope.through,)
    if order_statistic is not None:
        declared["order_statistic"] = order_statistic
        kind = "decimal"
    return Expr(kind, declared, text, scope.parent, uses)


# What belongs to the row as soon as one of its parts does.
_OWNED_BY_ONE = ("multiply", "add_days", "add_months", "days_between", "add_seconds", "seconds_between")


def _repeats(value: Expr) -> str | None:
    """What a value of a finished output's rows is only read through, ``"lookup"`` or ``"window"``, if either."""
    assert value._scope is not None and isinstance(value._scope.of, Output)
    owner = _owner(value._declared, value._scope.of)
    return None if owner == "row" else owner


def _owner(declared: dict[str, Any], lines: Output | None) -> str | None:
    """Whether each row has a value of its own, ``"row"``, or repeats one from a ``"lookup"``.

    A ``"window"`` column cannot be added up either, and is told apart so that an error can say so.
    ``lines`` is the output whose columns ``declared`` reads, if any. The engine applies the
    same rule: a looked-up rate is repeated, but a quantity times that rate, or divided by it,
    belongs to the row. So do the days between a row's date and a looked-up one."""
    op = declared["op"]
    if op == "window_column":
        return "window"
    if op == "field":
        if lines is not None and declared["source"] == lines._id:
            if declared["field"] not in lines._columns:
                raise TypeError("a row's status is read by where= and filter=, not totalled; "
                                "count rows with count(lines, where=status(lines) == 'matched')")
            return _owner(lines._columns[declared["field"]]._declared, lines._summarises)
        return "lookup" if declared["path"] else "row"
    if op == "total" and declared["context"]:
        return "context"
    if op in ("aggregate", "total", "allocate"):
        return "row"
    if op == "divide":
        return _owner(declared["left"], lines) or _owner(declared["right"], lines)
    parts = [part for key, part in declared.items() if key != "condition"]
    parts = [p for part in parts for p in (part if isinstance(part, list) else [part])
             if isinstance(p, dict) and "op" in p]
    owners = {_owner(part, lines) for part in parts}
    if "row" in owners and op in _OWNED_BY_ONE:
        return "row"
    return next((owner for owner in ("window", "context", "lookup", "row") if owner in owners), None)


def count(what: Record | Output | Expr, where: Expr | None = None) -> Expr:
    """How many rows there are, or how many have a value.

    Pass ``.details()`` rows or another output to count its rows. Pass one of their
    values to count the rows where it is not null."""
    if isinstance(what, Expr):
        return _total("count_non_null", what, what._scope, where)
    if isinstance(what, Record) and (what._path or what._scope.through is None):
        raise TypeError("count() takes .details() rows, another output, or a value of either")
    return _total("count_records", None, what._scope, where)


def coalesce(value: Expr, *others: Expr | Constant) -> Expr:
    """The first of the values that is not null."""
    values = [value, *(value._operand(other) for other in others)]
    _one_kind("coalesce()", values)
    return Expr(value._kind, b.coalesce(*(v._declared for v in values)),
                f"coalesce({', '.join(map(str, values))})", _same_rows(*values), sum((v._uses for v in values), ()))


def join_text(values: Iterable[Expr | str], separator: str = "") -> Expr:
    """Text values one after another, with ``separator`` between them.

    ``join_text([line.region, line.code], "-")`` gives ``"EU-104"``. It is null when any of
    the values is, so give one that may be missing as ``coalesce(value, "")``."""
    if isinstance(values, (str, Expr)):
        raise TypeError(f"join_text() takes a list of values, not {values!r}; write join_text([{values!r}, ...])")
    listed = [value if isinstance(value, Expr) else _constant(value) for value in values]
    if not listed:
        raise TypeError("join_text() needs at least one value")
    for value in listed:
        if value._kind != "string":
            raise TypeError(f"join_text() joins text, and {value} is {_kind(value)}; convert it with .to_text()")
    between = f", {separator!r}" if _plain("separator", separator, empty=True) else ""
    return Expr("string", b.join_text(*(v._declared for v in listed), separator=separator),
                f"join_text([{', '.join(map(str, listed))}]{between})", _same_rows(*listed),
                sum((v._uses for v in listed), ()))


def case(when: Expr, then: Expr | Constant, otherwise: Expr | Constant) -> Expr:
    """``then`` where the condition ``when`` is true, and ``otherwise`` everywhere else."""
    _condition(when, "case()")
    like = then if isinstance(then, Expr) else otherwise if isinstance(otherwise, Expr) else _constant(then)
    branches = [like._operand(then), like._operand(otherwise)]
    _one_kind("case()", branches)
    return Expr(like._kind, b.case(when._declared, *(v._declared for v in branches)),
                f"case({when}, {branches[0]}, {branches[1]})", _same_rows(when, *branches),
                when._uses + branches[0]._uses + branches[1]._uses)


def _one_kind(what: str, values: Sequence[Expr]) -> None:
    for value in values[1:]:
        if value._kind != values[0]._kind:
            raise TypeError(f"{what} needs values of one type: {values[0]} is {_kind(values[0])}, "
                            f"but {value} is {_kind(value)}")


def status(rows: Output | None = None) -> Expr:
    """Whether a row resolved: ``"matched"``, ``"unmatched"``, ``"ambiguous"`` or ``"duplicate"``,
    and for a summary row ``"matched"``, ``"unresolved"`` or ``"incomplete"``.

    ``status(lines)`` is the status of each row of the output ``lines``, for use in ``where``.
    ``status()`` is the status of the row being written, for use in an output's ``filter``
    and in the columns of a summary.
    A grouped row is ``"unresolved"`` when any of its rows did not resolve, and otherwise
    ``"incomplete"`` when a total left out a null.
    ``status() != "matched"`` finds every row with a problem, whichever word it has. A word
    that a row cannot have finds none, and gives an ``IMPOSSIBLE_STATUS`` warning."""
    if rows is None:
        return Expr("string", {"op": "status"}, "status()")
    return Expr("string", b.ref(rows._id, "_status"), f"status({rows._id})", rows._scope)


def graduated(quantity: Expr, *, lower: Expr, upper: Expr, rate: Expr, bounds: str,
              scale: int, rounding: str = "half_even") -> Expr:
    """Charge each part of a quantity at the rate in its matched band."""
    scope = _same_rows(lower, upper, rate)
    relation = scope.through if scope is not None else None
    if relation is None or scope.parent != quantity._scope:
        raise TypeError("graduated bounds and rate must be detail fields of the quantity's row")
    for value in (quantity, lower, upper, rate):
        if value._kind not in _NUMBERS or value._declared["op"] != "field" or value._declared.get("path"):
            raise TypeError("graduated requires direct numeric quantity and band fields")
    declared = {"op": "graduated", "quantity": quantity._declared["field"],
                "relationship": relation.id, "lower": lower._declared["field"],
                "upper": upper._declared["field"], "rate": rate._declared["field"],
                "bounds": bounds, "scale": scale, "rounding": rounding}
    return Expr("decimal", declared, f"graduated({quantity})", quantity._scope, (relation,))


def allocate(quantity: Expr, *, by: Expr, scale: int, residual: str, among: Expr | None = None,
             null_weight: str | None = None, unallocated: str | None = None) -> Expr:
    """This population row's share of ``quantity``, in proportion to ``by``.

    ``quantity`` is read through a lookup, and the rows that find the same record share it.

    ``residual`` is ``"largest_remainder"``, whose shares add up exactly, or ``"report"``,
    which rounds each share and reports what is left. ``among`` picks the rows that take a
    share. ``null_weight="zero"`` and ``unallocated="report"`` replace errors for a missing
    weight and for a quantity nobody can take. The result is a column by itself."""
    if quantity._declared["op"] != "field" or len(quantity._declared["path"]) != 1:
        raise TypeError(f"allocate() shares out a field read through one lookup, and {quantity} is not one")
    if by._kind not in _NUMBERS:
        raise TypeError(f"by={by} is {_kind(by)}, not a number to share by")
    if among is not None:
        _condition(among, "among")
    via = quantity._uses[-1]
    parts = [quantity, by, *([among] if among is not None else [])]
    return Expr("decimal", {
        "op": "allocate", "quantity": (via.target.id, quantity._declared["field"]),
        "partition": via.target.record._grain, "via": via.id, "weight": by._declared, "scale": scale,
        "residual": residual, "recipient_filter": among._declared if among is not None else None,
        "null_weight": null_weight, "unallocated": unallocated,
    }, f"allocate({quantity})", _same_rows(*parts), sum((p._uses for p in parts), ()))


# ---------------------------------------------------------------- records

def _members(owner: type) -> dict[str, object]:
    """What ``owner`` declares or inherits, by name."""
    return {name: value for held_by in reversed(owner.__mro__) for name, value in vars(held_by).items()}


class Field:
    """A field declared on a ``Record``. Read from rows, it is the value each row holds."""

    def __init__(self, kind: str, path: str | None = None, nullable: bool = False, month: bool = False):
        self.kind, self.path, self.nullable, self.month = kind, path, nullable, month
        self.name = ""

    def __set_name__(self, owner: type, name: str) -> None:
        if name in ("lookup", "details") or name.startswith("_"):
            raise TypeError(f"{owner.__name__}.{name}: rows use that name themselves; "
                            "rename the field and give the original as path=")
        self.name = name

    def _name_in(self, owner: type) -> str:
        """The attribute of ``owner`` that holds this field. ``name`` is the last one that it was given,
        which may be of another record."""
        members = _members(owner)
        given = self.name  # read once: another thread may be giving the field another name
        if members.get(given) is self:
            return given
        return next((name for name, value in members.items() if value is self), given)

    @overload
    def __get__(self, rows: None, owner: type) -> Field: ...
    @overload
    def __get__(self, rows: Record, owner: type | None = None) -> Expr: ...
    def __get__(self, rows: Record | None, owner: type | None = None) -> Field | Expr:
        if rows is None:
            return self
        name = self._name_in(owner or type(rows))
        path = [step.id for step in rows._path]
        return Expr(self.kind, b.ref(rows._source.id, name, path),
                    f"{path[-1] if path else rows._source.id}.{name}", rows._scope, rows._path)


def text(path: str | None = None, nullable: bool = False) -> Field:
    """A text field. ``path`` is its column or JSON pointer when that differs from its name."""
    return Field("string", path, nullable)


def decimal(path: str | None = None, nullable: bool = False) -> Field:
    """An exact decimal field."""
    return Field("decimal", path, nullable)


def integer(path: str | None = None, nullable: bool = False) -> Field:
    """A whole-number field."""
    return Field("int64", path, nullable)


def boolean(path: str | None = None, nullable: bool = False) -> Field:
    """A true or false field."""
    return Field("boolean", path, nullable)


def date(path: str | None = None, nullable: bool = False) -> Field:
    """A calendar date field."""
    return Field("date", path, nullable)


def timestamp(path: str | None = None, nullable: bool = False) -> Field:
    """An exact UTC timestamp field."""
    return Field("timestamp", path, nullable)


def period() -> Field:
    """The period key of a population row."""
    return Field("string", month=True)


def month() -> Field:
    """The month of a ``population`` row, written ``YYYY-MM``."""
    return period()


_FIELD_FUNCTIONS = (text, decimal, integer, boolean, date, timestamp, period, month)


class Record:
    """What one row of a dataset holds. Subclass it and declare the fields::

        class Rate(rsp.Record, identity="id"):
            id = rsp.text()
            rate = rsp.decimal()
            end = rsp.date(nullable=True)

    ``identity`` names the fields that identify one record. ``grain`` names the fields
    that say what a record stands for, when those differ."""

    _identity: list[str] = []
    _grain: list[str] = []
    _fields: dict[str, Field] = {}
    _source: _Source
    _path: tuple[_Relationship, ...]
    _scope: _Scope

    def __init_subclass__(cls, identity: str | Sequence[str] | None = None,
                          grain: str | Sequence[str] | None = None) -> None:
        for name, value in vars(cls).items():
            if any(value is function for function in _FIELD_FUNCTIONS):
                raise TypeError(f"{cls.__name__}.{name} is the function {value.__name__}; "
                                f"call it, as in {name} = rsp.{value.__name__}()")
        own = {name: value for name, value in vars(cls).items() if isinstance(value, Field)}
        cls._fields = {**cls._fields, **own}
        # Reading rows.minimum gives only the field, not the name it was read by, so a field
        # has one name in a record. It may have another in another record. A plain class that
        # the record takes attributes from can hold fields too.
        names: dict[int, str] = {}
        for name, field in _members(cls).items():
            if not isinstance(field, Field):
                continue
            first = names.setdefault(id(field), name)
            if first != name:
                raise TypeError(f"{cls.__name__}.{name} is the same field as {first}, and a field reads one column; "
                                "make a field for each name, such as with one call of rsp.decimal() for each")
        if identity is not None:
            cls._identity = cls._grain = b._list(identity)
        if grain is not None:
            cls._grain = b._list(grain)
        _known_fields([*cls._identity, *cls._grain], cls, cls.__name__)

    def __init__(self) -> None:
        raise TypeError(f"{type(self).__name__} describes rows; get some with source() or population()")

    if not TYPE_CHECKING:  # so that type checkers still report a misspelled field
        def __getattr__(self, name):
            if name.startswith("_"):
                raise AttributeError(name)
            raise AttributeError(f"{type(self).__name__} has no field {name!r}{_suggest(name, self._fields)}")

    def __repr__(self) -> str:
        return f"<{type(self).__name__} rows of {self._path[-1].id if self._path else self._scope.name}>"

    def lookup[R: Record](self, target: R, *, on: On, when: When | Sequence[When] = (),
                          name: str | None = None, one_to_one: bool = False, strict: bool = False) -> R:
        """The one ``target`` row that matches this row.

        ``on`` maps each target field to the value it must equal. Where the target's side is
        calculated too, give pairs: ``on=[(prices.code.trim(), line.code.trim())]``.
        ``when`` adds conditions such as ``valid_on``. When no row matches, or several disagree, the
        values read from it are null and the row's status says why; ``strict`` fails the
        run instead. ``one_to_one`` also refuses to share a target row.

        The relationship is called ``<from>_<to>`` unless ``name`` is given. Name it when
        two lookups reach the same target, such as a billing and a shipping region."""
        step = self._relate(target, on, when, "one_to_one" if one_to_one else "many_to_one", name, strict=strict)
        return _rows(type(target), step.target, (*self._path, step), self._scope)

    def details[R: Record](self, target: R, *, on: On, when: When | Sequence[When] = (),
                           name: str | None = None, complete: bool = False) -> R:
        """Every ``target`` row that belongs to this row.

        There are many for each row, so total their values: ``details.amount.sum()`` or
        ``count(details)``. ``complete`` declares that the data leaves nothing out, so a
        population row without any has a sum of zero instead of null."""
        if self._path:
            raise TypeError(f"{self!r} is a looked-up row; take .details() of the rows the output is about")
        if complete and self._source.recipients is None:
            raise TypeError("complete applies to the rows of a population; "
                            "use coalesce(total, 0) to read a missing sum as zero")
        step = self._relate(target, on, when, "one_to_many", name, complete=complete)
        return _rows(type(target), step.target, (), _Scope(step.target.id, step.target, step, self._scope))

    def _relate(self, target: Record, on: On, when: When | Sequence[When], cardinality: str,
                name: str | None, strict: bool = False, complete: bool = False) -> _Relationship:
        _are_rows(target, "details()" if cardinality == "one_to_many" else "lookup()")
        ours, theirs = self._source, target._source
        if not isinstance(on, (list, tuple)):
            _mapping(on, "on", f'{{"<field of {theirs.id}>": {ours.id}.<field>}}')
            _known_fields(on, type(target), theirs.id)
        if target._path or target._scope.through is not None:
            raise TypeError(f"{target!r} are already related rows; pass what source() returned")
        conditions = [when] if isinstance(when, When) else list(when)
        if not on and not conditions:
            raise TypeError(f"on must say which {theirs.id} fields match")
        mine, searched, uses = [], [], ()
        for field, value in on.items() if isinstance(on, Mapping) else map(_key_pair, on):
            if not isinstance(field, Expr):
                _known_fields([field], type(target), theirs.id)
                what, field = f"on[{field!r}]", getattr(target, field)
            else:
                what = f"on[{field}]"
            searched.append(target._key(field, what))
            mine.append(self._key(value, what))
            if value._kind != field._kind:
                raise TypeError(f"{field} is {_kind(field)}, but {value} is {_kind(value)}")
            uses += value._uses
        declared = b.relationship(name or f"{ours.id}_{theirs.id}", ours.id, theirs.id, mine, searched, cardinality,
                                  strict=strict)
        for condition in conditions:
            mine = self._key(condition.mine, condition.name)
            if not isinstance(mine, str) and condition.key == "period":
                raise TypeError(f"{condition.name}: {condition.mine} is calculated, and this condition reads a field")
            if not isinstance(mine, str) and any(step not in self._path for step in condition.mine._uses):
                raise TypeError(f"{condition.name}: calculate the value from fields of {ours.id}")
            uses += condition.mine._uses
            for value in condition.theirs:
                if (not isinstance(value, Expr) or value._scope != target._scope
                        or value._declared["op"] != "field" or value._declared["path"]):
                    raise TypeError(f"{condition.name}: {value!r} must be a field of {theirs.id} itself, "
                                    "the rows being searched")
            part = condition.build(mine, *(value._declared["field"] for value in condition.theirs))
            if condition.key == "range_keys":
                declared.setdefault("range_keys", []).append(part)
            elif condition.key in declared:
                raise TypeError(f"{declared['id']} has {condition.name} twice")
            else:
                declared[condition.key] = part
        # Lookups this row itself was reached through belong to the rows, not to the keys.
        # Each is kept once: repeats would double the work of comparing two chains at every step.
        uses = tuple({id(step): step for step in uses if step not in self._path}.values())
        return _Relationship(declared, ours, theirs, uses, complete)

    def _key(self, value: Expr, what: str) -> str | dict[str, Any]:
        """``value`` as a key of these rows: ``field`` or ``lookup.field``, or how it is calculated."""
        if not isinstance(value, Expr):
            raise TypeError(f"{what}: rows match on fields, and {value!r} is a constant")
        here = [step.id for step in self._path]

        def read(declared: Any) -> Any:
            """``declared`` with its lookups followed from these rows."""
            if isinstance(declared, list):
                return [read(part) for part in declared]
            if not isinstance(declared, dict):
                return declared
            if declared.get("op") in ("aggregate", "total", "allocate", "status"):
                raise TypeError(f"{what}: a key is calculated from one row's fields, and {value} reads more than those")
            if declared.get("op") == "field":
                if declared["path"][:len(here)] != here:
                    raise TypeError(f"{what}: {value} is not a value of {self!r}")
                return {**declared, "path": declared["path"][len(here):]}
            return {key: read(part) for key, part in declared.items()}

        declared = read(value._declared)
        if value._scope is None:
            raise TypeError(f"{what}: rows match on fields, and {value} reads none")
        if value._scope != self._scope:
            raise TypeError(f"{what}: {value} is not a value of {self!r}")
        return ".".join([*declared["path"], declared["field"]]) if declared["op"] == "field" else declared


def _key_pair(pair: object) -> tuple[Any, Any]:
    if not isinstance(pair, (list, tuple)) or len(pair) != 2:
        raise TypeError("on as a list holds pairs, such as [(prices.code.trim(), line.code.trim())], "
                        f"and {pair!r} is not a pair")
    return pair[0], pair[1]


def _are_rows[R](rows: R, what: str) -> R:
    if isinstance(rows, type) and issubclass(rows, Record):
        raise TypeError(f"{what} takes rows, and {rows.__name__} is their class; pass source(..., {rows.__name__})")
    if isinstance(rows, Output):
        raise TypeError(f"{what} takes rows that source() returned, and {rows._id} is an output. To summarise it, give "
                        f"one_row_per some of its columns, such as {rows._id}.{next(iter(rows._columns), 'id')}, or [] for one row in all")
    if not isinstance(rows, Record):
        raise TypeError(f"{what} takes rows that source() returned, not {rows!r}")
    return rows


def _rows[R: Record](record: type[R], source: _Source, path: tuple[_Relationship, ...], scope: _Scope) -> R:
    rows = object.__new__(record)
    rows._source, rows._path, rows._scope = source, path, scope
    return rows


@dataclass(frozen=True, eq=False)
class When:
    """A condition besides equality on which rows match: see ``valid_on``, ``in_range`` and ``in_month``."""

    name: str
    key: str
    build: Callable[..., dict[str, Any]]
    mine: Expr
    theirs: tuple[Expr, ...]


def valid_on(date: Expr, valid_from: Expr, valid_to: Expr) -> When:
    """Match rows in effect on ``date``: ``valid_from <= date < valid_to``.

    A row whose ``valid_to`` is null is still in effect."""
    return When("valid_on()", "validity", b.validity, date, (valid_from, valid_to))


def in_range(value: Expr, lower: Expr, upper: Expr, bounds: str = "half_open") -> When:
    """Match rows whose band holds ``value``: ``lower <= value < upper``.

    ``bounds`` is ``"half_open"``, ``"inclusive"``, ``"upper_inclusive"`` or ``"exclusive"``.
    A null bound is open."""
    return When("in_range()", "range_keys", lambda mine, low, high: b.range_key(mine, low, high, bounds),
                value, (lower, upper))


def in_month(date: Expr, month: Expr) -> When:
    """Match rows whose ``date`` falls in a population row's ``month``."""
    return When("in_month()", "period", b.period_match, month, (date,))

def in_period(date: Expr, period: Expr, *, calendar: str | Mapping[str, Any]) -> When:
    """Match a target date to the population period in the declared calendar."""
    def build(key, date_field):
        return b.period_match(key, date_field, calendar=calendar)
    return When("in_period()", "period", build, period, (date,))


# ---------------------------------------------------------------- sources

def source[R: Record](id: str, record: type[R], *, array: str | None = None,
                      header: Mapping[str, str] | None = None, fields: Mapping[str, str] | None = None,
                      nested: Sequence[tuple[str, Mapping[str, str]]] = (),
                      unique: Mapping[str, str | Sequence[str]] | None = None) -> R:
    """A named input, as rows of ``record``. Files are bound to the name when the recipe runs.

    A field is read from the column that has its name. For JSON, ``array`` points at the
    array of rows (``""`` when the document is one) and a field is read from the key that
    has its name. ``fields`` maps the fields stored elsewhere to their column or pointer,
    and ``header`` maps the ones read from the document around the array. An NDJSON file
    needs neither ``array`` nor ``header``: its rows are its lines.

    ``nested`` reads arrays inside arrays. It lists each array from the outermost in, with
    the fields read at that level::

        nested=[("/invoices", {"invoice_id": "/id"}), ("/lines", {})]

    ``unique`` names checks on business keys, such as ``{"billed_once": ["shipment", "charge"]}``.
    Rows that share a key are kept and marked ``"duplicate"``."""
    if not record._identity:
        raise TypeError(f"{record.__name__} needs an identity: class {record.__name__}(Record, identity=...)")
    header = dict(header or {})
    placed = {**header, **(fields or {})}
    for _, level in nested:
        placed.update(level)
    _known_fields(placed, record, record.__name__)
    if nested:
        if array is not None:
            raise TypeError("give array or nested, not both; nested starts with the outermost array")
        array = nested[0][0]
    own = "" if array is None else "/"

    def stored(name: str, field: Field) -> str:
        """Where ``field`` is read from. An empty JSON pointer is a place too: the element itself."""
        given = placed.get(name)
        if given is None:
            given = field.path
        return own + name if given is None else given
    checks = []
    for check, keys in (unique or {}).items():
        checks.append(b.unique_key(check, keys))
        _known_fields(checks[-1]["keys"], record, record.__name__)
    declared = b.source(id, {
        name: b.field(stored(name, field), {"kind": field.kind},
                      field.nullable, name in header)
        for name, field in record._fields.items()
    }, record._identity, record._grain, array, checks)
    if nested:
        declared["projection"]["each"] = [{"path": path, "inherit": list(outer)}
                                          for (_, outer), (path, _) in zip(nested, nested[1:])]
    made = _Source(id, record, declared)
    return _rows(record, made, (), _Scope(id, made))


def population[R: Record](id: str, record: type[R], *, each: Record,
                          months: str | Sequence[str] | Expr | None = None,
                          periods: str | Sequence[str] | Expr | None = None,
                          calendar: str | Mapping[str, Any] = "month",
                          boundaries: tuple[str, str] | None = None,
                          where: Expr | None = None) -> R:
    """One row for every ``each`` row in every period, whether or not anything happened in it.

    ``record`` is the ``each`` record with a ``month()`` field added::

        class CustomerMonth(Customer):
            month = rsp.month()

    ``months`` lists them as ``YYYY-MM``, or is a field of a source that holds them.
    For another calendar, use a ``period()`` field and ``periods`` with
    ``calendar="day"``, ``calendar="quarter"`` or
    ``calendar={"week": {"start": "monday"}}``. For a custom calendar,
    give a source's period key field and ``boundaries=(start_field, end_field)``.
    ``where`` picks the ``each`` rows that take part."""
    if (months is None) == (periods is None):
        raise TypeError("pass exactly one of months or periods")
    if months is not None and calendar != "month":
        raise TypeError("use periods for a calendar other than month")
    keys = periods if periods is not None else months
    _are_rows(each, "each")
    if each._path or each._scope.through is not None or each._source.recipients is not None:
        raise TypeError(f"each={each!r}: pass what source() returned")
    period_fields = [name for name, field in record._fields.items() if field.month]
    others = {name: field.kind for name, field in record._fields.items() if not field.month}
    if len(period_fields) != 1 or others != {name: field.kind for name, field in each._fields.items()}:
        raise TypeError(f"{record.__name__} must hold the fields of {type(each).__name__} and one month(): "
                        f"class {record.__name__}({type(each).__name__}): month = month()")
    if where is not None:
        _condition(where, "where")
        if where._scope not in (None, each._scope):
            raise TypeError(f"where reads {where}, which is not a value of each {each._scope.name} row")
        if where._uses:
            raise TypeError(f"where is decided before any lookup, and {where} reads one")
    reads = None
    if isinstance(keys, Expr):
        if (keys._declared["op"] != "field" or keys._declared["path"] or keys._scope is None
                or not isinstance(keys._scope.of, _Source)):
            raise TypeError(f"periods={keys}: pass a field of a source or a list of period keys")
        reads = keys._scope.of
        period = b.period_set(period_fields[0], from_=(reads.id, keys._declared["field"]),
                              calendar=calendar, boundaries=boundaries)
    else:
        period = b.period_set(period_fields[0], values=keys, calendar=calendar, boundaries=boundaries)
    declared = b.population(id, each._source.id, period, where._declared if where is not None else None)
    made = _Source(id, record, declared, each._source, reads)
    return _rows(record, made, (), _Scope(id, made))


# ---------------------------------------------------------------- outputs

class Output:
    """A finished table. Read a column as ``lines.billed`` or ``lines["billed"]`` to total it in another output."""

    def __init__(self, id: str, columns: Mapping[str, Expr], declared: dict[str, Any], anchor: _Source,
                 uses: tuple[_Relationship, ...], summarises: Output | None = None,
                 stacked: tuple[Output, ...] = ()):
        self._id, self._columns, self._declared = id, dict(columns), declared
        self._anchor, self._uses, self._summarises = anchor, uses, summarises
        self._stacked = stacked
        self._scope = _Scope(id, self, parent=_Scope(f"group of {id}", self))

    @property
    def _reads(self) -> list[Output]:
        """The outputs whose rows the engine reads for this one, which the recipe then has to hold."""
        lines = self._summarises
        first = [lines] if lines is not None and self._declared["anchor"] == lines._id else []
        return [*first, *self._stacked]

    def __getitem__(self, name: str) -> Expr:
        if name not in self._columns:
            raise KeyError(f"output {self._id} has no column {name!r}{_suggest(name, self._columns)}")
        return Expr(self._columns[name]._kind, b.ref(self._id, name), f"{self._id}.{name}", self._scope)

    def __getattr__(self, name: str) -> Expr:
        if name.startswith("_"):
            raise AttributeError(name)
        try:
            return self[name]
        except KeyError as error:
            raise AttributeError(error.args[0]) from None

    def __dir__(self) -> list[str]:
        return [*super().__dir__(), *self._columns]

    def __repr__(self) -> str:
        return f"<output {self._id}: {', '.join(self._columns)}>"


def output(id: str, *, one_row_per: Record | Expr | Sequence[Expr], columns: Mapping[str, Expr | Constant],
           eligible: Expr | None = None, filter: Expr | None = None,
           include: Record | Sequence[Record] = ()) -> Output:
    """A table of results.

    ``one_row_per`` says what a row stands for: the rows of a source, a population or
    ``.details()``, or the distinct values of columns of an earlier output. With columns,
    the output is a summary: those columns come first, and each of ``columns`` is a total or
    is calculated from totals, such as ``lines.billed.sum() - lines.expected.sum()``. With
    ``[]``, the summary has one row for everything, and none when there are no rows to summarise.

    ``eligible`` picks the source rows that take part, before any lookup. ``filter`` picks
    the finished rows to keep, and changes no total and no share.

    ``include`` names related rows that no column reads, so that the run still matches
    them and records them as evidence."""
    _mapping(columns, "columns", '{"name": rows.field}')
    values = {name: value if isinstance(value, Expr) else _constant(value) for name, value in columns.items()}
    for condition, name in ((eligible, "eligible"), (filter, "filter")):
        if condition is not None:
            _condition(condition, name)
    if isinstance(one_row_per, Record):
        related = [include] if isinstance(include, Record) else list(include)
        return _row_output(id, one_row_per, values, eligible, filter, related)
    if eligible is not None or isinstance(include, Record) or len(include):
        raise TypeError("a summary takes its rows from an earlier output; give eligible and include there")
    if not isinstance(one_row_per, Expr) and (
            not isinstance(one_row_per, (list, tuple)) or any(not isinstance(key, Expr) for key in one_row_per)):
        _are_rows(one_row_per, "one_row_per")
    return _summary(id, [one_row_per] if isinstance(one_row_per, Expr) else list(one_row_per), values, filter)


# The window functions that count rows, and those that read a value column.
_COUNTING_WINDOWS = ("row_number", "rank", "dense_rank", "running_count")
_VALUE_WINDOWS = ("lag", "lead", "running_sum", "running_min", "running_max")


def window(id: str, *, over: Output, columns: Mapping[str, Mapping[str, Any]]) -> Output:
    """Append window columns to an earlier output, keeping its rows in their original order.

    Each column declares a function, order_by entries with field and optional descending,
    and optionally partition_by column names. Lag, lead, and running value functions read
    the named value column. Lag and lead accept a positive offset, defaulting to one.
    """
    if not isinstance(over, Output):
        raise TypeError("over must be an earlier output")
    if not columns:
        raise TypeError("window needs at least one window column")
    names = {name: over[name] for name in over._columns}
    copied = [b.column(name, value._declared) for name, value in names.items()]
    windows = []
    for name, definition in columns.items():
        what = f"window {id}: column {name!r}"
        if name in names:
            raise TypeError(f"{what} is already in {over._id}")
        _mapping(definition, what, '{"function": "row_number", "order_by": [{"field": "<column>"}]}')
        function, value = definition.get("function"), definition.get("value")
        if function is None:
            raise TypeError(f'{what} needs a function, such as "function": "row_number"')
        if not isinstance(function, str) or function not in _COUNTING_WINDOWS + _VALUE_WINDOWS:
            raise TypeError(f"{what} has no function {function!r}; use one of "
                            f"{', '.join(_COUNTING_WINDOWS + _VALUE_WINDOWS)}")
        counts = function in _COUNTING_WINDOWS
        if value is None and not counts:
            raise TypeError(f"{what} needs a value, the column that {function} reads; {over._id} has "
                            f"{', '.join(over._columns)}. Only {', '.join(_COUNTING_WINDOWS[:-1])} and "
                            f"{_COUNTING_WINDOWS[-1]} do without one")
        if "order_by" not in definition:
            raise TypeError(f'{what} needs an order, such as "order_by": [{{"field": "<column>"}}]')
        if value is not None and not isinstance(value, str):
            example = "".join(f', such as "value": "{column}"' for column in list(over._columns)[:1])
            raise TypeError(f"{what} takes the name of a column as its value{example}")
        if not counts and value not in over._columns:
            raise KeyError(f"{what}: output {over._id} has no column {value!r}{_suggest(value, over._columns)}")
        kind = "int64" if counts else over[value]._kind
        names[name] = Expr(kind, {"op": "window_column"}, f"{id}.{name}", None)
        windows.append({**definition, "name": name})
    declared = b.output(id, over._id, copied, windows=windows)
    return Output(id, names, declared, over._anchor, over._uses, over)


def stack(id: str, outputs: Sequence[Output]) -> Output:
    """One table of the rows of earlier outputs: the first output's rows, then the next's.

    Use it when sources of different layouts, such as nested JSON and a flat CSV file,
    each have an output with the same columns, and one summary should read them all::

        lines = stack("lines", [a_lines, b_lines])
        by_carrier = output("by_carrier", one_row_per=lines.carrier, columns={"charge": lines.charge.sum()})

    Every output has the same columns with the same types, and one row for each record
    of a source or population: a summary, a detail output or another stack cannot be
    one of them. No row is merged or dropped, so two
    rows with the same keys both stay, and each names the record it came from. A value
    that one of them repeats from a coarser record is not added up in the stack."""
    parts = list(outputs) if isinstance(outputs, (list, tuple)) else None
    if parts is None or len(parts) < 2 or any(not isinstance(part, Output) for part in parts):
        raise TypeError(f"stack takes a list of two or more outputs, such as stack({id!r}, [a_lines, b_lines])")
    first, rest = parts[0], parts[1:]
    names = list(first._columns)
    for at, part in enumerate(rest):
        if part is first or any(part is other for other in rest[:at]):
            raise ValueError(f"stack {id}: {part._id} is listed twice")
        if set(part._columns) != set(names):
            different = sorted(set(part._columns) ^ set(names))
            raise ValueError(f"stack {id}: {first._id} and {part._id} must have the same columns; "
                             f"only one of them has {', '.join(different)}")
    declared = b.output(id, first._id, [b.column(name, first[name]._declared) for name in names],
                        stack=[part._id for part in rest])
    uses = tuple(step for part in parts for step in part._uses)
    return Output(id, {name: first[name] for name in names}, declared, first._anchor, uses, first, tuple(rest))


def _row_output(id: str, rows: Record, columns: dict[str, Expr], eligible: Expr | None, filter: Expr | None,
                include: list[Record]) -> Output:
    if rows._path:
        raise TypeError(f"one_row_per={rows!r} is a looked-up row; pass the rows it was looked up from")
    scope, anchor = rows._scope, rows._source
    if eligible is not None and anchor.recipients is not None:
        raise TypeError("a population picks its own rows; give the condition as population(where=...)")
    uses: tuple[_Relationship, ...] = (scope.through,) if scope.through is not None else ()
    if eligible is not None and eligible._uses:
        raise TypeError(f"eligible is decided before any lookup, and {eligible} reads one; use filter")
    shares: list[tuple[dict[str, Any], str]] = []  # an allocated value exists only as a finished column

    def declare(value: Expr, what: str) -> dict[str, Any]:
        nonlocal uses
        _belongs(value, scope, what)
        uses += value._uses

        def finished(d: dict[str, Any]) -> dict[str, Any] | None:
            if d["op"] == "status":
                if what != "filter":
                    raise TypeError(f"{what}: status() describes the finished row, so only filter can read it")
                return b.ref(id, "_status")
            if d["op"] in ("allocate", "graduated"):
                for share, name in shares:
                    if what == "filter" and share == d:
                        return b.ref(id, name)
                label = "an allocation" if d["op"] == "allocate" else "a graduated charge"
                raise TypeError(f"{what}: {label} is a column by itself; "
                                "nothing but the output's filter can read it")
            return None
        return _replace(value._declared, finished)

    plain, allocations, tiers = [], [], []
    for name, value in columns.items():
        d = value._declared
        if d["op"] not in ("allocate", "graduated"):
            plain.append(b.column(name, declare(value, name)))
            continue
        _belongs(value, scope, name)
        uses += value._uses
        shares.append((d, name))
        parts = {key: part for key, part in d.items() if key != "op"}
        if d["op"] == "graduated":
            tiers.append({"name": name, **parts})
        else:
            allocations.append(b.allocation(name, **parts))
    conditions = {name: declare(value, name) for name, value in (("eligible", eligible), ("filter", filter))
                  if value is not None}
    for related in include:
        if related._scope.through is not None and related._scope.parent == scope:
            uses += (related._scope.through,)
        elif related._path and related._scope == scope:
            uses += related._path
        else:
            raise TypeError(f"include: {related!r} were not reached from {rows!r}")
    _all_relationships(uses)
    complete = sorted({step.id for step in uses if step.complete and step.origin is anchor})
    return Output(id, columns, b.output(
        id, anchor.id, plain, eligibility=conditions.get("eligible"), filter=conditions.get("filter"),
        detail=scope.through is not None, detail_relationship=scope.through.id if scope.through else None,
        complete=complete, allocations=allocations, graduated=tiers), anchor, uses)


def _belongs(value: Expr, scope: _Scope, what: str) -> None:
    if value._scope is None or value._scope == scope:
        return
    if value._scope.parent == scope:
        raise TypeError(f"{what}: there are many {value} for each {scope.name} row; "
                        "total them with .sum(), .min() or .max()")
    hint = ""
    if value._scope == scope.parent:
        hint = f"; make one row per {scope.name} source row and .lookup() {value._scope.name}"
    raise TypeError(f"{what}: {value} is a value of each {value._scope.name} row, "
                    f"and this output has one row per {scope.name} row{hint}")


def _replace(declared: Any, change: Callable[[dict[str, Any]], dict[str, Any] | None]) -> Any:
    """``declared`` with every operation that ``change`` answers for replaced by its answer."""
    if isinstance(declared, list):
        return [_replace(item, change) for item in declared]
    if not isinstance(declared, dict) or "op" not in declared:
        return declared
    changed = change(declared)
    return changed if changed is not None else {key: _replace(part, change) for key, part in declared.items()}


def _total_name(total: dict[str, Any]) -> str:
    """A readable name for a total that is not a column, such as ``sum(billed)``."""
    value, function = total["value"], "single" if total["context"] else total["function"]
    if function in _COUNTS:
        function = "count"
    what = "" if value is None else value["field"] if value["op"] == "field" else "value"
    return f"{function}({what}{' where' if total['where'] else ''})"


def _unused(name: str, taken: set[str]) -> str:
    found, n = name, 2
    while found in taken:
        found, n = f"{name} {n}", n + 1
    taken.add(found)
    return found


def _summary(id: str, keys: list[Expr], columns: dict[str, Expr], filter: Expr | None) -> Output:
    # Without keys, the totals say which output this is a summary of.
    first = keys[0] if keys else next((value for value in (*columns.values(), filter) if value is not None
                                       and value._scope is not None), None)
    if first is None:
        raise TypeError(f"{id} totals nothing; give it a column such as count(lines), where lines is an earlier output")
    lines = first._scope.of if first._scope is not None else None
    if not isinstance(lines, Output) or any(
            key._scope != lines._scope or key._declared.get("field") not in lines._columns for key in keys):
        raise TypeError("one_row_per takes the rows of a source, population or .details(), "
                        "or columns of one earlier output, such as [lines.supplier]")
    # A summary of every row of a source reads the source itself. Any other reads the finished rows.
    from_source = lines._summarises is None and lines._anchor.recipients is None and not (
        lines._declared.get("detail") or "filter" in lines._declared or lines._declared.get("graduated"))
    names = [key._declared["field"] for key in keys]
    for name in names:
        if name in columns:
            raise ValueError(f"{name} is already a column, from one_row_per")

    def line_value(d: dict[str, Any]) -> dict[str, Any] | None:
        if d["op"] == "field" and d["source"] == lines._id and (from_source or d["field"] == "_status"):
            return b.ref(id, d["field"])
        return None

    measures: list[dict[str, Any]] = []
    known: list[tuple[dict[str, Any], str]] = []  # each total, and the measure that holds it
    taken = {*names, *columns}

    def measure(total: dict[str, Any], name: str, **hidden: bool) -> str:
        declared = {"name": name, "function": total["function"],
                    "expr": _replace(total["value"], line_value) if total["value"]
                    else b.ref(id, names[0]) if names else b.lit(1)}
        if total["where"]:
            declared["filter"] = _replace(total["where"], line_value)
        if total["context"]:
            declared["context"] = True
        if total.get("per_line"):
            declared["per_line"] = True
        if "order_statistic" in total:
            declared["order_statistic"] = total["order_statistic"]
        measures.append({**declared, **hidden})
        known.append((total, name))
        return name

    def group_value(value: Expr, what: str) -> dict[str, Any]:
        """``value`` read from the finished group row. A total that is not a column becomes a hidden measure."""
        if value._scope not in (None, lines._scope, lines._scope.parent):
            raise TypeError(f"{what}: {value} is not read from {lines._id}")

        def finished(d: dict[str, Any]) -> dict[str, Any] | None:
            if d["op"] == "status":
                return b.ref(id, "_status")
            if d["op"] == "total":
                held = next((name for total, name in known if total == d), None)
                return b.ref(id, held or measure(d, _unused(_total_name(d), taken), hidden=True))
            if d["op"] == "field":
                if d["source"] == lines._id and d["field"] in names:
                    return b.ref(id, d["field"])
                raise TypeError(f"{what}: {value} has many values for each row; total it, such as with .sum(), "
                                "or read a column named in one_row_per")
            return None
        return _replace(value._declared, finished)

    for name, value in columns.items():
        if value._declared["op"] == "total" and value._scope == lines._scope.parent:
            measure(value._declared, name)
    computed = [b.column(name, group_value(value, name)) for name, value in columns.items()
                if value._declared["op"] != "total" or value._scope != lines._scope.parent]
    kept = group_value(filter, "filter") if filter is not None else None
    if not measures:
        raise TypeError(f"{id} totals nothing; give it a column such as count({lines._id})")
    if from_source:
        # Every line column is kept, so that a row resolves here exactly when it does in the earlier output.
        anchor, inputs = lines._anchor.id, lines._declared["columns"]
    else:
        anchor, inputs = lines._id, [b.column(name, lines[name]._declared) for name in names]
    declared = b.output(id, anchor, inputs, eligibility=lines._declared.get("eligibility") if from_source else None,
                        filter=kept, group_by=names, aggregates=measures, computed=computed)
    default_order = [m["name"] for m in measures if not m.get("hidden")] + [c["name"] for c in computed]
    if list(columns) != default_order:
        declared["column_order"] = list(columns)
    return Output(id, {**{name: lines[name] for name in names}, **columns}, declared, lines._anchor, lines._uses, lines)


# ---------------------------------------------------------------- recipes

def _all_relationships(uses: Iterable[_Relationship]) -> dict[str, _Relationship]:
    """``uses`` and the lookups their own keys are read through, by id."""
    found: dict[str, _Relationship] = {}

    def follow(step: _Relationship) -> None:
        known = found.get(step.id)
        if known is None:
            found[step.id] = step
            for used in step.uses:
                follow(used)
        elif known is not step and known != step:
            raise ValueError(f"two different relationships are called {step.id!r}; "
                             "give one of them another name with name=")
    for step in uses:
        follow(step)
    return found


def _in_order(name: str, outputs: list[Output]) -> list[Output]:
    """``outputs`` as given, except that one that reads another comes after it."""
    waiting: list[Output] = []
    missing = None

    def held(table: Output) -> None:
        """Put each output that ``table`` reads, and the recipe does not give, before it."""
        nonlocal missing
        for read in table._reads:
            if any(read is known for known in outputs + waiting):
                continue
            if any(read._id == known._id for known in outputs):
                raise ValueError(f"{table._id} summarises another output called {read._id!r} than this recipe has")
            missing = missing or (table, read)
            waiting.insert(next(i for i, known in enumerate(waiting) if known is table), read)
            held(read)

    for table in outputs:
        waiting.append(table)
        held(table)
    ordered: list[Output] = []
    while waiting:
        # Each output reads ones that were made before it, so there is always one to take.
        ready = next(table for table in waiting
                     if not any(read is later for read in table._reads for later in waiting))
        waiting.remove(ready)
        ordered.append(ready)
    if missing is not None:
        table, read = missing
        raise ValueError(f"{table._id} summarises the rows of {read._id}, which the recipe does not make; write "
                         f"recipe({name!r}, [{', '.join(table._id for table in ordered)}])")
    return ordered


def recipe(name: str, outputs: Output | Sequence[Output], annotations: Mapping[str, Any] | None = None) -> Recipe:
    """A validated recipe that produces ``outputs``. One that reads another output's rows is made after it.

    Sources, relationships and required capabilities are collected from what the outputs
    use. ``annotations`` are notes that do not change the recipe's hash."""
    tables = _in_order(name, [outputs] if isinstance(outputs, Output) else list(outputs))
    relationships = _all_relationships(step for table in tables for step in table._uses)
    sources: dict[str, _Source] = {}

    def add(source: _Source | None) -> None:
        if source is None:
            return
        if sources.setdefault(source.id, source) is not source:
            raise ValueError(f"two different sources are called {source.id!r}")
        add(source.recipients)
        add(source.periods)

    for table in tables:
        add(table._anchor)
    for step in relationships.values():
        add(step.origin)
        add(step.target)
    populations = [source.declared for source in sources.values() if source.recipients is not None]
    needs = [*(["population"] if populations else []),
             *(["allocation"] if any("allocations" in table._declared for table in tables) else [])]
    return Recipe(b.recipe(
        name, [source.declared for source in sources.values() if source.recipients is None],
        [table._declared for table in tables], [step.declared for step in relationships.values()],
        required_capabilities=needs, annotations=annotations, populations=populations))
