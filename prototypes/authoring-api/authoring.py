"""PROTOTYPE, throwaway: an authoring layer over the unchanged recipe format.

It answers one question: can recipes read like the business rule and still compile
to exactly today's recipe documents? Read the recipes beside it first.
"""
from __future__ import annotations

import difflib
from collections.abc import Mapping, Sequence
from decimal import Decimal
from typing import TYPE_CHECKING

import iresiphi
from iresiphi import build as b

# ---------------------------------------------------------------- values

type Constant = int | str | Decimal | bool


class Expr:
    """A value computed for each row. Carries its type, so mistakes fail where they are written."""

    def __init__(self, kind: str, declared: dict, many: str | Output | None = None):
        # `many` is the details relationship or the output this has one value per row of.
        self._kind, self._declared, self._many = kind, declared, many

    # Arithmetic, on numbers of one type.
    def __add__(self, other: Expr | int | Decimal) -> Expr: return self._number("add", "+", other)
    def __sub__(self, other: Expr | int | Decimal) -> Expr: return self._number("subtract", "-", other)
    def __mul__(self, other: Expr | int | Decimal) -> Expr: return self._number("multiply", "*", other)

    def round(self, scale: int, rounding: str = "half_even") -> Expr:
        return Expr("decimal", b.quantize(self._declared, scale, rounding), self._many)

    # Comparisons and conditions.
    def __eq__(self, other: Expr | Constant) -> Expr:  # type: ignore[override]
        return self._compare("equal", "==", other)
    def __ne__(self, other: Expr | Constant) -> Expr: return ~(self == other)  # type: ignore[override]
    def __lt__(self, other: Expr | Constant) -> Expr: return self._compare("less", "<", other)
    def __le__(self, other: Expr | Constant) -> Expr: return self._compare("less_equal", "<=", other)
    def __gt__(self, other: Expr | Constant) -> Expr: return self._operand(other) < self
    def __ge__(self, other: Expr | Constant) -> Expr: return self._operand(other) <= self
    def __and__(self, other: Expr) -> Expr: return self._condition("and_", other)
    def __or__(self, other: Expr) -> Expr: return self._condition("or_", other)
    def __invert__(self) -> Expr: return Expr("boolean", b.not_(self._declared), self._many)
    def is_null(self) -> Expr: return Expr("boolean", b.is_null(self._declared), self._many)
    __hash__ = object.__hash__

    # Totals, over the detail rows or output rows this value belongs to.
    def sum(self, where: Expr | None = None) -> Expr: return self._total("sum", where)
    def min(self, where: Expr | None = None) -> Expr: return self._total("min", where)
    def max(self, where: Expr | None = None) -> Expr: return self._total("max", where)

    def single(self) -> Expr:
        """The one value every row of the group shares. The run fails if they differ."""
        return self._total("min", None, context=True)

    def _total(self, function, where, **extra):
        if self._many is None:
            raise TypeError(f"{self!r} has one value per row, so there is nothing to total; "
                            "total a field of .details() rows, or a column of another output")
        return _total(self._many, self._kind, function, self, where, **extra)

    def _operand(self, other) -> Expr:
        if isinstance(other, Expr):
            return other
        if self._kind == "decimal" and type(other) is int:
            other = Decimal(other)  # exact, and the only type that could be meant
        return Expr(b.tagged(other)["kind"], b.lit(other))

    def _pair(self, op, sign, other, kind):
        other = self._operand(other)
        if other._kind != self._kind:
            raise TypeError(f"cannot write {self!r} {sign} {other!r}: "
                            f"one is {self._kind}, the other is {other._kind}")
        return Expr(kind, getattr(b, op)(self._declared, other._declared), self._many or other._many)

    def _number(self, op, sign, other):
        if self._kind not in ("decimal", "int64"):
            raise TypeError(f"cannot write {self!r} {sign} ...: {self!r} is {self._kind}, not a number")
        return self._pair(op, sign, other, self._kind)

    def _compare(self, op, sign, other): return self._pair(op, sign, other, "boolean")

    def _condition(self, op, other):
        if self._kind != "boolean" or other._kind != "boolean":
            raise TypeError("& and | join conditions; put each comparison in parentheses")
        return Expr("boolean", getattr(b, op)(self._declared, other._declared), self._many or other._many)

    def __bool__(self):
        raise TypeError("a recipe expression has no value until the recipe runs; "
                        "join conditions with & and |, not `and` and `or`")

    def __repr__(self):
        d = self._declared
        if d["op"] == "literal":
            return repr(d["value"].get("value"))
        return ".".join([*d["path"], d["field"]]) if d["op"] == "field" else f"<{d['op']}>"


