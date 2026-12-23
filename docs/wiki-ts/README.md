# Iresiphi TypeScript / Node.js Developer Reference (0.1.0)

[Home](README.md) · [All Symbols (A–Z)](all-symbols.md) · [Writing a Recipe](writing/README.md) · [Classes](classes/README.md) · [Functions & Files](functions/README.md) · [Types & Document Schema](types/README.md)

This is the **Iresiphi TypeScript / Node.js API Reference** for `@iresiphi/node` (`0.1.0`, recipe format `0.1`, Node.js 22 and 24).

Iresiphi lets you write source-preserving, exact-arithmetic data recipes in TypeScript and execute them in Rust. You declare row schemas ([`RecordType`](classes/record-type.md)), join related datasets ([`Row`](classes/row.md)), build typed expressions ([`Expr`](classes/expr.md)), and define result tables ([`Output`](classes/output.md)). TypeScript compiles those declarations into a portable `.iresiphi` [`Recipe`](classes/recipe.md) document. Rust validates it, executes it deterministically over local files (`csv`, `json`, `ndjson`, `xlsx`, `sqlite`, plus experimental `parquet`, `arrow`, cloud object storage, `postgres`, and `snowflake` sources), and returns exact values (`string` for decimals, ISO dates, and UTC RFC 3339 timestamps, `bigint` for Int64, `boolean`, `null`) with row-level status and audit evidence.

New to `@iresiphi/node`? Follow the [Node.js setup and build guide](../node.md) to build the native addon from source before running the examples below.

---

## How Iresiphi Works (Top-Down)

```text
  1. Author (TypeScript)          2. Compile & Check (Rust)       3. Bind & Execute (Rust)          4. Read Results (Node.js)
 ┌─────────────────────────┐     ┌─────────────────────────┐     ┌──────────────────────────┐      ┌───────────────────────────┐
 │ rsp.record({...})       │     │ rsp.recipe(...)         │     │ rsp.csv / json / ndjson  │      │ result.rows('totals')     │
 │ rsp.source(...)         │────▶│ Validated Recipe handle │────▶│ rsp.xlsx / sqlite        │─────▶│ result.batches(...)       │
 │ .lookup() / .details()  │     │ Canonical SHA-256 hash  │     │ Policy & AbortSignal     │      │ result.evidence(...)      │
 │ rsp.output(...)         │     │ .validate() / .explain()│     │ await rsp.run(...)       │      │ await rsp.readBundle(dir) │
 └─────────────────────────┘     └─────────────────────────┘     └──────────────────────────┘      └───────────────────────────┘
```

Follow this reference **from top to bottom** in the order you build and run a recipe:

