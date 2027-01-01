const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const api = require('..');
const golden = JSON.parse(fs.readFileSync('../../tests/fixtures/two_suppliers.parity.json', 'utf8'));
const root = path.resolve('test/fixtures');
const bindings = Object.fromEntries(['a','b','mapping','rates','components','enrichment'].map(id => [id, {path: path.join(root, id === 'enrichment' ? 'enrichment.xlsx' : `${id}.${['a','b'].includes(id) ? 'json' : 'csv'}`), adapter: id === 'enrichment' ? 'xlsx' : ['a','b'].includes(id) ? 'json' : 'csv', ...(id === 'enrichment' ? {settings: {sheet: 'Review', header_row: 1}} : {settings:{}})}]));
const policy = {allowed_read_roots: [root], allowed_output_roots: [os.tmpdir()], evidence: 'full'}; // The shared golden counts evidence for every line.
const recipe = () => new api.Recipe(golden.canonical_json);
const normalize = value => JSON.parse(JSON.stringify(value, (_, v) => typeof v === 'bigint' ? Number(v) : v)); // Only bounded fixture metadata, never domain scalars.
const sorted = rows => [...rows].sort((a,b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));

test('shared two-supplier golden: rows, schema, totals, reconciliation, diagnostics, evidence', async () => {
  const r = recipe();
  assert.equal(r.validate(bindings, policy, 'full').valid, true);
  assert.ok(r.explain(bindings, policy));
  const result = await api.run(r, bindings, policy);
  assert.equal(result.status, golden.expected.status);
  assert.deepEqual(normalize(result.manifest.totals), golden.expected.totals);
  assert.deepEqual(normalize(result.manifest.reconciliation), golden.expected.reconciliation);
  for (const [name, expected] of Object.entries(golden.expected.tables)) {
    assert.deepEqual(normalize(result.schema(name)), golden.expected.schema[name].columns);
    for (const row of result.batch(name))
        assert.deepEqual(Object.keys(row), golden.expected.schema[name].columns.map(c => c.name));
      const plain = expected.map(row => Object.fromEntries(golden.expected.schema[name].columns.map(({name: key}) => [key, row[key]]).map(([key, v]) => [key, v.kind === 'null' ? null : v.value])));
    assert.deepEqual(sorted(result.batch(name)), sorted(plain));
  }
  const diagnostics = result.diagnostics.map(({code,severity,subject,affected_count}) => ({code,severity,subject,affected_count}));
  assert.deepEqual(sorted(normalize(diagnostics)), sorted(golden.expected.diagnostics));
  for (const [kind, count] of Object.entries(golden.expected.evidence_counts)) assert.equal(result.evidence(kind).length, count);
  const owned = result.batch('a_review');
  result.close(); result.close();
  assert.equal(owned.length, 2);
  assert.throws(() => result.status, {code: 'HANDLE_CLOSED'});
});
test('one error lists every independent mistake in a recipe', () => {
  const faulty = JSON.parse(golden.canonical_json);
  const {id, anchor, columns} = faulty.outputs[0];
  columns.push({name: 'extra', expr: {op: 'field', source: anchor, field: 'nope'}}, {name: 'place', expr: {op: 'rank'}});
  assert.throws(() => new api.Recipe(JSON.stringify(faulty)), error => {
    assert.equal(error.code, 'UNSUPPORTED_OPERATION');
    for (const key of ['code', 'phase', 'severity', 'context', 'subject', 'check', 'remediation', 'loosens',
      'affected_outputs', 'affected_count', 'count_status', 'samples', 'samples_truncated', 'values']) {
      assert.ok(Object.hasOwn(error.record, key), key);
      assert.deepEqual(error[key], error.record[key]);
      assert.ok(Object.hasOwn(error.others[0], key), key);
    }
    assert.equal(error.record.report_id, null);
    assert.equal(error.record.others, error.others);
    assert.deepEqual(error.others.map(other => [other.code, other.subject]), [['MISSING_REFERENCE', `output:${id}/column:extra`]]);
    const [, ...lines] = error.message.split('\n');
    assert.deepEqual(lines, [
      `How to fix: ${error.record.remediation}`,
      '1 more fault:',
      `- MISSING_REFERENCE output:${id}/column:extra: field ${anchor}.nope`,
      `  How to fix: ${error.others[0].remediation}`,
    ]);
    return true;
  });
});
test('structured core errors preserve failed reports', async () => {
  assert.throws(() => new api.Recipe('{}'), e => e instanceof api.IresiphiError && !!e.code && !!e.phase && !!e.record.remediation);
  const missing = {...bindings}; delete missing.rates;
  await assert.rejects(api.run(recipe(), missing, policy), e => {
    assert.equal(e.code, golden.errors.missing_binding.code);
    assert.equal(e.phase, golden.errors.missing_binding.phase);
    assert.equal(e.report.status, 'failed'); assert.equal(e.report_id, e.report.runId); assert.equal(e.record.report_id, e.report.runId); return true;
  });
});
test('pre-aborted and active AbortSignals preserve cancelled reports and keep JS responsive', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-node-cancel-'));
  try {
    const invoice = JSON.parse(fs.readFileSync(path.join(root, 'a.json'), 'utf8'));
    // So many that the run lasts longer than the wait before it is aborted.
    invoice.lines = Array.from({length: 200_000}, (_, i) => ({...invoice.lines[0], id: String(i)}));
    const input = path.join(directory, 'a.json');
    fs.writeFileSync(input, JSON.stringify(invoice));
    const b = {...bindings, a:{...bindings.a, path:input}};
    const p = {...policy, allowed_read_roots:[root,directory]};
    for (const pre of [true, false]) {
      const controller = new AbortController();
      if (pre) controller.abort();
      const pending = api.run(recipe(), b, p, {signal: controller.signal});
      assert.ok(pending instanceof Promise);
      let ticked = pre;
      if (!pre) setTimeout(() => { ticked = true; controller.abort(); }, 10);
      await assert.rejects(pending, e => {
        assert.equal(e.code, 'CANCELLED'); assert.equal(e.report.status, 'cancelled');
        assert.equal(e.report.manifest.complete, false); assert.deepEqual(e.report.outputs, []); return true;
      });
      assert.equal(ticked, true);
    }
  } finally { fs.rmSync(directory, {recursive:true, force:true}); }
});
test('started runs own their recipe and bindings; bundle delivery uses core sink', async () => {
  const r = recipe(); const b = structuredClone(bindings);
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-node-'));
  try {
    const pending = api.run(r, b, policy, {destination: path.join(directory, 'bundle')});
    r.close(); delete b.a;
    const result = await pending;
    assert.ok(result.status.startsWith('succeeded'));
    assert.ok(fs.existsSync(path.join(directory, 'bundle', 'manifest.json')));
  } finally { fs.rmSync(directory, {recursive: true, force: true}); }
});
test('38-digit decimals, i64 bounds, ISO dates round trip through save and native execution', async () => {
  const doc = JSON.parse(golden.canonical_json);
  const values = {
    dec: {kind:'decimal', value:'12345678901234567890123456789012345678'},
    fraction: {kind:'decimal', value:'0.12345678901234567890123456789012345678'},
    min: {kind:'int64', value:'-9223372036854775808'}, max: {kind:'int64', value:'9223372036854775807'},
    date: {kind:'date', value:'2024-02-29'}
  };
  doc.outputs = [{id:'exact', anchor:'a', columns:Object.entries(values).map(([name,value]) => ({name,expr:{op:'literal',value}}))}];
  const r = new api.Recipe(doc);
  const result = await api.run(new api.Recipe(r.toJson()), bindings, policy);
  const row = result.batch('exact')[0];
  assert.equal(row.dec, values.dec.value); assert.equal(row.fraction, values.fraction.value);
  assert.equal(row.min, -9223372036854775808n); assert.equal(row.max, 9223372036854775807n);
  assert.equal(row.date, '2024-02-29');
  assert.throws(() => new api.Recipe({...doc, annotations:{float: 0.1}}), {code:'NON_PORTABLE'});
  const legacy = JSON.parse(golden.canonical_json);
  legacy.sources[0].projection.fields.billed.data_type = {kind:'decimal', precision:18, scale:2};
  assert.throws(() => new api.Recipe(legacy), {code:'INVALID_RECIPE'});
});
test('invalid bound arguments reject with structured errors', async () => {
  await assert.rejects(api.run(recipe(), bindings, {allowed_read_roots: [root]}), e => e instanceof api.IresiphiError && e.code === 'INVALID_POLICY');
});
test('a policy key that is undefined counts as left out', async () => {
  const r = recipe(), lines = async (...settings) => {
    const result = await api.run(r, bindings, ...settings);
    try { return result.evidence().length; } finally { result.close(); }
  };
  const problems = await lines(), full = await lines({policy: {evidence: 'full'}});
  assert.ok(problems < full);
  const unset = {allowed_read_roots: undefined, allowed_output_roots: undefined, evidence: 'full'};
  assert.equal(await lines({policy: unset}), full);
  assert.equal(await lines(unset, {}), full);
  assert.equal(await lines({policy: {evidence: undefined}}), problems);
  assert.deepEqual(Object.keys(unset), ['allowed_read_roots', 'allowed_output_roots', 'evidence']);
  assert.equal(r.validate(bindings, unset, 'full').valid, true);
  assert.deepEqual(r.explain(bindings, unset), r.explain(bindings, {evidence: 'full'}));
  assert.deepEqual(await api.inspect(bindings.mapping, {policy: unset}), await api.inspect(bindings.mapping, {policy: {evidence: 'full'}}));
  // One root without the other is refused, however the other was left out.
  await assert.rejects(api.run(r, bindings, {policy: {allowed_read_roots: [root], allowed_output_roots: undefined}}), {code: 'INVALID_POLICY'});
  // Only the policy's own keys can be left out so: a limit without a value is a mistake.
  await assert.rejects(api.run(r, bindings, {policy: {limits: {batch_rows: undefined}}}), {code: 'NON_PORTABLE', subject: '/limits/batch_rows'});
});
test('a value that is not portable is refused by its place', () => {
  const doc = JSON.parse(golden.canonical_json);
  assert.throws(() => new api.Recipe({...doc, annotations: {owner: 'A', note: undefined}}), {code: 'NON_PORTABLE', subject: '/annotations/note'});
  assert.throws(() => new api.Recipe({...doc, annotations: {tags: ['a', () => 1]}}), {code: 'NON_PORTABLE', subject: '/annotations/tags/1'});
  assert.throws(() => new api.Recipe(undefined), {code: 'NON_PORTABLE', subject: '/'});
});
test('duplicate identity and a division without a scale match shared error golden', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-node-errors-'));
  try {
    fs.writeFileSync(path.join(directory, 'mapping.csv'), 'id,supplier,raw,item\nm1,A,service A,shared\nm1,B,service B,shared\n');
    const b = {...bindings, mapping:{...bindings.mapping, path:path.join(directory, 'mapping.csv')}};
    await assert.rejects(api.run(recipe(), b, {...policy, allowed_read_roots:[root,directory]}), error => {
      const expected = golden.errors.duplicate_identity;
      for (const field of ['code','phase','check','subject']) assert.equal(error[field], expected[field]);
      return true;
    });
    const doc = JSON.parse(golden.canonical_json);
    const output = doc.outputs.find(o => o.id === 'a_review');
    output.columns.find(c => c.name === 'variance').expr = {op:'divide', left:{op:'field',source:'a',field:'billed'}, right:{op:'field',source:'a',field:'quantity'}};
    const expected = golden.errors.division;
    assert.equal(expected.stage, 'load');
    assert.throws(() => new api.Recipe(doc), {code:expected.code,phase:expected.phase});
  } finally { fs.rmSync(directory,{recursive:true,force:true}); }
});
test('default evidence level keeps results and records only unresolved lines', async () => {
  const full = await api.run(recipe(), bindings, policy);
  const {evidence, ...unstated} = policy;
  const result = await api.run(recipe(), bindings, unstated);
  assert.equal(result.status, 'succeeded_with_unresolved');
  for (const name of Object.keys(golden.expected.tables)) assert.deepEqual(result.batch(name), full.batch(name));
  assert.deepEqual(normalize(result.manifest.totals), golden.expected.totals);
  assert.equal(result.manifest.policy.evidence, 'problems');
  assert.equal(result.manifest.evidence.level, 'problems');
  assert.deepEqual(result.evidence('primary'), full.evidence('primary').filter(record => record.status !== 'matched'));
  assert.equal(result.evidence('primary').length, 1);
  assert.ok(result.evidence('candidate').length < golden.expected.evidence_counts.candidate);
  full.close(); result.close();
  await assert.rejects(api.run(recipe(), bindings, {...unstated, evidence: 'none'}), {code:'INVALID_POLICY', phase:'policy'});
});
test('records that clash on a unique key are recorded once as a group', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-unique-'));
  try {
    const file = path.join(dir, 'lines.csv');
    fs.writeFileSync(file, 'id,shipment\nL1,S1\nL2,S2\nL3,S2\n');
    const text = {kind: 'string'};
    const clashing = new api.Recipe(JSON.stringify({
      format_version: '0.1', name: 'unique',
      sources: [{
        id: 'lines', identity: ['id'], grain: ['id'], unique: [{id: 'once', keys: ['shipment']}],
        projection: {fields: {id: {path: 'id', data_type: text}, shipment: {path: 'shipment', data_type: text}}},
      }],
      outputs: [{id: 'review', anchor: 'lines', columns: [{name: 'id', expr: {op: 'field', source: 'lines', field: 'id'}}]}],
    }));
    const run = await api.run(clashing, {lines: {path: file, adapter: 'csv', settings: {}}}, {allowed_read_roots: [dir], allowed_output_roots: []});
    const [group, ...others] = normalize(run.evidence('duplicate'));
    assert.deepEqual(others, []);
    assert.deepEqual(group.key, {shipment: 'S2'});
    assert.deepEqual(group.records.map(record => record.identity), [{id: 'L2'}, {id: 'L3'}]);
    for (const line of normalize(run.evidence('primary'))) {
      assert.deepEqual(line.duplicates, [{check: 'once', group: group.group, group_size: 2}]);
    }
    run.close();
  } finally {
    fs.rmSync(dir, {recursive: true});
  }
});
test('argument diagnostics retain Python-compatible codes and phases', async () => {
  await assert.rejects(api.run(recipe(), {}, {allowed_read_roots: []}), {code:'INVALID_POLICY', phase:'policy'});
  await assert.rejects(api.run(recipe(), {a:{}}, policy), {code:'INVALID_BINDING', phase:'binding'});
});