def coalesce(value: Expr, *others: Expr | Constant) -> Expr:
    """The first value that is not null."""
    return Expr(value._kind, b.coalesce(value._declared, *(value._operand(o)._declared for o in others)), value._many)


def case(when: Expr, then: Expr, otherwise: Expr | Constant) -> Expr:
    return Expr(then._kind, b.case(when._declared, then._declared, then._operand(otherwise)._declared), then._many)


def count(rows: Record | Output, where: Expr | None = None) -> Expr:
    """How many rows there are: details of this row, or rows of another output."""
    many = rows if isinstance(rows, Output) else rows._details
    if many is None:
        raise TypeError("count() takes .details() rows or another output")
    return _total(many, "int64", "count_records", None, where)


def status(rows: Output) -> Expr:
    """Whether each row of an output resolved: "matched", "unmatched", "ambiguous" or "duplicate"."""
    return Expr("string", b.ref(rows._id, "_status"), rows)


def _declared(value: Expr | None) -> dict | None:
    return None if value is None else value._declared


def _total(many, kind, function, value, where, **extra):
    declared = {"op": "total", "of": many, "function": function, "value": _declared(value),
                "where": _declared(where), **extra}
    return Expr(kind, declared)


def allocate(quantity: Expr, *, by: Expr, scale: int, residual: str, among: Expr | None = None,
             null_weight: str | None = None, unallocated: str | None = None) -> Expr:
    """This row's share of ``quantity``, in proportion to ``by``.

    ``quantity`` is read through a lookup; every row that finds the same record shares it.
    ``residual`` is "largest_remainder" (shares add up exactly) or "report".
    ``among`` limits who shares."""
    return Expr("decimal", {"op": "allocate", "quantity": quantity._declared, "weight": by._declared,
                            "scale": scale, "residual": residual, "null_weight": null_weight,
                            "unallocated": unallocated, "recipient_filter": _declared(among)})


# ---------------------------------------------------------------- records and sources

class Field(Expr):
    """A field declared on a Record. Read from rows, it is that row's value."""

    def __init__(self, kind: str, path: str | None = None, nullable: bool = False, month: bool = False):
        super().__init__(kind, {"op": "field", "field": path or "?", "path": []})
        self.path, self.nullable, self.month, self.name = path, nullable, month, ""

    def __set_name__(self, owner, name):
        if name in ("lookup", "details"):
            raise TypeError(f"{owner.__name__}.{name}: rows already have a {name} method; choose another field name")
        self.name = name

    def __get__(self, rows: Record | None, owner) -> Expr:
        if rows is None:
            return self
        return Expr(self._kind, b.ref(rows._source.id, self.name, rows._path), rows._details)


def text(path: str | None = None, nullable: bool = False) -> Field: return Field("string", path, nullable)
def decimal(path: str | None = None, nullable: bool = False) -> Field: return Field("decimal", path, nullable)
def integer(path: str | None = None, nullable: bool = False) -> Field: return Field("int64", path, nullable)
def boolean(path: str | None = None, nullable: bool = False) -> Field: return Field("boolean", path, nullable)
def date(path: str | None = None, nullable: bool = False) -> Field: return Field("date", path, nullable)
def month() -> Field:
    """The period of a population row, written YYYY-MM."""
    return Field("string", month=True)


class _Source:
    def __init__(self, id, record, declared, recipients=None):
        self.id, self.record, self.declared, self.recipients = id, record, declared, recipients
        self.relationships, self.complete = {}, set()


class When:
    """A condition besides equality on which a lookup or detail row matches."""

    def __init__(self, key, declared, mine, theirs):
        self.key, self.declared, self.mine, self.theirs = key, declared, mine, theirs


def valid_on(date: Expr, valid_from: Expr, valid_to: Expr) -> When:
    """Rows in effect on ``date``: ``valid_from <= date < valid_to``. A null end stays in effect."""
    return When("validity", b.validity(*_names(date, valid_from, valid_to)), [date], [valid_from, valid_to])