| Step | Goal | Start Here | Key Classes & Functions |
| --- | --- | --- | --- |
| **1. Author a Recipe** | Declare schemas, join datasets, write exact expressions, define outputs, windows, & populations. | [Writing a Recipe](writing/README.md) | [`RecordType`](classes/record-type.md), [`Field`](classes/field.md), [`Row`](classes/row.md), [`Expr`](classes/expr.md), [`Output`](classes/output.md), `record`, `source`, `population`, `output`, `stack`, `window`, `graduated`, `recipe` |
| **2. Bind Files & Policy** | Point each source ID at a local file or database table; configure optional `Policy` roots, limits, placement, and evidence. | [Functions & Files](functions/README.md) · [Types](types/README.md#policy-and-policyoptions) | `csv`, `json`, `ndjson`, `xlsx`, `sqlite`, `Policy` (experimental: `parquet`, `arrow`, `postgres`, `snowflake`) |
| **3. Validate, Plan & Run** | Inspect plans without reading rows, save/load `.iresiphi` files, execute asynchronously with `AbortSignal`. | [Classes](classes/README.md) · [Functions & Files](functions/README.md) | [`Recipe`](classes/recipe.md), [`Pipeline`](classes/pipeline.md), `load`, `plan`, `run` |
| **4. Read Results & Bundles** | Iterate exact rows or bounded batches, inspect manifest/schema/evidence, or read a committed bundle directory. | [`Run`](classes/run.md) | [`Run`](classes/run.md), `readBundle` |
| **5. Handle Errors** | Catch structured Rust diagnostics by stable `code` and `phase`, and close `error.report`. | [`IresiphiError`](classes/iresiphi-error.md) | [`IresiphiError`](classes/iresiphi-error.md), `Diagnostic` |
| **Types & `.iresiphi` Document** | Exact scalar mappings, runtime options, and low-level `RecipeDocument` JSON types. | [Types & Document Schema](types/README.md) | `Scalar`, `Policy`, `Binding`, `RecipeDocument`, `Expression` |
| **Complete Lookup** | Find any exported class, function, type, method, or property alphabetically. | [All Symbols (A–Z)](all-symbols.md) | Every exported symbol in `@iresiphi/node` |

---

## Quick Start

```ts
import * as rsp from '@iresiphi/node';

const Order = rsp.record({
  order_id: rsp.text(),
  sku: rsp.text(),
  qty: rsp.decimal(),
}, {identity: 'order_id'});

const Price = rsp.record({
  sku: rsp.text(),
  unit_price: rsp.decimal(),
}, {identity: 'sku'});

const orders = rsp.source('orders', Order);
const prices = rsp.source('prices', Price);
const price = orders.lookup(prices, {on: {sku: orders.sku}});

const recipe = rsp.recipe('Order totals', rsp.output('totals', {
  oneRowPer: orders,
  columns: {
    order_id: orders.order_id,
    total: orders.qty.times(price.unit_price).round(2),
  },
}));

const files = {
  orders: rsp.csv('orders.csv'),
  prices: rsp.csv('prices.csv'),
};

const result = await rsp.run(recipe, files);
try {
  for (const row of result.rows('totals')) {
    console.log(row.order_id, row.total, row._status);
  }
} finally {
  result.close();
  recipe.close();
}
```

---

## Key Rules & Agent Quick-Reference

Keep these invariants in mind when writing or generating TypeScript code for `@iresiphi/node`:

1. **Never use JavaScript operators on `Expr`**: Use `.plus()`, `.minus()`, `.times()`, `.divide(b, {scale})`, `.negate()`, `.abs()`, `.equals()`, `.lessThan()`, `.atMost()`, `.moreThan()`, `.atLeast()`, `.and()`, `.or()`, `.not()`.
2. **Never use `&&`, `||`, `!`, or `===` on `Expr`**: JavaScript's `a && b` silently evaluates to `b` without any error from TypeScript or the runtime! Always write `a.and(b)`, `a.or(b)`, `a.not()`, `a.equals(b)`.
3. **Never use fractional JavaScript `number` literals for decimals**: Write `'1.10'` beside a decimal `Expr`, or `rsp.constant('decimal', '1.10')` when standing alone. Safe integer `number` or `bigint` is accepted for whole numbers. Dates are ISO strings like `'2026-01-31'`.
4. **Output scalar types**: Decimals, ISO dates, and UTC RFC 3339 timestamps are returned as exact `string`s (preserving trailing zeros); Int64 values and integer metadata (including `rowCount()` and manifest counts) are `bigint`; booleans are `boolean`; nulls are `null`.
5. **Test nulls with `.isNull()`**: Passing `null` or `undefined` to `.equals()` throws `TypeError`; write `expr.isNull()` or `expr.isNull().not()`.
6. **Unmatched lookups are kept, not dropped**: Every output table has `_status` (`'matched'`, `'unmatched'`, `'ambiguous'`, `'duplicate'`, or `'unresolved'` for groups) and `_reason`. Pass `strict: true` to `.lookup()` only when lookup failures should fail the run.
7. **Always close `Recipe` and `Run` handles**: Call `.close()` in a `finally` block (including `error.report?.close()` in `catch` blocks). Using a closed handle throws [`IresiphiError`](classes/iresiphi-error.md) with `code === 'HANDLE_CLOSED'`.
8. **Branch on `error.code` and `error.phase`**: `error.message` is human-readable and not a stable API contract; raw data values are never included unless `policy.diagnostic_values` is `true`.

---

## Python ↔ TypeScript Quick Translation

| Python (`iresiphi`) | TypeScript (`@iresiphi/node`) |
| --- | --- |
| `class Rate(rsp.Record, identity="id"): ...` | `const Rate = rsp.record({...}, {identity: 'id'})` |
| `class CustomerMonth(Customer): month = rsp.month()` | `const CustomerMonth = Customer.with({month: rsp.month()})` |
| `a + b`, `a - b`, `a * b` | `a.plus(b)`, `a.minus(b)`, `a.times(b)` |
| `a.divide(b, scale=4, on_zero="null")` | `a.divide(b, {scale: 4, onZero: 'null'})` |
| `-a`, `abs(a)` | `a.negate()`, `a.abs()` |
| `rsp.join_text([a, b], "-")` | `rsp.joinText([a, b], '-')` |
| `a == b`, `a < b`, `a <= b`, `a > b`, `a >= b` | `a.equals(b)`, `a.lessThan(b)`, `a.atMost(b)`, `a.moreThan(b)`, `a.atLeast(b)` |
| `a & b`, `a \| b`, `~a` | `a.and(b)`, `a.or(b)`, `a.not()` |
| `Decimal("1.10")`, `date(2026, 1, 31)` | `'1.10'`, `'2026-01-31'` beside an `Expr`, or `rsp.constant('decimal', '1.10')` |
| `rsp.run(recipe, files, cancel=token, destination=d, bundle_format="parquet")` | `await rsp.run(recipe, files, {signal: controller.signal, destination: d, bundleFormat: 'parquet'})` |
| `rsp.read_bundle(dir)` | `await rsp.readBundle(dir)` |
| `line: InvoiceLine` | `line: rsp.RowOf<typeof InvoiceLine>` |

---

## See Also

- [Node.js setup & build guide](../node.md). Building the native addon, running tests, and typechecking.
- [Python Developer Reference](../wiki/README.md). Equivalent reference for the Python package.
- [Runnable TypeScript examples](../../bindings/node/examples). `order_totals.ts`, `invoice_review.ts`, `supplier_summary.ts`, `customer_month.ts`, `nested_invoices.ts`, `stacked_freight.ts`.
