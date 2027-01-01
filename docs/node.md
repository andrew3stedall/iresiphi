# Node.js bindings

For the complete top-down API reference, with a dedicated page for every class and handle type, parameters, examples, and edge cases, see the [TypeScript / Node.js Developer Reference](wiki-ts/README.md).

The source-only `bindings/node` package is experimental in 0.1.0 ([support matrix](support.md)).
The local build targets Node **22 and 24**. Linux **glibc x86_64** is tested in local CI.
Linux ARM64, macOS Apple Silicon, and Windows x86_64 source builds are experimental and still need native qualification ([windows.md](windows.md)). Nothing is published to npm. Browsers, Deno, and Bun are not supported.

Install Rust 1.94.0, a C compiler, and Node 22 or 24. From the repository root:

```sh
cd bindings/node
npm ci
npm run build
npm test
npm run typecheck
```

To use the built package from another local Node.js project, install the local directory:

```sh
npm install /path/to/iresiphi/bindings/node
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
| `a.divide(b, scale=4, on_zero="null")` | `a.divide(b, {scale: 4, onZero: 'null'})` |
| `-a`, `abs(a)` | `a.negate()`, `a.abs()` |
| `rsp.join_text([a, b], "-")` | `rsp.joinText([a, b], '-')` |
| `a & b`, `a \| b`, `~a` | `a.and(b)`, `a.or(b)`, `a.not()` |
| `Decimal("1.10")`, `date(2026, 1, 31)` | `'1.10'`, `'2026-01-31'` beside a decimal or a date |
| `100 - value`, or a `Decimal` as a column | `rsp.constant('decimal', 100).minus(value)` |
| `class Rate(rsp.Record, identity="id")` | `rsp.record({...}, {identity: 'id'})` |
| `class CustomerMonth(Customer)` with a `month` | `Customer.with({month: rsp.month()})` |
| `line: InvoiceLine` as a parameter | `line: rsp.RowOf<typeof InvoiceLine>` |

Join conditions with `.and()`, never `&&`. JavaScript gives `a && b` the value
of `b` alone, and neither the compiler nor the library can see that.

[bindings/node/examples](../bindings/node/examples) has seven recipes: player form from the live FPL API ([the quickstart](quickstart.md)), an invoice review, a
summary of it, order totals summarised twice, sales and targets by customer and
month, nested JSON invoices, and stacked freight layouts. Each compiles to the same recipe,
with the same hash, as the Python example of that name.

## Build and package

`npm run build` compiles the native addon and compiles `src/authoring.ts` and `src/files.ts` into `dist/`, which the type check and tests read. Build before you run them.

```sh
cd bindings/node
npm ci
npm run build
npm test
npm run typecheck
```

This builds the development-profile napi-rs addon. Its standalone Cargo.lock
pins the addon dependency graph; no Cargo workspace is added. Local x86 CI
builds and tests the addon on Node 22 and 24. See [CI rules](ci.md).

## Look at a file first

`await rsp.inspect(rsp.csv('sales.csv'), {key: 'Invoice'})` says what columns a file has,
which types and formats read each of them, whether the key is unique, and which rows may
be totals. `rsp.inspect(rsp.xlsx('book.xlsx'))` looks at every sheet.

## Run a recipe

Name the file for each source and run. The [project README](../README.md#typescript)
has a whole program.

```ts
const controller = new AbortController();
const result = await rsp.run(recipe, {
  lines: rsp.csv('lines.csv'),
  prices: rsp.csv('prices.csv'),
}, {signal: controller.signal});
for (const row of result.rows('review')) console.log(row.id, row.variance, row._status);
```

`rsp.json`, `rsp.ndjson`, `rsp.xlsx(path, {sheet})` or `rsp.xlsx(path, {range})`, and `rsp.sqlite(path, {table})` name
the other supported file types. Experimental bindings `rsp.pdf(path, {mode, ocr: 'never'})`, `rsp.parquet(path)`,
`rsp.arrow(path)`, `rsp.postgres(address, {database, user, table, schema?})` and
`rsp.snowflake(config, {profile, database, table, schema?})` are also exported; see the [support matrix](support.md#sources) for their limits. `recipe.save(path)` writes a new `.iresiphi` file, indented one field or
item to a line so that Git shows an edit where it was made, and `rsp.load(path)` opens one, in
either language. Both forms of the file have the same hash.

The third argument holds the settings: `destination` writes the outputs to a new
directory, `bundleFormat` selects `'csv'` (default), `'parquet'`, or `'arrow'` when
`destination` is set, `signal` cancels the run, and `policy` limits it. Without a policy that
lists roots, a run reads the files you name and writes to `destination`, and nothing
else. `run(recipe, files, policy, settings)` also works. To prepare a run without opening
files yet, call `rsp.plan(recipe, files, policy)`, which returns a `Pipeline` with
`explain()`, `collect()`, and `run(destination, settings)`.

`await rsp.readBundle(destination)` reads the tables of that directory, by name, with
the same values as `result.rows`.

`recipe.validate(files, policy, 'full')` and `recipe.explain(files, policy)` use the
core's bound checks, and the policy is optional there too.

`recipe.draw(files, result)` returns one HTML page that shows how the files become the
outputs, and which field matches which. Both arguments are optional. See
[what the page shows](wiki-ts/classes/recipe.md#draw).

Runs use napi-rs workers and return promises. Abort requests the
core cancellation token; cancellation is cooperative. A rejected run's
`error.message` gives the code, where it happened and how to fix it. `error.record` has
each of those by itself, and `error.report` and `error.report_id` the run's report,
including for a cancelled run.

`new Recipe()` also takes the text of a saved recipe, or a document typed as
`RecipeDocument` that uses the Rust tagged literal format. Decimal fields declare `{"kind": "decimal"}` without precision
or scale, decimal literals are tagged exact decimal strings (`{"kind": "decimal", "value": "..."}`),
and Int64 literals are tagged decimal integer strings. Output Int64 values are `bigint`, decimal values are exact strings (preserving
written fractional digits, including trailing zeros), dates are ISO `YYYY-MM-DD`
strings, and timestamps are canonical UTC RFC 3339 strings. Metadata integers
are also `bigint`, parsed without a double.
Safe integer JavaScript numbers are accepted for structural fields such as scale
and limits; fractional numbers, callbacks and live objects are rejected. Use
`save()` or `toJson()` to keep a recipe without converting its exact literals.

Recipe and run handles own their data. `close()` is idempotent and further reads
raise `HANDLE_CLOSED`. Started runs snapshot their arguments; closing the recipe
does not cancel them. Batches are copies, as [Reading a run](#reading-a-run)
says. Bound validate/explain calls are synchronous.

On JSON and NDJSON bindings, use `allowAbsentFields: ["discount"]` to allow a
nullable field to be missing from every record of a delivery. An explicit null
on the path counts as supplied. Empty sources pass.

Summary values follow declaration order after the grouping keys. The schema
lists columns in the same order as the stored bundle. JavaScript enumerates
integer-index keys first. Iterate the schema when names look like integers.

Every file helper rejects unknown option names and suggests the nearest spelling.
Parsed JSON refuses unsafe whole numbers at any depth. A safe integer can still
have been rounded from a fraction, and a Number loses trailing zeros. Use bigint
from the original digits for whole numbers. Only original Buffer or Uint8Array
bytes preserve the token. Converting an already rounded Number cannot recover it.

### Several runs at once

A run holds one thread of Node's shared pool until it ends, and the pool has four by default.
File reads, DNS lookups and some cryptography use the same threads, so four runs at once hold
them up, and a queued run that is aborted waits for a free thread before it rejects. Limit how
many runs go at once to fewer than the pool has threads. To allow more, set
`UV_THREADPOOL_SIZE` in the environment before Node starts, for example
`UV_THREADPOOL_SIZE=8 node review.js`. Each run also uses up to six threads of its own.

A fault inside the library, such as a decoder that fails on a badly damaged file, rejects or
throws an `IresiphiError` with the code `INTERNAL_ERROR`. It does not end the process.

### Reading a run

Preparing inputs is synchronous. The worker materializes the result in native
memory. Awaiting the run returns a handle. Each call to `batch` decodes only
the requested rows synchronously. The default and maximum size for `batch`,
`batches` and `rows` is the policy's `limits.batch_rows`, clamped to 1–8192.
A larger request fails even at the end of the table. Iterators advance
independently and stop with `HANDLE_CLOSED` after close.

`result.close()` releases the rows at once. A result that nothing refers to is released
when JavaScript next collects garbage, which can be later than you want for large results.

`manifest`, `diagnostics` and `evidence()` copy the entire requested record or
list synchronously. Prefer a destination for large results. `readBundle` reads
the whole bundle and converts all its rows on return.

Thrown errors expose their diagnostic fields directly. `message` includes advice,
`record.message` holds the raw diagnostic, and `others` contains additional
faults. Inspection can report `timestamp` as both storage and reading type.

### Linux preview package

The archive targets Linux x64 with glibc 2.28 or later and Node 22 or 24.
Unsupported hosts receive `ERR_IRESIPHI_UNSUPPORTED_HOST` unless npm rejects
installation first. The addon ships without Snowflake. For a source build with
that connector, run `cargo build --locked --features snowflake` in
`bindings/node` and copy `target/debug/libiresiphi_node.so` to `iresiphi.node`.
