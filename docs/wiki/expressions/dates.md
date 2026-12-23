# Dates and timestamps

[Home](../README.md) · [Expressions](README.md) · **Dates and timestamps**

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md#dates).

| Builder | Summary |
| --- | --- |
| [`add_days`](#add_days) | The date a number of days later or earlier. |
| [`add_months`](#add_months) | The same day of the month, a number of months later or earlier. |
| [`days_between`](#days_between) | How many days one date is after another. |
| [`add_seconds`, `seconds_between`](#timestamps-and-date-parts) | Shift a timestamp by whole seconds or measure elapsed seconds. |
| [`to_date`, `to_timestamp`](#timestamps-and-date-parts) | Convert between dates, text, and UTC timestamps with an explicit time zone. |
| [`year`, `quarter`, `month`, `week`, `day`, `day_of_week`, `hour`, `truncate`](#timestamps-and-date-parts) | Extract calendar or time parts or truncate to a unit. |

A date is a calendar day, with no time or time zone. An input of another type fails with
`TYPE_MISMATCH`, so [`cast`](arithmetic-and-precision.md#cast) text to a `date` and a
decimal to an `int64` first. The result is null when either input is null.

A result outside the years 1 to 9999 fails the run with `DATE_OUT_OF_RANGE`.

To ask whether a date is inside a period, use [`valid_on`](comparison-and-logic.md#valid_on).

---

## `add_days`

```python
iresiphi.build.add_days(expr: dict, days: dict) -> dict
```

Returns `{"op": "add_days", "expr": expr, "days": days}`, a `date`.

`days` is an `int64` expression, so it can be a literal, a field or a looked-up value such
as payment terms. A negative number gives an earlier date.

---

## `add_months`

```python
iresiphi.build.add_months(expr: dict, months: dict) -> dict
```

Returns `{"op": "add_months", "expr": expr, "months": months}`, a `date`.

The day of the month stays the same. A month too short to have that day gives its last
day: a month after 31 January is 28 February, or 29 February in a leap year. Two steps of
one month can therefore differ from one step of two: 31 January gives 28 March in two
steps, and 31 March in one.

---

## `days_between`

```python
iresiphi.build.days_between(start: dict, end: dict) -> dict
```

Returns `{"op": "days_between", "start": start, "end": end}`, an `int64`.

The number of days that `end` is after `start`. It is zero for the same day, and negative
when `end` is first.

The days belong to a record when either date does, so the days from a looked-up due date
to a record's own payment date can be added up. Days between two looked-up dates repeat on
every record that finds them, and a sum of them is refused with `GRAIN_VIOLATION`.

---

## Timestamps and date parts

```python
iresiphi.build.add_seconds(expr: dict, seconds: dict) -> dict
iresiphi.build.seconds_between(start: dict, end: dict) -> dict
iresiphi.build.to_date(expr: dict, timezone: str) -> dict
iresiphi.build.to_timestamp(expr: dict, timezone: str) -> dict
iresiphi.build.year(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.quarter(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.month(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.week(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.day(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.day_of_week(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.hour(expr: dict, timezone: str | None = None) -> dict
iresiphi.build.truncate(expr: dict, unit: str, timezone: str | None = None) -> dict
```

- `add_seconds` shifts a `timestamp` by an `int64` number of seconds, preserving fractional seconds. `seconds_between` returns whole seconds (`int64`) that `end` is after `start`.
- `to_date(expr, timezone)` converts a `timestamp` to a calendar `date` in `timezone` (an IANA zone name such as `"Australia/Sydney"` or a fixed `±HH:MM` offset). `to_timestamp(expr, timezone)` converts a `date` or offset-free `string` to a UTC `timestamp`.
- `year`, `quarter`, `month`, `week`, `day`, and `day_of_week` accept a `date` (without `timezone`) or a `timestamp` (with optional `timezone`, defaulting to UTC). `hour` operates on a `timestamp` (with optional `timezone`, defaulting to UTC).
- `truncate(expr, unit, timezone=None)` accepts `"year"`, `"quarter"`, `"month"`, `"week"`, `"day"` (for dates or timestamps) and `"hour"`, `"minute"`, `"second"` (for timestamps).

---

## See Also

- [Expressions](README.md)
- [Text](text.md)
- [Aggregates](aggregates.md)