def in_range(value: Expr, lower: Expr, upper: Expr, bounds: str = "half_open") -> When:
    """Rows whose band holds ``value``: ``lower <= value < upper`` unless ``bounds`` says otherwise."""
    return When("range_keys", [b.range_key(*_names(value, lower, upper), bounds)], [value], [lower, upper])


def in_month(date: Expr, month: Expr) -> When:
    """Rows whose ``date`` falls in this row's ``month``."""
    return When("period", b.period_match(*_names(month, date)), [month], [date])


def _names(*values): return [v._declared["field"] for v in values]


class Record:
    """What one row of a dataset holds. Subclass it and declare the fields."""

    _identity: list[str] = []
    _fields: dict[str, Field] = {}
    _source: _Source
    _path: tuple[str, ...]
    _details: str | None

    def __init_subclass__(cls, identity: str | list[str] | None = None):
        if identity is not None:
            cls._identity = [identity] if isinstance(identity, str) else identity
        cls._fields = {**cls._fields, **{n: f for n, f in vars(cls).items() if isinstance(f, Field)}}

    if not TYPE_CHECKING:  # so editors still flag a misspelled field
        def __getattr__(self, name):
            raise AttributeError(f"{type(self).__name__} has no field {name!r}{_suggest(name, self._fields)}")

    def lookup[R: Record](self, target: R, *, on: Mapping[str, Expr], when: When | None = None,
                          name: str | None = None, one_to_one: bool = False, strict: bool = False) -> R:
        """The one ``target`` row that matches this row, or nulls when none does.

        ``on`` maps each target field to the value it must equal."""
        name = self._relate(target, on, "one_to_one" if one_to_one else "many_to_one", when, name, strict)
        return _rows(target._source, (*self._path, name), self._details)

    def details[R: Record](self, target: R, *, on: Mapping[str, Expr], when: When | None = None,
                           name: str | None = None, complete: bool = False) -> R:
        """Every ``target`` row that belongs to this row. Total its fields, or count() it.

        ``complete`` says the data leaves nothing out, so no rows means a sum of zero."""
        name = self._relate(target, on, "one_to_many", when, name, False)
        if complete:
            self._source.complete.add(name)
        return _rows(target._source, (), name)

    def _relate(self, target, on, cardinality, when, name, strict):
        us, them = self._source, target._source
        name = name or f"{us.id}_{them.id}"
        for key, value in on.items():
            if key not in target._fields:
                raise TypeError(f"{them.id} has no field {key!r}{_suggest(key, target._fields)}")
            if value._kind != target._fields[key]._kind:
                raise TypeError(f"{them.id}.{key} is {target._fields[key]._kind}, but {value!r} is {value._kind}")
            self._owns(value)
        for value in when.mine if when else []:
            self._owns(value)
        for value in when.theirs if when else []:
            if value._declared["path"] or value._declared["source"] != them.id:
                raise TypeError(f"{value!r} must be a field of {them.id} itself, the rows being searched")
        # The format writes a key read through a lookup as "lookup.field".
        keys = [".".join([*v._declared["path"][len(self._path):], v._declared["field"]]) for v in on.values()]
        declared = b.relationship(name, us.id, them.id, keys, list(on), cardinality, strict=strict)
        if when:
            declared[when.key] = when.declared
        if us.relationships.get(name, (target, declared))[1] != declared:
            raise TypeError(f"{us.id} already has a different relationship {name!r}; pass name=")
        us.relationships[name] = (target, declared)
        return name

    def _owns(self, value):
        d, mine = value._declared, self._source
        if d["op"] != "field":
            raise TypeError(f"{value!r} is calculated; rows match on fields")
        here, beyond = tuple(d["path"][:len(self._path)]), d["path"][len(self._path):]
        if here != self._path or (beyond[0] not in mine.relationships if beyond else d["source"] != mine.id):
            raise TypeError(f"{value!r} is not a value of this {mine.id} row")


def _suggest(name, known):
    close = difflib.get_close_matches(name, known, 1)
    return f"; did you mean {close[0]!r}?" if close else f"; it has {', '.join(known)}"


def _rows(source, path=(), details=None):
    rows = object.__new__(source.record)
    rows._source, rows._path, rows._details = source, path, details
    return rows


