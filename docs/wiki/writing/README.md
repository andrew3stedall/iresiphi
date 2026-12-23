# Writing a Recipe

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · **Writing a Recipe** · [Classes](../classes/README.md) · [Functions](../functions/README.md) · [Builders](../builders/README.md) · [Expressions](../expressions/README.md) · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

Everything a recipe is written with comes from `import iresiphi as rsp`. These pages
give each part's signature, arguments and an example. For a guide to read from start to
end, see [Write a recipe in Python](../../authoring.md).

A recipe is written in this order:

1. Say what one row of each file holds, and name the files: [Records and sources](records-and-sources.md).
2. Reach the rows that belong together: [Related rows](related-rows.md).
3. Calculate with their fields: [Values](values.md).
4. Collect the results in tables, and the tables in a recipe: [Outputs](outputs.md).

[Populations and shares](populations-and-shares.md) covers reports that need a row for
every period, graduated tier charges, and quantities shared out over rows.

| To | Use | Page |
| --- | --- | --- |
| Describe a row | [`Record`](records-and-sources.md#record), [`text`, `decimal`, `integer`, `boolean`, `date`, `timestamp`](records-and-sources.md#fields) | Records and sources |
| Name an input | [`source`](records-and-sources.md#source) | Records and sources |
| Get the one row that matches | [`.lookup()`](related-rows.md#lookup) | Related rows |
| Get every row that belongs to this one | [`.details()`](related-rows.md#details) | Related rows |
| Match on a date, timestamp, range, or period | [`valid_on`](related-rows.md#valid_on), [`in_range`](related-rows.md#in_range), [`in_month`](related-rows.md#in_month), [`in_period`](populations-and-shares.md#other-calendars-and-graduated-charges) | Related rows / Populations |
| Calculate, compare and combine conditions | [operators](values.md#operators) | Values |
| Round or divide | [`.round()`](values.md#round), [`.divide()`](values.md#divide) | Values |
| Choose a value | [`case`](values.md#case), [`coalesce`](values.md#coalesce), [`.is_null()`](values.md#is_null), [`.is_in()`](values.md#is_in) | Values |
| Work with dates, timestamps, and calendar parts | [`.add_days()`, `.add_months()`, `.days_since()`](values.md#dates), [`.add_seconds()`, `.seconds_since()`, `.year()`, `.quarter()`, `.month()`, `.week()`, `.day()`, `.day_of_week()`, `.hour()`, `.truncate()`](values.md#timestamps-and-regular-expressions) | Values |
| Clean, cut, match, or join text | [`.trim()`, `.upper()`, `.slice()`, `.part()` and others](values.md#text), [`.regex_match()`, `.regex_extract()`, `.regex_replace()`](values.md#timestamps-and-regular-expressions), [`join_text`](values.md#join_text) | Values |
| Convert a value or start from a constant | [`.to_decimal()`, `.to_timestamp()` and others](values.md#conversions), [`constant`](values.md#constant) | Values |
| Total or rank rows | [`.sum()`, `.min()`, `.max()`](values.md#sum-min-and-max), [`.average()`](values.md#average), [`.median()`, `.percentile()`](values.md#ordered-reductions), [`.count_distinct()`](values.md#count_distinct), [`.single()`](values.md#single), [`count`](values.md#count), [`window`](values.md#ordered-reductions) | Values |
| Make a table | [`output`](outputs.md#output) | Outputs |
| Combine outputs of different layouts | [`stack`](outputs.md#stack) | Outputs |
| Ask whether a row resolved | [`status`](outputs.md#status) | Outputs |
| Finish the recipe | [`recipe`](outputs.md#recipe) | Outputs |
| Have a row for every period | [`population`](populations-and-shares.md#population), [`month`](populations-and-shares.md#month), [`period`](populations-and-shares.md#other-calendars-and-graduated-charges) | Populations and shares |
| Share a quantity or price across tiers | [`allocate`](populations-and-shares.md#allocate), [`graduated`](populations-and-shares.md#other-calendars-and-graduated-charges) | Populations and shares |

The result is a [`Recipe`](../classes/recipe.md). [`run`](../functions/README.md#run) takes
it with a file for each source.

A mistake that shows while the recipe is written, such as a misspelled field or a sum
over text, raises `TypeError`, `ValueError`, `AttributeError` or `KeyError` on the line
that holds it. Rust checks the rest when `recipe` is called, and raises
[`IresiphiError`](../exceptions/README.md#iresiphierror).

The same recipe can be written as plain dictionaries with
[`iresiphi.build`](../builders/README.md). Both give the same document and the same hash.
