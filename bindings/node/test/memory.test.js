const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const rsp = require('..');

const Goal = rsp.record({week: rsp.integer(), player: rsp.text(), minute: rsp.integer()}, {identity: ['week', 'player', 'minute']});
const Player = rsp.record({id: rsp.text(), name: rsp.text()}, {identity: 'id'});
const goals = rsp.source('goals', Goal, {header: {week: '/week'}, nested: [
  ['/players', {player: '/id'}], ['/goals', {minute: '/minute'}]]});
const players = rsp.source('players', Player, {array: ''});
const nested = rsp.recipe('Goals', rsp.output('out', {oneRowPer: goals, columns: {
  week: goals.week, name: goals.lookup(players, {on: {id: goals.player}}).name, minute: goals.minute}}));
const WEEKS = [
  {week: 1, players: [{id: 'a', goals: [{minute: 3}, {minute: 9}]}]},
  {week: 2, players: [{id: 'é"\\', goals: [{minute: 90}]}, {id: 'a', goals: []}]}];
const PLAYERS = [{id: 'a', name: 'Ann'}, {id: 'b', name: 'Bo'}];

const Amount = rsp.record({id: rsp.integer(), amount: rsp.decimal()}, {identity: 'id'});
const amounts = rsp.source('amounts', Amount, {array: ''});
const flat = rsp.recipe('Amounts', rsp.output('out', {oneRowPer: amounts, columns: {id: amounts.id, amount: amounts.amount}}));

const bytes = value => Buffer.from(JSON.stringify(value));
const rows = async (recipe, files, policy) => [...(await rsp.run(recipe, files, {policy})).rows('out')];
const refused = async (code, promise) => {
  let caught;
  await assert.rejects(promise, error => { caught = error; return error.code === code; });
  return caught;
};
function temporary(t) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-memory-')));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  return (name, value) => { fs.writeFileSync(path.join(root, name), bytes(value)); return path.join(root, name); };
}

test('a file, bytes and a parsed value give the same rows and hash', async t => {
  const write = temporary(t), hash = nested.hash;
  const weeks = WEEKS.map((week, i) => write(`${i}.json`, week)), roster = write('players.json', PLAYERS);
  const want = await rows(nested, {goals: rsp.json(weeks), players: rsp.json(roster)});
  assert.deepEqual(want.map(row => [row.week, row.name, row.minute]), [[1n, 'Ann', 3n], [1n, 'Ann', 9n], [2n, null, 90n]]);
  for (const files of [
    {goals: rsp.json(WEEKS.map(bytes)), players: rsp.json(new Uint8Array(bytes(PLAYERS)))},
    {goals: rsp.json(WEEKS), players: rsp.json([PLAYERS])},
    {goals: rsp.json([weeks[0], WEEKS[1]]), players: rsp.json([bytes(PLAYERS)])},
  ]) assert.deepEqual(await rows(nested, files), want);
  assert.equal(nested.hash, hash);
});

test('a parsed list is wrapped to be one document', async () => {
  const list = [{id: 1, amount: 5}, {id: 2, amount: 7}];
  assert.equal((await rows(flat, {amounts: rsp.json([list])})).length, 2);
  const error = await refused('INVALID_PROJECTION', rsp.run(flat, {amounts: rsp.json(list)}));
  assert.match(error.remediation, /json\(\[response\]\)/);
  assert.equal(error.subject, 'source:amounts');
  assert.match((await refused('INVALID_BINDING', rsp.run(flat, {amounts: rsp.json([])}))).remediation, /json\(\[response\]\)/);
});

test('numbers are read by their shortest decimal form', async () => {
  const read = async amount => (await rows(flat, {amounts: rsp.json([[{id: 1, amount}]])}))[0].amount;
  for (const [given, want] of [[1.10, '1.1'], [1e-7, '0.0000001'], [-1.5e-9, '-0.0000000015'],
    [0, '0'], [-0, '0'], [2n ** 70n, String(2n ** 70n)]]) assert.equal(await read(given), want);
  assert.equal((await rows(flat, {amounts: rsp.json(Buffer.from('[{"id":1,"amount":1.10}]'))}))[0].amount, '1.10');
  for (const given of [NaN, Infinity, -Infinity])
    assert.match((await refused('INVALID_BINDING', read(given))).message, /NaN or infinite/);
});

test('what is not JSON names the source and not the value', async () => {
  const loop = []; loop.push(loop);
  for (const [given, code, word] of [
    [Buffer.alloc(0), 'INVALID_JSON', /EOF/], [Buffer.from('{'), 'INVALID_JSON', /EOF/],
    [{at: new Date(0)}, 'INVALID_BINDING', /a Date/], [{at: undefined}, 'INVALID_BINDING', /undefined/],
    [{at: [, 1]}, 'INVALID_BINDING', /undefined/], [{at: () => 'secret'}, 'INVALID_BINDING', /function/],
    [{at: new Map([['secret', 1]])}, 'INVALID_BINDING', /a Map/], [[loop], 'INVALID_BINDING', /contains itself/],
  ]) {
    const error = await refused(code, rsp.run(flat, {amounts: rsp.json(given)}));
    assert.equal(error.subject, 'source:amounts');
    assert.match(error.message, word);
    assert.doesNotMatch(error.message, /secret/);
  }
  assert.match((await refused('INVALID_BINDING', rsp.run(flat, {amounts: rsp.json([[], {at: new Date(0)}])}))).message, /file 2 of 2/);
});