def source[R: Record](id: str, record: type[R], *, array: str | None = None, header: Mapping[str, str] | None = None,
                      fields: Mapping[str, str] | None = None,
                      nested: Sequence[tuple[str, Mapping[str, str]]] = ()) -> R:
    """A named input whose rows are ``record``.

    For JSON, ``array`` points at the rows, ``header`` at values beside them, and ``fields``
    renames. ``nested`` lists arrays inside arrays, outermost first, each with the fields read
    at that level. A field left out is read from the column or JSON key of its own name."""
    placed = {**(header or {}), **(fields or {})}
    for _, level in nested:
        placed |= level
    for name in placed:
        if name not in record._fields:
            raise TypeError(f"{record.__name__} has no field {name!r}{_suggest(name, record._fields)}")
    if nested:
        array = nested[0][0]
    own = "" if array is None else "/"
    declared = b.source(id, {
        n: b.field(placed.get(n) or f.path or own + n, {"kind": f._kind}, f.nullable, n in (header or {}))
        for n, f in record._fields.items()}, record._identity, array=array)
    if nested:
        declared["projection"]["each"] = [
            {"path": path, "inherit": list(outer)} for (_, outer), (path, _) in zip(nested, nested[1:])]
    return _rows(_Source(id, record, declared))


def population[R: Record](id: str, record: type[R], *, each: Record, months: Sequence[str] | Expr,
                          where: Expr | None = None) -> R:
    """One row for every ``each`` row in every month, whether or not anything happened."""
    field = next(n for n, f in record._fields.items() if f.month)
    period = (b.months(field, from_=(months._declared["source"], months._declared["field"]))
              if isinstance(months, Expr) else b.months(field, values=months))
    declared = b.population(id, each._source.id, period, filter=_declared(where))
    return _rows(_Source(id, record, declared, recipients=each))


# ---------------------------------------------------------------- outputs and recipes

class Output:
    """A finished table. Its columns are values another output can total."""

    _id: str
    _anchor: Record
    _declared: dict
    _columns: Mapping[str, Expr]

    def __getattr__(self, name: str) -> Expr:
        if name.startswith("__") or name not in self._columns:
            raise AttributeError(f"output {self._id} has no column {name!r}{_suggest(name, self._columns)}")
        return Expr(self._columns[name]._kind, b.ref(self._id, name), self)


def output(id: str, *, one_row_per: Record | Sequence[Expr], columns: Mapping[str, Expr],
           eligible: Expr | None = None, filter: Expr | None = None) -> Output:
    """A table with one row per source or population row, or per distinct set of another output's columns.

    ``eligible`` decides which source rows take part at all, before any lookup.
    ``filter`` decides which finished rows are kept; it changes no total and no share."""
    made = Output()
    made._id, made._columns = id, columns
    if isinstance(one_row_per, Record):
        _lines(made, one_row_per, columns, eligible, filter)
    else:
        _groups(made, one_row_per, columns, filter)
    return made


def _lines(made, rows, columns, eligible, filter):
    made._anchor, anchor = rows, rows._source
    plain, allocations, used = [], [], set()
    finished = {}  # allocations exist only as a finished column, which the filter can read

    def lower(value, what):
        """Check the value belongs to this row, and write its totals as the format does."""
        if value is None:
            return None
        if value._many:
            raise TypeError(f"{what}: {value!r} has many rows per {anchor.id} row; "
                            "total it with .sum(), .min() or .max()")

        def visit(d):
            if not isinstance(d, dict) or "op" not in d:
                return d
            if id(d) in finished:
                return b.ref(made._id, finished[id(d)])
            if d["op"] == "allocate":
                raise TypeError(f"{what}: an allocation is a column by itself; give it one, then use that column")
            first = d["of"] if d["op"] == "total" else (d["path"] or [None])[0] if d["op"] == "field" else None
            if (first and first not in anchor.relationships) or (
                    d["op"] == "field" and not d["path"] and d["source"] != anchor.id):
                raise TypeError(f"{what}: {first or d['source']} does not belong to {anchor.id}, "
                                f"and this output has one row per {anchor.id} row")
            if d["op"] == "total":
                used.add(first)
                if d["value"] and (d["value"]["op"] != "field" or d["value"]["path"]):
                    raise TypeError(f"{what}: a total over detail rows reads one of their own fields, not a calculation")
                return b.aggregate(first, d["function"], d["value"] and d["value"]["field"], d["where"])
            return {k: [visit(x) for x in v] if isinstance(v, list) else visit(v) for k, v in d.items()}
        return visit(value._declared)

    for name, value in columns.items():
        d = value._declared
        if d["op"] != "allocate":
            plain.append(b.column(name, lower(value, name)))
            continue
        via = d["quantity"]["path"][-1]
        target = anchor.relationships[via][0]._source
        allocations.append(b.allocation(
            name, (target.id, d["quantity"]["field"]), target.record._identity, via,
            lower(Expr("decimal", d["weight"]), name), d["scale"], d["residual"],
            recipient_filter=d["recipient_filter"] and lower(Expr("boolean", d["recipient_filter"]), name),
            null_weight=d["null_weight"], unallocated=d["unallocated"]))
        finished[id(d)] = name
    made._declared = b.output(
        made._id, anchor.id, plain, allocations=allocations,
        eligibility=lower(eligible, "eligible"), filter=lower(filter, "filter"),
        complete=sorted(used & anchor.complete))


