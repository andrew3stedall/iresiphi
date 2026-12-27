// Exercise monthly deliveries and compare both saved workflows with installed Python.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const rsp = require('@iresiphi/node');

async function monthly() {
  const lines = rsp.source('lines', rsp.record({id: rsp.text(), item: rsp.text(), qty: rsp.decimal()},
    {identity: 'id'}), {array: ''});
  const rates = rsp.source('rates', rsp.record({item: rsp.text(), price: rsp.decimal()}, {identity: 'item'}));
  const price = lines.lookup(rates, {on: {item: lines.item}}).price;
  const authored = rsp.recipe('Freight', rsp.output('charges', {oneRowPer: lines,
    columns: {id: lines.id, charge: lines.qty.times(price)}}));
  authored.save('monthly.iresiphi');
  const recipe = rsp.load('monthly.iresiphi');
  assert.equal(recipe.hash, authored.hash);
  fs.writeFileSync('rates.csv', 'item,price\na,2.50\n');
  async function deliver(qty) {
    fs.writeFileSync('lines.json', JSON.stringify([{id: '1', item: 'a', qty}]));
    const result = await rsp.run(recipe, {lines: rsp.json('lines.json'), rates: rsp.csv('rates.csv')});
    const charge = result.batch('charges')[0].charge;
    result.close();
    return charge;
  }
  assert.equal(await deliver('2'), '5.00');
  await assert.rejects(deliver('bad'), {code: 'INVALID_DECIMAL'});
  assert.equal(await deliver('3'), '7.50');
  await assert.rejects(rsp.inspect(rsp.snowflake('rates.csv', {
    profile: 'test', database: 'test', table: 'test'
  })), /Snowflake requires the snowflake build feature/);
}

async function parity() {
  const cases = JSON.parse(fs.readFileSync('/baseline.json', 'utf8'));
  assert.equal(cases.length, 4);
  for (const [i, sample] of cases.entries()) {
    const authored = new rsp.Recipe(fs.readFileSync(path.join(process.env.DATA, sample.saved), 'utf8'));
    assert.equal(authored.hash, sample.hash);
    authored.save(i + '.iresiphi');
    const recipe = rsp.load(i + '.iresiphi');
    assert.equal(recipe.hash, sample.hash);
    const bindings = Object.fromEntries(sample.inputs.map(name => {
      const {name: id, ext} = path.parse(name);
      return [id, rsp[ext.slice(1)](path.join(process.env.DATA, sample.folder, name))];
    }));
    const destination = 'bundle-' + i;
    const result = await rsp.run(recipe, bindings, {destination});
    assert.equal(result.status, sample.status);
    result.close();
    const tables = await rsp.readBundle(destination);
    const normalize = value => JSON.parse(JSON.stringify(value, (_, v) =>
      typeof v === 'bigint' || typeof v === 'number' ? String(v) : v));
    assert.deepEqual(normalize(tables), normalize(sample.tables));
    console.log('Delivery', i + 1, 'passed', recipe.hash);
  }
}

monthly().then(() => parity().catch(() => {
  console.error('Saved workflow comparison failed');
  process.exitCode = 1;
}));