test('input is fixed when it is bound, and can be bound twice', async () => {
  const list = [{id: 1, amount: 5}], data = bytes(list), given = structuredClone(list);
  const files = [{amounts: rsp.json([given])}, {amounts: rsp.json(data)}];
  const deferred = rsp.plan(flat, files[1]);
  given[0].amount = 6; given.push(null); data.fill(120);
  for (const bound of files) assert.deepEqual((await rows(flat, bound)).map(row => row.amount), ['5']);
  assert.equal((await deferred.collect()).rowCount('out'), 1n);
  assert.equal(deferred.explain().bound.feasible, true);

  const body = bytes({week: 1, players: [{id: 'a', name: 'Ann', goals: [{minute: 1}]}]});
  const roster = rsp.source('players', Player, {array: '/players'});
  const both = rsp.recipe('Both', rsp.output('out', {oneRowPer: goals, columns: {
    minute: goals.minute, name: goals.lookup(roster, {on: {id: goals.player}}).name}}));
  const policy = {limits: {input_bytes: body.length}};
  assert.deepEqual((await rows(both, {goals: rsp.json(body), players: rsp.json(body)}, policy)).map(row => row.name), ['Ann']);
});

test('limits count documents as files, and paths beside them still need the policy', async t => {
  const body = bytes([{id: 1, amount: 5}]);
  for (const limit of ['file_bytes', 'input_bytes']) {
    assert.equal((await rows(flat, {amounts: rsp.json(body)}, {limits: {[limit]: body.length}})).length, 1);
    await refused('RESOURCE_LIMIT', rsp.run(flat, {amounts: rsp.json(body)}, {policy: {limits: {[limit]: body.length - 1}}}));
  }
  const none = {allowed_read_roots: [], allowed_output_roots: []};
  assert.equal((await rows(nested, {goals: rsp.json(WEEKS), players: rsp.json([PLAYERS])}, none)).length, 3);
  const roster = temporary(t)('players.json', PLAYERS);
  await refused('POLICY_DENIED', rsp.run(nested, {goals: rsp.json(WEEKS), players: rsp.json(roster)}, {policy: none}));
});

test('every entry point takes it', async t => {
  const files = {goals: rsp.json(WEEKS), players: rsp.json(bytes(PLAYERS))};
  assert.equal(nested.validate(files).valid, true);
  assert.equal(nested.validate(files, undefined, 'full').valid, true);
  assert.equal(nested.explain(files).bound.feasible, true);
  assert.match(nested.draw(files), /JSON in memory/);
  const want = await rsp.inspect(rsp.json(temporary(t)('players.json', PLAYERS)), {key: 'id'});
  assert.deepEqual(await rsp.inspect(rsp.json(bytes(PLAYERS)), {key: 'id'}), want);
  assert.deepEqual(await rsp.inspect(rsp.json([PLAYERS]), {key: 'id'}), want);
  const result = await rsp.run(nested, files, {policy: {evidence: 'full'}});
  assert.ok(JSON.stringify(result.evidence(), (_, v) => typeof v === 'bigint' ? String(v) : v).includes('file:2 /players/0/goals/0'));
});

test('unsafe whole numbers are refused on every use without private names', async () => {
  for (const value of [2 ** 53, -(2 ** 53), 1.25e21]) {
    const binding = rsp.json([[{privateKey: value}]]);
    for (let i = 0; i < 2; i++) {
      const error = await refused('INVALID_BINDING', rsp.run(flat, {amounts: binding}));
      assert.match(error.message, /root\[0\] member 1/);
      assert.doesNotMatch(error.message, /privateKey|not parsed JSON/);
      assert.match(error.remediation, /original bytes.*bigint/);
      assert.doesNotMatch(error.remediation, /JSON parser returned/);
    }
  }
});

test('each file helper checks option names without showing values', () => {
  for (const name of ['json', 'ndjson', 'csv', 'xlsx', 'parquet', 'arrow', 'sqlite', 'pdf', 'postgres', 'snowflake']) {
    const [typo, option] = {snowflake: ['tabl', 'table'], pdf: ['fieldBbox', 'fieldBboxes']}[name] ?? ['timezon', 'timezone'];
    assert.throws(() => rsp[name]('x', {[typo]: 'secret'}), error =>
      error instanceof rsp.IresiphiError && error.code === 'INVALID_BINDING' &&
      error.message.includes(`Did you mean ${option}?`) && !error.message.includes('secret') &&
      error.remediation.startsWith('Use only these options: '));
  }
});

test('safe endpoints and original digits keep distinct identifiers', async () => {
  const identifiers = async file => (await rows(flat, {amounts: file})).map(row => row.id);
  const limits = [Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER];
  assert.deepEqual(await identifiers(rsp.json([limits.map(id => ({id, amount: 1}))])), limits.map(BigInt));
  const ids = [9007199254740992n, 9007199254740993n];
  const raw = Buffer.from('[{"id":9007199254740992,"amount":1},{"id":9007199254740993,"amount":1}]');
  for (const input of [raw, new Uint8Array(raw), [ids.map(id => ({id, amount: 1}))]])
    assert.deepEqual(await identifiers(rsp.json(input)), ids);
  const error = await refused('INVALID_BINDING', rsp.run(flat, {amounts: rsp.json([raw, [{id: 2 ** 53}]])}));
  assert.match(error.message, /amounts.*file 2 of 2.*root\[0\] member 1/);
});
