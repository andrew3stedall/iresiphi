# Iresiphi for Node.js

This alpha developer preview runs on Linux x64 with glibc 2.28 or later and
Node 22 or 24. The package contains a native addon. Snowflake requires a source
build. PostgreSQL and cloud storage are experimental.

```sh
npm install @iresiphi/node@0.1.0
```

```js
const rsp = require('@iresiphi/node');
const Item = rsp.record({id: rsp.text(), price: rsp.decimal()}, {identity: 'id'});
const items = rsp.source('items', Item, {array: ''});
const recipe = rsp.recipe('Prices', rsp.output('prices', {
  oneRowPer: items, columns: {id: items.id, price: items.price}
}));
rsp.run(recipe, {items: rsp.json(Buffer.from('[{"id":"a","price":1.20}]'))})
  .then(run => {
    console.log(run.batch('prices'));
    run.close();
  });
```

Use original JSON bytes for exact decimal input. Results are materialized in
memory unless you specify a destination. See the
[Node guide](https://github.com/andrew3stedall/iresiphi/blob/main/docs/node.md)
and [support matrix](https://github.com/andrew3stedall/iresiphi/blob/main/docs/support.md).
