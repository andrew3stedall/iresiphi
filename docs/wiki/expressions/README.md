# Expressions & Aggregates Reference

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · [Functions](../functions/README.md) · [Builders](../builders/README.md) · **Expressions** · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

> These functions write the recipe document. To write a recipe by hand, see [Values](../writing/values.md).

Every expression in Iresiphi is a portable, statically typed AST dictionary built through `from iresiphi import build as b`. Expressions are evaluated by the Rust core with exact decimal and 64-bit integer arithmetic, three-valued SQL-style Boolean logic, and explicit relationship traversal.

---

## Expression Categories

| Category | Builders | Reference Page |
| --- | --- | --- |
| **References & Literals** | [`lit`](references-and-literals.md#lit), [`ref`](references-and-literals.md#ref), [`feature`](references-and-literals.md#feature) | [References & Literals](references-and-literals.md) |
| **Arithmetic, Rounding & Casting** | [`add`](arithmetic-and-precision.md#add), [`subtract`](arithmetic-and-precision.md#subtract), [`multiply`](arithmetic-and-precision.md#multiply), [`divide`](arithmetic-and-precision.md#divide), [`quantize`](arithmetic-and-precision.md#quantize), [`cast`](arithmetic-and-precision.md#cast) | [Arithmetic & Precision](arithmetic-and-precision.md) |
| **Comparison, Logic, Nulls & Dates** | [`equal`](comparison-and-logic.md#equal), [`less`](comparison-and-logic.md#less), [`less_equal`](comparison-and-logic.md#less_equal), [`and_`](comparison-and-logic.md#and_), [`or_`](comparison-and-logic.md#or_), [`not_`](comparison-and-logic.md#not_), [`is_null`](comparison-and-logic.md#is_null), [`coalesce`](comparison-and-logic.md#coalesce), [`case`](comparison-and-logic.md#case), [`valid_on`](comparison-and-logic.md#valid_on) | [Comparison & Logic](comparison-and-logic.md) |
| **Text & Regex** | [`trim`, `upper`, `lower`](text.md#trim-upper-and-lower), [`slice`](text.md#slice), [`part`](text.md#part), [`replace`](text.md#replace), [`pad`](text.md#pad), [`join_text`](text.md#join_text), [`regex_match`, `regex_extract`, `regex_replace`](text.md#regular-expressions) | [Text](text.md) |
| **Dates & Timestamps** | [`add_days`](dates.md#add_days), [`add_months`](dates.md#add_months), [`days_between`](dates.md#days_between), [`add_seconds`, `seconds_between`, `to_date`, `to_timestamp`, `year`, `quarter`, `month`, `week`, `day`, `day_of_week`, `hour`, `truncate`](dates.md#timestamps-and-date-parts) | [Dates](dates.md) |
| **Aggregates** | [`aggregate`](aggregates.md#aggregate) (`count_records`, `count_non_null`, `count_distinct`, `sum`, `min`, `max`, `median`, `percentile`), grouped [`GroupAggregate`](aggregates.md#grouped-output-aggregates-groupaggregate) | [Aggregates](aggregates.md) |

---

## General Expression Rules

- **Static type checking**: Rust infers and validates every branch of an expression (including unselected [`case`](comparison-and-logic.md#case) branches) before execution. Type mismatches fail with `TYPE_MISMATCH`.
- **Null propagation**: Arithmetic (`add`, `subtract`, `multiply`, `divide`), comparisons (`equal`, `less`, `less_equal`), `cast`, `quantize`, the [text operations](text.md) and the [date operations](dates.md) return null when any operand is null. Use [`is_null`](comparison-and-logic.md#is_null) and [`coalesce`](comparison-and-logic.md#coalesce) to handle nulls explicitly.
- **No implicit coercions**: `int64` and `decimal` do not mix implicitly in arithmetic or comparisons; wrap with [`cast`](arithmetic-and-precision.md#cast) explicitly.
- **Expression depth limit**: Expressions deeper than 256 nested nodes fail with `RESOURCE_LIMIT`.
- **Division**: [`divide`](arithmetic-and-precision.md#divide) declares how many decimal places it keeps. Dividing by zero fails the run unless the expression declares `on_zero="null"`.

---

## See Also

- [Data Types & Exact Values](../types/README.md)
- [Outputs, Features & Recipes](../builders/outputs-features-recipes.md)
- [Relationships & Join Modifiers](../builders/relationships.md)
