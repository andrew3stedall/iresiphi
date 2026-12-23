const {test} = require('node:test');
const assert = require('node:assert/strict');
const {FPL, answer} = require('./fixtures/fpl_api.js');
const rsp = require('..');
const {recipe, fetchAll} = require('../dist/examples/fpl.js');

const replaced = (t, fetch) => { const before = globalThis.fetch; globalThis.fetch = fetch; t.after(() => { globalThis.fetch = before; }); };

test('totals and rolling averages are those worked out by hand', async () => {
  assert.equal(recipe.hash, FPL.hash);
  const result = await rsp.run(recipe, await fetchAll());
  const totals = [...result.rows('totals')].sort((a, b) => Number(b.points - a.points));
  assert.deepEqual(totals.map(row => [row.player, row.team, Number(row.games), Number(row.points), row.average, Number(row.best)]), FPL.expected.totals);
  const rolling = [...result.rows('rolling')].sort((a, b) => a.player < b.player ? -1 : a.player > b.player ? 1 : Number(a.gw - b.gw));
  assert.deepEqual(rolling.map(row => [row.player, Number(row.gw), Number(row.points), row.rolling_3, row._status]), FPL.expected.rolling);
});

test('it says why there is nothing to show', async t => {
  const start = structuredClone(FPL.responses);
  for (const event of start['bootstrap-static'].events) event.finished = false;
  replaced(t, answer(start));
  await assert.rejects(fetchAll(), /No gameweek of this season has finished yet/);
  replaced(t, async () => { throw new TypeError('fetch failed', {cause: new Error('no route to host')}); });
  await assert.rejects(fetchAll(), /Cannot reach the FPL API: no route to host/);
  replaced(t, async () => new Response('The game is being updated.', {status: 503}));
  await assert.rejects(fetchAll(), /Cannot reach the FPL API: HTTP 503/);
});