def _groups(made, keys, columns, filter):
    lines = keys[0]._many
    if not isinstance(lines, Output) or any(key._many is not lines for key in keys):
        raise TypeError("one_row_per takes a source's rows, or columns of one earlier output")
    if "filter" in lines._declared or "group_by" in lines._declared:
        raise TypeError(f"{lines._id} is filtered or grouped already; total the output it came from, with where=")
    names = [key._declared["field"] for key in keys]
    finished = {id(value._declared): name for name, value in columns.items()}
    # The format keeps line columns and totals in one namespace, though only totals are
    # published. A line column whose name a total takes is kept under a longer one.
    kept = {c["name"]: f"{lines._id}.{c['name']}" if c["name"] in columns else c["name"]
            for c in lines._declared["columns"]}

    def lower(d):
        """Read the earlier output's columns as this output's own, as the format does."""
        if not isinstance(d, dict) or "op" not in d:
            return d
        if id(d) in finished:
            return b.ref(made._id, finished[id(d)])
        if d["op"] == "field" and d["source"] == lines._id:
            return b.ref(made._id, kept.get(d["field"], d["field"]))
        return {k: [lower(x) for x in v] if isinstance(v, list) else lower(v) for k, v in d.items()}

    measures = []
    for name, value in columns.items():
        d = value._declared
        if d["op"] != "total":
            raise TypeError(f"{name}: a grouped column is one total, such as {lines._id}.{names[0]}.max(); "
                            "calculate per row before grouping")
        measure = {"name": name, "function": d["function"],
                   "expr": lower(d["value"]) if d["value"] else b.ref(made._id, names[0])}
        if d["where"]:
            measure["filter"] = lower(d["where"])
        if d.get("context"):
            measure["context"] = True
        measures.append(measure)
    made._anchor = lines._anchor
    made._columns = {**{n: lines._columns[n] for n in names}, **columns}
    # Every line column is kept, so a line's status here is its status in the earlier output.
    made._declared = b.output(made._id, lines._declared["anchor"],
                              [b.column(kept[c["name"]], c["expr"]) for c in lines._declared["columns"]],
                              eligibility=lines._declared.get("eligibility"), filter=lower(_declared(filter)),
                              group_by=names, aggregates=measures)


def recipe(name: str, outputs: Sequence[Output]) -> iresiphi.Recipe:
    """Sources and relationships are collected from what the outputs use."""
    sources, populations, relationships = {}, {}, {}

    def visit(rows):
        made = rows._source
        if made.id in sources or made.id in populations:
            return
        (populations if made.recipients else sources)[made.id] = made.declared
        if made.recipients:
            visit(made.recipients)
        for id, (target, declared) in made.relationships.items():
            relationships[id] = declared
            visit(target)

    for made in outputs:
        visit(made._anchor)
    needs = [*(["population"] if populations else []),
             *(["allocation"] if any("allocations" in o._declared for o in outputs) else [])]
    return iresiphi.Recipe(b.recipe(
        name, sources.values(), [o._declared for o in outputs], relationships.values(),
        required_capabilities=needs, populations=populations.values()))


# ---------------------------------------------------------------- run inputs

def csv(path) -> dict: return b.binding(path, "csv")
def json(path) -> dict: return b.binding(path, "json")
def xlsx(path, *, sheet: str, header_row: int = 1) -> dict:
    return b.binding(path, "xlsx", sheet=sheet, header_row=header_row)
