# `RecordType<F>`

[Home](../README.md) · [Classes](README.md) · **`RecordType`**

Schema object describing what one row of a dataset holds: its typed [`Field`](field.md) definitions, its unique `identity` fields, and its conceptual `grain` fields.

Created by [`rsp.record(fields, options)`](../writing/README.md#record) and passed to [`rsp.source()`](../writing/README.md#source) or [`rsp.population()`](../writing/README.md#population).

---

## How It Is Created

```ts
rsp.record<F extends Fields>(
  fields: F & {lookup?: never; details?: never},
  options: {
    identity: (keyof F & string) | readonly (keyof F & string)[];
    grain?: (keyof F & string) | readonly (keyof F & string)[];
  },
): RecordType<F>
```

### Arguments

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `fields` | `F` | *(required)* | Object mapping field names to [`Field`](field.md) descriptors (`text()`, `decimal()`, `integer()`, `boolean()`, `date()`, `timestamp()`, `month()`, `period()`). |
| `options.identity` | `string \| readonly string[]` | *(required)* | Field name(s) that uniquely identify a single record in a source. Duplicate identities fail the run (`DUPLICATE_IDENTITY`). |
| `options.grain` | `string \| readonly string[]` | `options.identity` | Field name(s) describing what a record represents conceptually when different from `identity` (e.g. `identity: 'id', grain: ['sku', 'start']`). |

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `fields` | `readonly F` | Map of declared field names to [`Field`](field.md) descriptors. |
| `identity` | `readonly string[]` | Normalized list of identity field names. |
| `grain` | `readonly string[]` | Normalized list of grain field names (defaults to `identity`). |

---

## Methods

| Method | Signature | Description |
| --- | --- | --- |
| [`with`](#with) | `recordType.with(more)` | Return a new `RecordType<F & G>` adding fields while preserving `identity` and `grain`. |

### `with`

Create a derived `RecordType` containing all fields of `this` plus `more`.

#### Syntax

```ts
recordType.with<G extends Fields>(
  more: G & {lookup?: never; details?: never},
): RecordType<F & G>
```

#### Arguments

- **`more`** *(required)*: Additional [`Field`](field.md) descriptors to merge onto the record.

#### Returns

A new `RecordType<F & G>` keeping the parent's `identity` and `grain`. Commonly used to create a [`population()`](../writing/README.md#population) record by adding `{month: rsp.month()}`.

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const Customer = rsp.record({
  id: rsp.text(),
  region: rsp.text(),
}, {identity: 'id'});

// Extend Customer for a calendar-month population:
const CustomerMonth = Customer.with({month: rsp.month()});

const customers = rsp.source('customers', Customer);
const activeMonths = rsp.population('customer_month', CustomerMonth, {
  each: customers,
  months: ['2026-01', '2026-02'],
});
```

---

## Edge Cases & Gotchas

- **Reserved field names**: Declaring a field named `lookup` or `details` is rejected at both compile time (type `{lookup?: never; details?: never}`) and runtime (`TypeError`). Rename the property and pass `{path: 'lookup'}` on the field or in `source(..., {fields: ...})`.
- **Unknown `identity` or `grain` field**: TypeScript rejects misspelled names at compile time; untyped JavaScript callers get a `TypeError` with a close-match typo suggestion.
- **Passing a `RecordType` where a `Row` is expected**: Passing `Customer` instead of `customers` (what `source()` returned) to `lookup()`, `details()`, `population({each})`, or `output({oneRowPer})` throws `TypeError`.
- **Type annotation for helper functions**: To type a function parameter that accepts rows of a `RecordType`, use [`rsp.RowOf<typeof Customer>`](row.md#rowof).

---

## See Also

- [`Field<K>`](field.md). Declaring individual typed fields.
- [`Row<F>`](row.md). Row handles returned by `source()` and `population()`.
- [Writing a Recipe](../writing/README.md). Full authoring walkthrough.
