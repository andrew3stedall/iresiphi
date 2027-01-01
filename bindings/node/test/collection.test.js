'use strict';
// Results that are dropped without `close`. In a file of its own, and so in a process of its own,
// because what other tests leave behind can start a garbage collection too.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const rsp = require('..');

test('results that nobody closes are collected as their rows fill the memory', async t => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-collection-'));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  const file = path.join(root, 'items.csv');
  fs.writeFileSync(file, 'id,amount\n' + Array.from({length: 50_000}, (_, i) => `key${i},${i}.25\n`).join(''));
  const Item = rsp.record({id: rsp.text(), amount: rsp.decimal()}, {identity: 'id'});
  const items = rsp.source('items', Item);
  const recipe = rsp.recipe('Items', rsp.output('out', {oneRowPer: items, columns: {id: items.id, amount: items.amount}}));
  // JavaScript sees a small handle for each, so none goes unless it is told how large the rows are.
  const results = [];
  for (let run = 0; run < 14; run++) results.push(new WeakRef(await rsp.run(recipe, {items: rsp.csv(file)})));
  assert.ok(results.some(result => result.deref() === undefined));
});
