# Prototype: authoring API

Throwaway code that answers one question: can a recipe read like its business
rule, in Python and TypeScript, and still compile to today's recipe format?

Yes. Four recipes, written in both languages, compile to the same canonical hash
as the recipes they replace. The Rust core and format 0.1 are unchanged.

| Recipe (`.py` and `.ts`) | Covers | Compared with |
| --- | --- | --- |
| `invoice_review` | Lookups, dates in effect, expressions | README example |
| `customer_month` | Populations, months, complete activity, allocation | `examples/customer_month.iresiphi` |
| `nested_invoices` | Arrays inside arrays, totals over details | `examples/nested_invoices.iresiphi` |
| `supplier_summary` | Grouping, totals with `where`, final filter | Today's builders, in `check.py` |

`mistakes.py` and `mistakes.ts` hold mistakes that must be caught. `authoring.py`
and `authoring.ts` are just enough implementation to run the rest.

With the `iresiphi` package installed, from this directory:

```sh
node write_recipes.ts /tmp/ts-recipes   # Node 24
python check.py /tmp/ts-recipes
python mistakes.py
```

## Choices

- **A record is separate from a source.** `InvoiceLine` says what a row holds.
  `source` says where one dataset keeps it, so two suppliers share one record.
- **A field left out of the layout is read under its own name.**
- **A lookup returns a row.** `rate.rate` is the rate matched for this line.
  Nobody writes relationship paths or dotted keys.
- **Details are rows to total:** `sales.gross.sum()`, `count(sales)`. Reading one
  without a total is an error, because there are many per row.
- **`on` maps target field to value**, so the two sides cannot be swapped
  unnoticed. `when` adds a condition: `valid_on`, `in_range` or `in_month`.
- **`one_row_per` states the output grain.** It takes a source's rows, a
  population, or columns of an earlier output, which makes a grouped summary.
- **An allocation is a column:** `allocate(target.Goal, by=customer_month.Share, ...)`.
- **Two filters, named for when they act.** `eligible` picks source rows before
  any lookup. `filter` picks finished rows and changes no total or share.
- **Recipes collect their own sources, relationships and capabilities.**
- **Constants need no wrapper.** `quantity * 2` is exact. Floats are refused.
- **Nested arrays list the fields read at each level** instead of the fields each
  level passes on.
- **The languages match** except for operators: `a * b` is `a.times(b)`.

Agreed with the maintainer: these names, `round` defaulting to `half_even`, and
keeping `iresiphi.build` as the low-level layer.

## Limits found

In the engine or format:

- A grouped output's totals share a namespace with its line columns, which are
  never published. The layer renames a clashing line column to `<output>.<column>`.
- A grouped column is one total. `billed.sum() - expected.sum()` is not possible.
- A total over details reads one field. `(price * quantity).sum()` is not possible.
- A filtered or grouped output, or a population output, cannot be grouped again.

In this design:

- Python editors flag misspelled fields. Misspelled `on` keys, mismatched types
  and misspelled output columns fail when the line runs. TypeScript flags all of
  them in the editor.
- Python has no `and`/`or` on expressions. It needs `&`, `|` and parentheses. Using
  `and` fails with a message that says so.
- Rows have `lookup` and `details` methods, so records cannot use those names.
- `months` taken from a source only works if the recipe also uses that source.
- The TypeScript prototype has fewer run-time checks than the Python one.

## Not drafted

Range keys in TypeScript, `unique_key`, detail outputs, features and catalogs,
annotations, bindings, policy and reading results. `case` is Python only.
