"""Builders for portable recipe declarations.

Each function returns plain data in the ``.iresiphi`` format 0.1 shape. Nothing
here validates or executes: pass the result to ``iresiphi.Recipe`` and Rust
validates it with the same model the Rust API uses, so a recipe built here and
the same recipe built in Rust have the same canonical JSON and hash.

Exact values are tagged strings. ``lit`` accepts ``int``, ``decimal.Decimal``,
``datetime.date``, ``str``, ``bool`` and ``None``; ``float`` is rejected because
binary floating point cannot carry an exact decimal value.
"""

import datetime
import decimal
import os
from collections.abc import Mapping

from .errors import IresiphiError

FORMAT_VERSION = "0.1"


def _non_portable(message):
    return IresiphiError({
        "code": "NON_PORTABLE",
        "phase": "portability",
        "message": message,
        "severity": "error",
        "remediation": "Use int, decimal.Decimal, datetime.date, str, bool or None.",
    })


def _list(value):
    """``value`` as a list, where one name, path or declaration means a list of one.

    Iterating a string would yield its characters, so a lone ``"/data"`` read root
    would otherwise allow ``"/"``."""
    if isinstance(value, (str, bytes, os.PathLike, Mapping)):
        return [value]
    return list(value)


# -- types -------------------------------------------------------------------

def string_type():
    return {"kind": "string"}


def int64_type():
    return {"kind": "int64"}


def boolean_type():
    return {"kind": "boolean"}


def date_type():
    return {"kind": "date"}


def timestamp_type():
    return {"kind": "timestamp"}


def decimal_type():
    return {"kind": "decimal"}


# -- tagged literal values -----------------------------------------------------

def _decimal_text(value):
    if not value.is_finite():
        raise _non_portable("NaN and infinite decimals are not values")
    return format(value, "f")


def tagged(value):
    """The exact tagged transport form of a Python value."""
    if value is None:
        return {"kind": "null"}
    if isinstance(value, bool):
        return {"kind": "boolean", "value": value}
    if isinstance(value, int):
        return {"kind": "int64", "value": str(value)}
    if isinstance(value, str):
        return {"kind": "string", "value": value}
    if isinstance(value, decimal.Decimal):
        return {"kind": "decimal", "value": _decimal_text(value)}
    if isinstance(value, datetime.datetime):
        if value.tzinfo is None or value.utcoffset() is None:
            raise _non_portable(
                "naive datetime has no time zone; attach datetime.timezone.utc or an explicit UTC offset"
            )
        utc = value.astimezone(datetime.timezone.utc)
        text = utc.isoformat().removesuffix("+00:00")
        if utc.microsecond:
            text = text.rstrip("0")
        text += "Z"
        return {"kind": "timestamp", "value": text}
    if isinstance(value, datetime.date):
        return {"kind": "date", "value": value.isoformat()}
    if isinstance(value, float):
        raise _non_portable("binary floating-point values are not exact; use decimal.Decimal")
    if callable(value):
        raise _non_portable("host-only callables cannot be saved or executed portably")
    raise _non_portable(f"{type(value).__name__} is not a portable scalar value")


def lit(value):
    """A literal expression. Decimals keep their own written digits."""
    return {"op": "literal", "value": tagged(value)}


# -- expressions ---------------------------------------------------------------

def ref(source, field, path=()):
    """A field reference, optionally through named relationship ``path`` steps."""
    return {"op": "field", "source": source, "field": field, "path": _list(path)}


def feature(id):
    return {"op": "feature", "id": id}


def _binary(op):
    def build(left, right):
        return {"op": op, "left": left, "right": right}
    build.__name__ = op
    return build


add = _binary("add")
subtract = _binary("subtract")
multiply = _binary("multiply")
equal = _binary("equal")
less = _binary("less")
less_equal = _binary("less_equal")
and_ = _binary("and")
or_ = _binary("or")


def not_(expr):
    return {"op": "not", "expr": expr}


def is_null(expr):
    return {"op": "is_null", "expr": expr}


def coalesce(*values):
    """First non-null value; decimal branches keep their own scales."""
    return {"op": "coalesce", "values": list(values)}


def case(condition, then, otherwise):
    """Conditional branch; decimal branches keep their own scales."""
    return {"op": "case", "condition": condition, "then": then, "otherwise": otherwise}


def cast(expr, data_type):
    return {"op": "cast", "expr": expr, "data_type": data_type}


