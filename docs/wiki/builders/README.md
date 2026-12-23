# Document Builders (`iresiphi.build`)

[Home](../README.md) · [All Symbols (A–Z)](../all-symbols.md) · [Writing a Recipe](../writing/README.md) · [Classes](../classes/README.md) · [Functions](../functions/README.md) · **Builders** · [Expressions](../expressions/README.md) · [Types](../types/README.md) · [Exceptions](../exceptions/README.md)

These functions write the recipe document itself. Use them in a program that generates recipes, or to write what the records style has no words for, such as named features and [`Catalog`](../classes/catalog.md) bundles. To write a recipe by hand, start at [Writing a Recipe](../writing/README.md). Both give the same document and the same hash.

The `iresiphi.build` module (commonly imported as `from iresiphi import build as b`) constructs plain Python dictionaries in the portable `.iresiphi` format `0.1` schema, plus runtime [`binding`](runtime-bindings-policy.md#binding) and [`policy`](runtime-bindings-policy.md#policy) dictionaries.

No validation or I/O happens in `iresiphi.build` (other than scalar portability checks in [`tagged`](../types/README.md#tagged) / [`lit`](../expressions/references-and-literals.md#lit)). Pass the assembled recipe dictionary to [`iresiphi.Recipe`](../classes/recipe.md) for full Rust static validation.

---

## Constants

### `FORMAT_VERSION`

```python
iresiphi.build.FORMAT_VERSION  # "0.1"
```

Format version written automatically into `format_version` by [`build.recipe`](outputs-features-recipes.md#recipe). Matches [`iresiphi.FORMAT_VERSION`](../functions/README.md#constants).

---

## Builder Categories

| Category | Builders | Reference Page |
| --- | --- | --- |
| **Sources & Schema** | [`field`](sources-and-schema.md#field), [`unique_key`](sources-and-schema.md#unique_key), [`source`](sources-and-schema.md#source) | [Sources & Schema](sources-and-schema.md) |
| **Relationships & Join Modifiers** | [`relationship`](relationships.md#relationship), [`validity`](relationships.md#validity), [`range_key`](relationships.md#range_key), [`period_match`](relationships.md#period_match) | [Relationships](relationships.md) |
| **Populations & Allocation** | [`months`](populations-and-allocation.md#months), [`period_set`](populations-and-allocation.md#period_set), [`population`](populations-and-allocation.md#population), [`allocation`](populations-and-allocation.md#allocation) | [Populations & Allocation](populations-and-allocation.md) |
| **Outputs, Features & Recipes** | [`feature_declaration`](outputs-features-recipes.md#feature_declaration), [`column`](outputs-features-recipes.md#column), [`output`](outputs-features-recipes.md#output), [`recipe`](outputs-features-recipes.md#recipe) | [Outputs, Features & Recipes](outputs-features-recipes.md) |
| **Runtime Bindings & Policy** | [`binding`](runtime-bindings-policy.md#binding), [`policy`](runtime-bindings-policy.md#policy) | [Runtime Bindings & Policy](runtime-bindings-policy.md) |
| **Data Types & Tagged Values** | [`string_type`](../types/README.md#string_type), [`int64_type`](../types/README.md#int64_type), [`boolean_type`](../types/README.md#boolean_type), [`date_type`](../types/README.md#date_type), [`timestamp_type`](../types/README.md#timestamp_type), [`decimal_type`](../types/README.md#decimal_type), [`tagged`](../types/README.md#tagged) | [Types Reference](../types/README.md) |
| **Expressions & Aggregates** | [`lit`](../expressions/references-and-literals.md#lit), [`ref`](../expressions/references-and-literals.md#ref), [`feature`](../expressions/references-and-literals.md#feature), arithmetic, comparisons, logic, text & regex, dates & timestamps, [`cast`](../expressions/arithmetic-and-precision.md#cast), [`quantize`](../expressions/arithmetic-and-precision.md#quantize), [`valid_on`](../expressions/comparison-and-logic.md#valid_on), [`aggregate`](../expressions/aggregates.md#aggregate) | [Expressions Reference](../expressions/README.md) |

---

## See Also

- [`Recipe`](../classes/recipe.md). Compile and validate a built recipe dict.
- [Dataset modeling guide](../../modeling.md). Worked multi-source recipes.
