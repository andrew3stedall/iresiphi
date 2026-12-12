# Node.js bindings

The source-only `bindings/node` package supports Node **22 and 24** on Linux
**glibc x86_64**. Nothing is published to npm. Browser, Deno, Bun,
Windows and macOS are outside this contract.

Install Rust 1.94.0, a C compiler, and Node 22 or 24. From the repository root:

```sh
cd bindings/node
npm ci
npm run build
npm test
npm run typecheck
```

## Write a recipe

Describe the records in each file, say how they relate, and calculate with
methods. The compiler catches a misspelled field, lookup key or output column,
and a calculation that mixes types. What it cannot see, such as combining values
of different rows, throws on the line that holds it.

```ts
import * as rsp from '@iresiphi/node';

const Line = rsp.record({
  id: rsp.text(),
  sku: rsp.text(),
  sold: rsp.date(),
  quantity: rsp.decimal(),
  charged: rsp.decimal(),
}, {identity: 'id'});

const Price = rsp.record({
  id: rsp.text(),
  sku: rsp.text(),
  price: rsp.decimal(),
  start: rsp.date(),
  end: rsp.date({nullable: true}),
}, {identity: 'id'});

const lines = rsp.source('lines', Line);
const prices = rsp.source('prices', Price);

const price = lines.lookup(prices, {
  on: {sku: lines.sku},
  when: rsp.validOn(lines.sold, prices.start, prices.end),
});
const expected = lines.quantity.times(price.price).round(2);

export const recipe = rsp.recipe('Price check', rsp.output('review', {
  oneRowPer: lines,
  columns: {
    id: lines.id,
    charged: lines.charged,
    expected,
    variance: lines.charged.minus(expected),
  },
}));
```

The [Python guide](authoring.md) explains every part. The names are the same here
in camel case, and options go in an object. These differ:

| Python | TypeScript |
| --- | --- |
| `a + b`, `a - b`, `a * b` | `a.plus(b)`, `a.minus(b)`, `a.times(b)` |
| `a == b`, `a < b`, `a <= b`, `a > b`, `a >= b` | `a.equals(b)`, `a.lessThan(b)`, `a.atMost(b)`, `a.moreThan(b)`, `a.atLeast(b)` |
| `a & b`, `a \| b`, `~a` | `a.and(b)`, `a.or(b)`, `a.not()` |
| `Decimal("1.10")`, `date(2026, 1, 31)` | `'1.10'`, `'2026-01-31'` beside a decimal or a date |
| `100 - value`, or a `Decimal` as a column | `rsp.constant('decimal', 100).minus(value)` |
| `class Rate(rsp.Record, identity="id")` | `rsp.record({...}, {identity: 'id'})` |
| `class CustomerMonth(Customer)` with a `month` | `Customer.with({month: rsp.month()})` |
| `line: InvoiceLine` as a parameter | `line: rsp.RowOf<typeof InvoiceLine>` |

Join conditions with `.and()`, never `&&`. JavaScript gives `a && b` the value
of `b` alone, and neither the compiler nor the library can see that.

[bindings/node/examples](../bindings/node/examples) has an invoice review, a
summary of it, sales and targets by customer and month, and nested JSON invoices.
Each compiles to the same recipe, with the same hash, as the Python example of
that name.

## Build and package

`npm run build` also compiles `src/authoring.ts` into `dist/`, which the type
check and the tests read. Build before you run them.

This builds the development-profile napi-rs addon. Its standalone Cargo.lock
pins the addon dependency graph; no Cargo workspace is added. The root crate's
lockfile, Python wheel build and sdist include list are unchanged. Local x86 CI
builds and tests the addon on Node 22 and 24. See [CI rules](ci.md).

## Run a recipe

Run this example from `bindings/node` after building (the fixture is included):

```js
const fs = require('node:fs');
const path = require('node:path');
const {Recipe, run} = require('.');
(async () => {
  const golden = JSON.parse(fs.readFileSync('../../tests/fixtures/two_suppliers.parity.json'));
  const recipe = new Recipe(golden.canonical_json);
  const root = path.resolve('test/fixtures');
  const bindings = Object.fromEntries(['a', 'b', 'mapping', 'rates', 'components', 'enrichment'].map(id => {
    const adapter = id === 'enrichment' ? 'xlsx' : ['a', 'b'].includes(id) ? 'json' : 'csv';
    return [id, {path: path.join(root, `${id}.${adapter}`), adapter,
      settings: adapter === 'xlsx' ? {sheet: 'Review', header_row: 1} : {}}];
  }));
  const controller = new AbortController();
  const result = await run(recipe, bindings, {
    allowed_read_roots: [root], allowed_output_roots: [root]
  }, {signal: controller.signal});
  console.log(recipe.hash, result.status, result.batch('a_review'));
  result.close(); recipe.close();
})().catch(error => { console.error(error.record, error.report?.status); process.exitCode = 1; });
```

Use `destination` alongside `signal` to deliver a bundle to a new directory.
`validate(bindings, policy, 'full')` and `explain(bindings, policy)` use the core's
bound checks. Runs use napi-rs workers and return promises. Abort requests the
core cancellation token; cancellation is cooperative. Rejected runs carry
`error.record`, `error.report` and `error.report_id`, including cancelled reports.

`new Recipe()` also takes the text of a saved recipe, or a document typed as
`RecipeDocument` that uses the Rust tagged literal format. Decimal fields declare `{"kind": "decimal"}` without precision
or scale, decimal literals are tagged exact decimal strings (`{"kind": "decimal", "value": "..."}`),
and Int64 literals are tagged decimal integer strings. Output Int64 values are
`bigint`, decimal values are exact strings (preserving written fractional digits,
including trailing zeros), and dates
are ISO strings. Metadata integers are also `bigint`, parsed without a double.
Safe integer JavaScript numbers are accepted for structural fields such as scale
and limits; fractional numbers, callbacks and live objects are rejected. Use
`toJson()` to save a recipe without converting its exact literals.

Recipe and run handles own their data. `close()` is idempotent and further reads
raise `HANDLE_CLOSED`. Started runs snapshot their arguments; closing the recipe
does not cancel them. Batches are copies, limited to 8192 rows per call. Memory
reports and evidence are materialized in full at completion; use bundle delivery
for outputs where copying a complete report is too costly. No streaming or
zero-copy transport is claimed. Bound validate/explain calls are synchronous.