def divide(left, right, scale, rounding="half_even", on_zero="error"):
    """The exact quotient as a decimal, rounded once to ``scale`` places. Dividing by zero fails the run, or gives null with ``on_zero="null"``."""
    return {"op": "divide", "left": left, "right": right, "scale": scale, "rounding": rounding, "on_zero": on_zero}


def quantize(expr, scale, rounding="half_even"):
    """Explicit decimal quantization; ``rounding`` is ``half_even``, ``toward_zero``, ``ceiling`` or ``away_from_zero``."""
    return {"op": "quantize", "expr": expr, "scale": scale, "rounding": rounding}


def trim(expr):
    """The text without the white space at either end."""
    return {"op": "trim", "expr": expr}


def upper(expr):
    return {"op": "upper", "expr": expr}


def lower(expr):
    return {"op": "lower", "expr": expr}


def join_text(*values, separator=""):
    """Text values one after another, with ``separator`` between them. Null when any of them is."""
    return {"op": "join_text", "values": list(values), "separator": separator}


def slice(expr, start, end=None):
    """The characters from ``start`` up to but not including ``end``, as Python's ``text[start:end]``."""
    return {"op": "slice", "expr": expr, "start": start, "end": end}


def part(expr, separator, index):
    """One of the parts between separators, as Python's ``text.split(separator)[index]``. Null when there is no such part."""
    return {"op": "part", "expr": expr, "separator": separator, "index": index}


def regex_match(expr, pattern):
    return {"op": "regex_match", "expr": expr, "pattern": pattern}


def regex_extract(expr, pattern, group=0):
    return {"op": "regex_extract", "expr": expr, "pattern": pattern, "group": group}


def regex_replace(expr, pattern, replacement):
    return {"op": "regex_replace", "expr": expr, "pattern": pattern, "replacement": replacement}


def replace(expr, old, new):
    """Every ``old`` in the text replaced by ``new``. ``old`` is text and not a pattern."""
    return {"op": "replace", "expr": expr, "old": old, "new": new}


def pad(expr, length, fill, side="start"):
    """The text made ``length`` characters long with the character ``fill``, at its ``start`` or ``end``. A longer text is unchanged."""
    return {"op": "pad", "expr": expr, "length": length, "fill": fill, "side": side}


def add_days(expr, days):
    """The date ``days`` later, or earlier when negative. ``days`` is an integer expression."""
    return {"op": "add_days", "expr": expr, "days": days}


def add_months(expr, months):
    """The same day ``months`` later, or earlier when negative. A month too short to have that day gives its last day."""
    return {"op": "add_months", "expr": expr, "months": months}


def days_between(start, end):
    """How many days the date ``end`` is after the date ``start``. Negative when it is before."""
    return {"op": "days_between", "start": start, "end": end}


def to_date(expr, timezone):
    """Convert a UTC timestamp to its business-local calendar date in ``timezone``."""
    return {"op": "to_date", "expr": expr, "timezone": timezone}


def to_timestamp(expr, timezone):
    """Convert a calendar date (at 00:00:00) or local ISO text to a UTC timestamp in ``timezone``."""
    return {"op": "to_timestamp", "expr": expr, "timezone": timezone}


def _zoned_part(op, expr, timezone=None):
    declared = {"op": op, "expr": expr}
    if timezone is not None:
        declared["timezone"] = timezone
    return declared


def year(expr, timezone=None):
    return _zoned_part("year", expr, timezone)


def quarter(expr, timezone=None):
    return _zoned_part("quarter", expr, timezone)


def month(expr, timezone=None):
    return _zoned_part("month", expr, timezone)


def week(expr, timezone=None):
    return _zoned_part("week", expr, timezone)


def day(expr, timezone=None):
    return _zoned_part("day", expr, timezone)


def day_of_week(expr, timezone=None):
    return _zoned_part("day_of_week", expr, timezone)


def hour(expr, timezone=None):
    return _zoned_part("hour", expr, timezone)


def truncate(expr, unit, timezone=None):
    declared = {"op": "truncate", "expr": expr, "unit": unit}
    if timezone is not None:
        declared["timezone"] = timezone
    return declared


def add_seconds(expr, seconds):
    """The UTC timestamp ``seconds`` later, or earlier when negative."""
    return {"op": "add_seconds", "expr": expr, "seconds": seconds}


def seconds_between(start, end):
    """How many whole seconds the timestamp ``end`` is after ``start``."""
    return {"op": "seconds_between", "start": start, "end": end}


