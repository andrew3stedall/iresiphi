# `Field<K>`

[Home](../README.md) · [Classes](README.md) · **`Field`**

Descriptor interface representing one typed column or JSON pointer inside a [`RecordType`](record-type.md).

Create `Field` objects with the six top-level helper functions: `rsp.text()`, `rsp.decimal()`, `rsp.integer()`, `rsp.boolean()`, `rsp.date()`, and `rsp.month()`.

---

## Helper Constructors

```ts
rsp.text(options?: FieldOptions): Field<'text'>
rsp.decimal(options?: FieldOptions): Field<'decimal'>
rsp.integer(options?: FieldOptions): Field<'integer'>
rsp.boolean(options?: FieldOptions): Field<'boolean'>
rsp.date(options?: FieldOptions): Field<'date'>
rsp.month(): Field<'text'>
```

### `FieldOptions`

| Option | Type | Default | Description |
| --- | --- | --- | --- |
| `path` | `string` | `undefined` | Source column header (CSV/XLSX/SQLite) or JSON pointer (JSON/NDJSON, e.g. `'/customer/id'`) when different from the field's property name. |
| `nullable` | `boolean` | `false` | Whether missing (`null`) values are allowed in input data. When `false`, a missing value fails the run (`NULL_REQUIRED`). |

### Scalar Type Mapping

| Helper | `Field.kind` | `.iresiphi` Format Kind | Runtime Value in `Run.rows()` |
| --- | --- | --- | --- |
| `rsp.text()` | `'text'` | `'string'` | `string` (or `null`) |
| `rsp.decimal()` | `'decimal'` | `'decimal'` | `string` (exact decimal text, or `null`) |
| `rsp.integer()` | `'integer'` | `'int64'` | `bigint` (or `null`) |
| `rsp.boolean()` | `'boolean'` | `'boolean'` | `boolean` (or `null`) |
| `rsp.date()` | `'date'` | `'date'` | `string` (`'YYYY-MM-DD'`, or `null`) |
| `rsp.month()` | `'text'` (`month: true`) | `'string'` | `string` (`'YYYY-MM'`) |

---

## Properties

| Property | Type | Description |
| --- | --- | --- |
| `kind` | `readonly K` | Logical field type: `'text' \| 'decimal' \| 'integer' \| 'date' \| 'boolean'`. |
| `path` | `readonly string \| undefined` | Optional explicit column name or JSON pointer. |
| `nullable` | `readonly boolean` | `true` if missing values are allowed; `false` otherwise. |
| `month` | `readonly boolean` | `true` only for `rsp.month()` population period fields. |

---

## Example

```ts
import * as rsp from '@iresiphi/node';

const InvoiceLine = rsp.record({
  lineId: rsp.text({path: 'Line ID'}),
  lookupCode: rsp.text({path: 'lookup'}), // avoids reserved name "lookup"
  amount: rsp.decimal(),
  note: rsp.text({nullable: true}),
}, {identity: 'lineId'});
```

---

## Edge Cases & Gotchas

- **Per-source overrides**: When two files use the same `RecordType` with different headers, override per source using `rsp.source('lines', InvoiceLine, {fields: {amount: 'Total Amount'}})`. Precedence is `source({header / fields / nested})` → `Field.path` → property name (prefixed with `'/'` for JSON sources with `array`).
- **Passing a `Field` instead of a row `Expr`**: Passing `InvoiceLine.fields.amount` into `output({columns})` throws `TypeError`; always read fields from a [`Row`](row.md) handle (`lines.amount`).
- **CSV empty cells**: An empty CSV cell is `null` for non-text fields (failing if `nullable: false`), but is `''` (empty string) for `rsp.text()` unless `''` is included in `rsp.csv(path, {nullTokens: ['', '\\N']})`.
- **Identity fields**: An `identity` field can never be `null` in input data (`NULL_IDENTITY`), regardless of `nullable`.

---

## See Also

- [`RecordType<F>`](record-type.md) — grouping fields into a schema
- [`Row<F>`](row.md) — reading fields as typed [`Expr`](expr.md) values
- [Types & Document Schema](../types/README.md) — exact scalar domains