test('pipeline defers source access and owns declarations', async () => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-plan-'));
  try {
    const b = structuredClone(bindings), p = structuredClone(policy), r = recipe();
    b.a.path = path.join(directory, 'later.json');
    p.allowed_read_roots.push(directory);
    const pipeline = api.plan(r, b, p);
    assert.equal(pipeline.explain().bound.source_access, 'not-run');
    await assert.rejects(pipeline.collect(), e => e.report.status === 'failed');
    fs.copyFileSync(bindings.a.path, b.a.path);
    b.a.path = 'changed'; p.allowed_read_roots = []; r.close();
    const result = await pipeline.collect();
    assert.equal(result.status, golden.expected.status);
    result.close();
  } finally { fs.rmSync(directory, {recursive:true, force:true}); }
});

test('row batches preserve special column names and fresh values across boundaries', async () => {
  const doc = JSON.parse(golden.canonical_json);
  doc.outputs = [{id:'special', anchor:'a', columns:['constructor', '__proto__'].map(name =>
    ({name, expr:{op:'literal', value:{kind:'string', value:name}}}))}];
  const result = await api.run(new api.Recipe(doc), bindings, {...policy, limits:{batch_rows:1}});
  const rows = [...result.rows('special')];
  assert.equal(rows.length, 2);
  assert.deepEqual(rows[0], {constructor:'constructor', ['__proto__']:'__proto__', _status:'matched', _reason:null});
  rows[0].constructor = 'changed';
  assert.deepEqual(result.batch('special', 0), [rows[1]]);
  assert.deepEqual(result.batch('special', Number.MAX_SAFE_INTEGER), []);
  result.close();
});