def valid_on(date, valid_from, valid_to):
    return {"op": "valid_on", "date": date, "valid_from": valid_from, "valid_to": valid_to}


def aggregate(relationship, function, field=None, filter=None, expr=None, *, order_statistic=None):
    """Reduce the detail records of one line: their ``field``, or ``expr`` calculated for each."""
    declared = {"op": "aggregate", "relationship": relationship, "function": function}
    if field is not None:
        declared["field"] = field
    if expr is not None:
        declared["expr"] = expr
    if filter is not None:
        declared["filter"] = filter
    if order_statistic is not None:
        declared["order_statistic"] = order_statistic
    return declared


# -- declarations ----------------------------------------------------------------

def field(path, data_type, nullable=False, header=False):
    """A projected source field."""
    declared = {"path": path, "data_type": data_type}
    if nullable:
        declared["nullable"] = True
    if header:
        declared["header"] = True
    return declared


def unique_key(id, keys):
    """A declared business-key uniqueness check on a source.

    Every record sharing a non-null key tuple with another record of the same
    source is flagged per line with status ``duplicate``, and the run records one
    duplicate evidence record per clashing group, without failing."""
    return {"id": id, "keys": _list(keys)}


def source(id, fields, identity, grain=None, array=None, unique=()):
    projection = {"fields": dict(fields)}
    if array is not None:
        projection["array"] = array
    declared = {"id": id, "projection": projection, "identity": _list(identity),
                "grain": _list(identity if grain is None else grain)}
    if unique:
        declared["unique"] = _list(unique)
    return declared


def validity(date, valid_from, valid_to):
    return {"date": date, "valid_from": valid_from, "valid_to": valid_to}


def range_key(value, lower, upper, bounds="half_open"):
    """A numeric range key on a relationship.

    ``bounds`` is ``"half_open"`` (``lower <= value < upper``, default),
    ``"inclusive"`` (``lower <= value <= upper``),
    ``"upper_inclusive"`` (``lower < value <= upper``), or
    ``"exclusive"`` (``lower < value < upper``).
    Null bounds on a target record are open-ended."""
    return {"value": value, "lower": lower, "upper": upper, "bounds": bounds}


def relationship(id, from_, to, from_keys, to_keys, cardinality, validity=None, strict=False,
                 period=None, range_keys=()):
    """A keyed relationship. ``period`` (see ``period_match``) adds a derived period key
    to a relationship from a population. ``range_keys`` (see ``range_key``) adds numeric
    range qualification such as weight breaks or price bands."""
    declared = {"id": id, "from": from_, "to": to, "from_keys": _list(from_keys),
                "to_keys": _list(to_keys), "cardinality": cardinality}
    if validity is not None:
        declared["validity"] = validity
    if strict:
        declared["strict"] = True
    if period is not None:
        declared["period"] = period
    if range_keys:
        declared["range_keys"] = _list(range_keys)
    return declared


def months(field, values=None, from_=None):
    """A finite period set of calendar months (``YYYY-MM``), named ``field`` on each member.

    Give either the listed ``values`` or ``from_=(source, field)``: the distinct values
    of a named field of a named source. Nothing infers the period set."""
    return period_set(field, values, from_)


def period_set(field, values=None, from_=None, *, calendar="month", boundaries=None):
    """A finite set of keys in the selected calendar."""
    declared = {"field": field, "calendar": calendar}
    if boundaries is not None:
        start, end = boundaries
        declared["boundaries"] = {"start": start, "end": end}
    if values is not None:
        declared["values"] = _list(values)
    if from_ is not None:
        source_id, source_field = from_
        declared["from"] = {"source": source_id, "field": source_field}
    return declared


def population(id, recipients, period, filter=None):
    """An explicit population: records of ``recipients`` that pass ``filter``, crossed
    with the ``period`` set (see ``months``). Outputs anchor at ``id``."""
    declared = {"id": id, "recipients": recipients, "period": period}
    if filter is not None:
        declared["filter"] = filter
    return declared


def period_match(key, date, *, calendar="month"):
    """The member's period field ``key`` equals the calendar month of the target's
    ``date``. Dates are business-local; nothing converts time zones."""
    return {"key": key, "date": date, "calendar": calendar}


def allocation(name, quantity, partition, via, weight, scale, residual,
               recipient_filter=None, null_weight=None, unallocated=None):
    """Allocate ``quantity=(source, field)`` onto an output's population members.

    ``partition`` is the quantity source's grain; ``via`` a many_to_one relationship
    from the population to that source; ``residual`` is ``"largest_remainder"`` or
    ``"report"``. ``recipient_filter`` runs before normalization. ``null_weight="zero"``
    and ``unallocated="report"`` are the declared alternatives to an error."""
    source_id, field_name = quantity
    declared = {"name": name, "quantity": {"source": source_id, "field": field_name},
                "partition": _list(partition), "via": via, "weight": weight,
                "scale": scale, "residual": residual}
    if recipient_filter is not None:
        declared["recipient_filter"] = recipient_filter
    if null_weight is not None:
        declared["null_weight"] = null_weight
    if unallocated is not None:
        declared["unallocated"] = unallocated
    return declared


def feature_declaration(id, expr):
    return {"id": id, "expr": expr}


def column(name, expr):
    return {"name": name, "expr": expr}


def output(id, anchor, columns, eligibility=None, filter=None, detail=False,
           group_by=(), aggregates=(), complete=(), allocations=(), computed=(), stack=(), *, windows=(), graduated=()):
    declared = {"id": id, "anchor": anchor, "columns": _list(columns)}
    if eligibility is not None:
        declared["eligibility"] = eligibility
    if filter is not None:
        declared["filter"] = filter
    if detail:
        declared["detail"] = True
    if group_by:
        declared["group_by"] = _list(group_by)
    if aggregates:
        declared["aggregates"] = _list(aggregates)
    if computed:
        declared["computed"] = _list(computed)
    if complete:
        declared["complete"] = _list(complete)
    if allocations:
        declared["allocations"] = _list(allocations)
    if stack:
        declared["stack"] = _list(stack)
    if windows:
        declared["windows"] = _list(windows)
    if graduated:
        declared["graduated"] = _list(graduated)
    return declared


def recipe(name, sources, outputs, relationships=(), features=(),
           required_capabilities=(), annotations=None, populations=()):
    declared = {"format_version": FORMAT_VERSION, "name": name, "sources": _list(sources),
                "relationships": _list(relationships), "features": _list(features),
                "outputs": _list(outputs)}
    if populations:
        declared["populations"] = _list(populations)
    if required_capabilities:
        declared["required_capabilities"] = _list(required_capabilities)
    if annotations:
        declared["annotations"] = dict(annotations)
    return declared


# -- runtime inputs ------------------------------------------------------------------

def binding(path, adapter, **settings):
    """Bind one source to a local file, or a list of them, at run time (never saved in the recipe)."""
    return {"path": path, "adapter": adapter, "settings": settings}


def policy(read_roots=None, output_roots=(), limits=None, diagnostic_values=False, placement=None,
           transfers=None, evidence=None, spill_directory=None, *, allowed_read_uris=None,
           allowed_output_uris=None, allowed_database_targets=None):
    """`read_roots` and `output_roots` are the files and directories a run may read from
    and write to: one path, or a list of paths. They must be absolute, and nothing outside
    them is used. Leave both out to allow what the run itself names: the files it is given,
    and its destination.

    `placement` is "local" (the default), "prefer_source" or "require_source".

    `transfers` is "none" (the default) or "keys": whether lookup key values may
    be sent to a lookup target's source to reduce what it returns.

    `evidence` is "problems" (the default) for unresolved lines, "full" for
    every line, or "full_compact" for every line with lookup candidate payloads
    stored only in candidate evidence.

    `spill_directory` is where lookups whose keys take more than
    `limits.engine_bytes` write their temporary files. It must lie under one of `output_roots`; the system
    temporary directory is used when it is not given."""
    declared = {"diagnostic_values": diagnostic_values}
    if read_roots is not None:
        declared["allowed_read_roots"] = _list(read_roots)
        declared["allowed_output_roots"] = _list(output_roots)
    elif _list(output_roots):
        raise ValueError("output_roots needs read_roots; leave both out to allow what the run names")
    for name, values in (
        ("allowed_read_uris", allowed_read_uris),
        ("allowed_output_uris", allowed_output_uris),
        ("allowed_database_targets", allowed_database_targets),
    ):
        if values is not None:
            declared[name] = _list(values)
    if placement is not None:
        declared["placement"] = placement
    if transfers is not None:
        declared["transfers"] = transfers
    if evidence is not None:
        declared["evidence"] = evidence
    if spill_directory is not None:
        declared["spill_directory"] = spill_directory
    if limits:
        declared["limits"] = dict(limits)
    return declared
