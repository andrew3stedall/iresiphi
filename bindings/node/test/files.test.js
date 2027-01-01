const {test, describe} = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const {DatabaseSync} = require('node:sqlite');
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const util = require('node:util');
const rsp = require('..');

const Item = rsp.record({id: rsp.text(), amount: rsp.decimal({nullable: true})}, {identity: 'id'});
const itemRecipe = (options = {}) => {
  const items = rsp.source('items', Item, options);
  return rsp.recipe('Items', rsp.output('out', {oneRowPer: items, columns: {id: items.id, amount: items.amount}}));
};
const recipe = itemRecipe();

/** A folder with `items.csv` in it, the file bound to the recipe, and a way to write another. */
function temporary(t) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-files-')));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  const write = (name, text) => { fs.writeFileSync(path.join(root, name), text); return path.join(root, name); };
  return {root, write, files: {items: rsp.csv(write('items.csv', 'id,amount\n1,1.50\n2,\\N\n'))}};
}
const amounts = async (recipe, file, policy) => [...(await rsp.run(recipe, {items: file}, {policy})).rows('out')].map(row => row.amount);

test('each file type', async t => {
  const {root, write, files} = temporary(t);
  assert.deepEqual(await amounts(recipe, files.items), ['1.50', null]);
  const settings = {delimiter: ';', quote: "'", nullTokens: ['-']};
  assert.deepEqual(await amounts(recipe, rsp.csv(write('a.txt', "id;amount\n'1';1.50\n2;-\n"), settings)), ['1.50', null]);
  assert.deepEqual(await amounts(recipe, rsp.csv(write('blank.csv', 'id,amount\n1,1.50\n2,\n'))), ['1.50', null]);
  assert.deepEqual(await amounts(itemRecipe({array: ''}), rsp.json(write('a.json', '[{"id":"1","amount":"1.50"}]'))), ['1.50']);
  const lines = write('a.ndjson', '{"id":"1","amount":1.50}\n{"id":"2","amount":null}\n');
  assert.deepEqual(await amounts(recipe, rsp.ndjson(lines)), ['1.50', null]);
  assert.deepEqual(await amounts(itemRecipe({array: ''}), rsp.ndjson(lines)), ['1.50', null]);
  await assert.rejects(amounts(itemRecipe({array: ''}), rsp.json(lines)), /read it as ndjson/);
  const file = path.join(root, 'a.sqlite'), database = new DatabaseSync(file);
  database.exec("create table stock (id text, amount text); insert into stock values ('1', '1.50')");
  database.close();
  assert.deepEqual(await amounts(recipe, rsp.sqlite(file, {table: 'stock'})), ['1.50']);

  const Enrichment = rsp.record({id: rsp.text(), supplier: rsp.text(), amount: rsp.decimal()}, {identity: ['supplier', 'id']});
  const rows = rsp.source('enrichment', Enrichment);
  const sheet = rsp.recipe('x', rsp.output('out', {oneRowPer: rows, columns: {amount: rows.amount}}));
  const result = await rsp.run(sheet, {enrichment: rsp.xlsx('test/fixtures/enrichment.xlsx', {sheet: 'Review'})});
  assert.ok(result.rowCount('out') > 0n && [...result.rows('out')].every(row => typeof row.amount === 'string'));
  assert.deepEqual(rsp.xlsx('a.xlsx', {range: 'Orders', headerRow: 2}).settings, {range: 'Orders', header_row: 2});
  const first = await rsp.run(sheet, {enrichment: rsp.xlsx('test/fixtures/enrichment.xlsx', {sheet: 1})});
  assert.deepEqual(first.rows('out'), result.rows('out'));
  assert.deepEqual(rsp.xlsx('a.xlsx', {sheet: 'S', excelDates: ['day'], decimalQuantization: {x: {scale: 2, rounding: 'half_even'}}}).settings,
    {sheet: 'S', header_row: 1, excel_dates: ['day'], decimal_quantization: {x: {scale: 2, rounding: 'half_even'}}});
});

test('dates and numbers written another way', async t => {
  const {write} = temporary(t);
  const Sale = rsp.record({id: rsp.text(), sold: rsp.date(), amount: rsp.decimal()}, {identity: 'id'});
  const read = async (file, options) => {
    const sales = rsp.source('sales', Sale, options);
    const out = rsp.output('out', {oneRowPer: sales, columns: {sold: sales.sold, amount: sales.amount}});
    return [...(await rsp.run(rsp.recipe('Sales', out), {sales: file})).rows('out')].map(row => [row.sold, row.amount]);
  };
  const numberFormat = {thousands: ',', symbol: '$', negative: 'brackets'}, formats = {dateFormat: 'DD/MM/YYYY', numberFormat};
  const row = '{"id":"1","sold":"31/12/2026","amount":"($1,234.50)"}', expected = [['2026-12-31', '-1234.50']];
  const text = write('sales.csv', 'id,sold,amount\n1,31/12/2026,"($1,234.50)"\n');
  assert.deepEqual(await read(rsp.csv(text, formats)), expected);
  assert.deepEqual(await read(rsp.json(write('sales.json', `[${row}]`), formats), {array: ''}), expected);
  assert.deepEqual(await read(rsp.ndjson(write('sales.ndjson', row), formats)), expected);
  assert.deepEqual(await read(rsp.csv(text, {dateFormat: {sold: 'DD/MM/YYYY'}, numberFormat: {amount: numberFormat}})), expected);
  assert.deepEqual(rsp.xlsx('a.xlsx', {sheet: 'S', ...formats}).settings,
    {sheet: 'S', header_row: 1, date_format: 'DD/MM/YYYY', number_format: numberFormat});
  await assert.rejects(read(rsp.csv(text)), {code: 'INVALID_DECIMAL', message: /number_format/});
  await assert.rejects(read(rsp.csv(text, {numberFormat})), {code: 'INVALID_VALUE', message: /date_format/});
  await assert.rejects(read(rsp.csv(text, {...formats, dateFormat: 'MM/DD/YYYY'})), /date written MM\/DD\/YYYY/);
  await assert.rejects(read(rsp.csv(text, {dateFormat: '%d/%m/%Y'})), {code: 'INVALID_BINDING'});
});

test('a file that is not only records', async t => {
  const {root} = temporary(t);
  const text = path.join(root, 'sales.csv');
  fs.writeFileSync(text, 'Sales\nid,amount\n\u00e9,1.50\nTotal,1.50\n\nPrinted on Monday\n', 'latin1');
  const layout = {headerRow: 2, encoding: 'windows-1252'}, leaveOut = {id: {equals: ['Total', ''], starts_with: 'Printed'}};
  const result = await rsp.run(recipe, {items: rsp.csv(text, {...layout, leaveOut})});
  assert.deepEqual([...result.rows('out')].map(row => [row.id, row.amount]), [['\u00e9', '1.50']]);
  const {rows, left_out, formats} = result.manifest.sources.items;
  assert.deepEqual([Number(rows), Number(left_out)], [1, 3]);
  assert.deepEqual(formats.leave_out, leaveOut);
  assert.deepEqual(rsp.xlsx('a.xlsx', {sheet: 'S', leaveOut: {id: 'Total'}}).settings, {sheet: 'S', header_row: 1, leave_out: {id: 'Total'}});
  await assert.rejects(amounts(recipe, rsp.csv(text)), {code: 'INVALID_PROJECTION', message: /header_row/});
  await assert.rejects(amounts(recipe, rsp.csv(text, {headerRow: 2})), {code: 'INVALID_CSV', message: /encoding/});
  await assert.rejects(amounts(recipe, rsp.csv(text, layout)), {code: 'INVALID_CSV', message: /leave_out/});
});

test('several files are one source', async t => {
  const {write, files} = temporary(t);
  const first = files.items.path, second = write('more.csv', 'amount,id\n3.50,3\n'), both = rsp.csv([first, second]);
  const result = await rsp.run(recipe, {items: both}, {policy: {evidence: 'full'}});
  assert.deepEqual([...result.rows('out')].map(row => [row.id, row.amount]), [['1', '1.50'], ['2', null], ['3', '3.50']]);
  assert.deepEqual(result.manifest.sources.items.files.map(file => Number(file.rows)), [2, 1]);
  assert.equal(recipe.validate({items: both}).valid, true);
  assert.equal(recipe.explain({items: both}).bound.reads[0].files, 2n);
  assert.deepEqual(await amounts(recipe, rsp.csv([second])), ['3.50']);
  await assert.rejects(amounts(recipe, rsp.csv([first, write('bad.csv', 'id,amount\n4,x\n')])), {message: /file 2, record 2, field amount/});
  await assert.rejects(amounts(recipe, rsp.csv([first, first])), {code: 'INVALID_BINDING', message: /file 2 is file 1 again/});
  await assert.rejects(amounts(recipe, rsp.csv([])), {code: 'INVALID_BINDING', message: /list of files is empty/});
});

test('a relative path is taken from where it was named', () => {
  assert.equal(rsp.csv('a.csv').path, path.resolve('a.csv'));
  assert.deepEqual(rsp.json(['a.json', 'b.json']).path, [path.resolve('a.json'), path.resolve('b.json')]);
});

test('data checks are none or full', t => {
  const {root, files} = temporary(t);
  for (const bound of [[files, {allowed_read_roots: [root], allowed_output_roots: []}], [files, undefined], [undefined, undefined]]) {
    assert.throws(() => recipe.validate(...bound, 'sample'), {
      code: 'UNSUPPORTED_OPERATION', phase: 'validation', message: /data_checks accepts none or full; there is no sampled mode/,
    });
  }
  assert.throws(() => recipe.validate(undefined, undefined, 'full'), {code: 'MISSING_BINDING', message: /data checks require bindings/});
});

test('every entry point needs no policy', async t => {
  const {root, files} = temporary(t);
  const roots = {allowed_read_roots: [root], allowed_output_roots: []};
  assert.equal(recipe.validate(files, undefined, 'full').valid, true);
  assert.equal(recipe.explain(files).bound.feasible, true);
  assert.deepEqual(recipe.explain(files), recipe.explain(files, roots));
  const pipeline = rsp.plan(recipe, files);
  assert.equal((await pipeline.collect()).rowCount('out'), 2n);
  await pipeline.run(path.join(root, 'planned'));
  await rsp.run(recipe, files, {destination: path.join(root, 'bundle')});
  await rsp.run(recipe, files, {...roots, allowed_output_roots: [root]}, {destination: path.join(root, 'older')});
  for (const name of ['planned', 'bundle', 'older']) assert.ok(fs.existsSync(path.join(root, name, 'manifest.json')), name);
});

test('a value that does not fit is located, and shown only on request', async t => {
  const {write} = temporary(t);
  const bad = {items: rsp.csv(write('bad.csv', 'id,amount\n1,1.50\n2,ten\n'))};
  // tests/python_files.py expects the same text.
  const where = 'INVALID_DECIMAL [source] source:items: record 3, field amount: expected a decimal number such as 12.50\n';
  const fix = 'How to fix: Correct the value in the file, or declare the field with the type that the file holds.';
  await assert.rejects(rsp.run(recipe, bad), {message: where + fix});
  await assert.rejects(rsp.run(recipe, bad, {policy: {diagnostic_values: true}}), {message: `${where}Found: {"amount":"ten"}\n${fix}`});
});

test('without roots a run uses what it names and nothing else', async t => {
  const {root, files} = temporary(t);
  const result = await rsp.run(recipe, files, {policy: {limits: {batch_rows: 1}}});
  assert.equal(result.manifest.policy.limits.batch_rows, 1n);
  const refuses = async (code, files, text) => assert.rejects(rsp.run(recipe, files), error => {
    assert.equal(error.code, code); assert.ok(!error.message.includes(root)); assert.match(error.message, text); return true;
  });
  await refuses('MISSING_BINDING', {}, /items/);
  await refuses('UNKNOWN_SOURCE', {itmes: files.items}, /did you mean items\?/);
  await refuses('INVALID_BINDING', {items: path.join(root, 'items.csv')}, /csv\(path\)/);
  await refuses('UNSUPPORTED_ADAPTER', {items: {...files.items, adapter: 'xml'}}, /there is no adapter "xml"/);
});

test('an error says where it is and how to fix it, once', async t => {
  const {root} = temporary(t);
  const error = await rsp.run(recipe, {items: rsp.csv(path.join(root, 'none.csv'))}).catch(error => error);
  // tests/python_files.py expects the same text.
  assert.equal(error.message, 'SOURCE_ACCESS [source] source:items: the bound file does not exist\nHow to fix: Bind every source to a readable, stable local file and run again.');
  assert.equal(error.record.message, 'the bound file does not exist');
  assert.deepEqual([error.code, error.phase, error.subject, error.report_id], ['SOURCE_ACCESS', 'source', 'source:items', error.report.runId]);
  assert.equal(util.inspect(error).split('the bound file does not exist').length, 2);
  assert.match(util.inspect(error), /^IresiphiError: SOURCE_ACCESS/);
});

test('a policy with roots decides alone', async t => {
  const {root, files} = temporary(t), inside = path.join(root, 'allowed'), destination = path.join(root, 'bundle');
  fs.mkdirSync(inside);
  const denied = {code: 'POLICY_DENIED'};
  await assert.rejects(rsp.run(recipe, files, {policy: {allowed_read_roots: [inside], allowed_output_roots: []}}), denied);
  await assert.rejects(rsp.run(recipe, files, {policy: {allowed_read_roots: [root], allowed_output_roots: [inside]}, destination}), denied);
  assert.ok(!fs.existsSync(destination));
});

test('rows are the batches in order', async t => {
  const {write, files} = temporary(t);
  write('items.csv', 'id,amount\n' + Array.from({length: 9000}, (_, i) => `${String(i).padStart(5, '0')},${i}.10\n`).join(''));
  const result = await rsp.run(recipe, files), rows = [...result.rows('out')];
  assert.deepEqual(rows, [...result.batches('out')].flat());
  assert.deepEqual([...result.batches('out')].map(batch => batch.length), [8192, 808]);
  assert.deepEqual([rows[0].id, rows[8192].id, rows[8999].amount], ['00000', '08192', '8999.10']);
  const iterator = result.rows('out');
  iterator.next(); result.close();
  assert.throws(() => [...iterator], {code: 'HANDLE_CLOSED'});
});

test('save makes a new file', t => {
  const {root} = temporary(t), file = path.join(root, 'items.iresiphi');
  recipe.save(file);
  assert.equal(rsp.load(file).hash, recipe.hash);
  assert.ok(fs.readFileSync(file, 'utf8').split('\n').length > 20);
  fs.writeFileSync(file, 'mine');
  assert.throws(() => recipe.save(file), {code: 'EEXIST'});
  assert.equal(fs.readFileSync(file, 'utf8'), 'mine');
});

test('saved recipes are readable, deterministic, and keep identity', t => {
  const {root} = temporary(t);
  const first = path.join(root, 'first.iresiphi');
  const second = path.join(root, 'second.iresiphi');
  const reopenedPath = path.join(root, 'reopened.iresiphi');
  recipe.save(first);
  recipe.save(second);
  const savedBytes = fs.readFileSync(first);
  assert.deepEqual(fs.readFileSync(second), savedBytes);
  const text = savedBytes.toString('utf8');
  assert.ok(text.endsWith('}\n'));
  assert.ok(text.includes('\n  "format_version": "0.1",\n'));
  assert.deepEqual(JSON.parse(text), JSON.parse(recipe.toJson()));
  const canonical = recipe.canonicalJson();
  assert.ok(!canonical.includes('\n'));
  assert.equal(crypto.createHash('sha256').update(canonical).digest('hex'), recipe.hash);

  const reopened = rsp.load(first);
  assert.equal(reopened.hash, recipe.hash);
  assert.equal(reopened.canonicalJson(), canonical);
  reopened.save(reopenedPath);
  assert.deepEqual(fs.readFileSync(reopenedPath), savedBytes);

  // A compact file written before readable saves still loads with the same hash.
  const compact = path.join(root, 'compact.iresiphi');
  fs.writeFileSync(compact, recipe.toJson());
  assert.ok(!fs.readFileSync(compact, 'utf8').includes('\n'));
  const fromCompact = rsp.load(compact);
  assert.equal(fromCompact.hash, recipe.hash);
  assert.equal(fromCompact.canonicalJson(), canonical);

  // Editing a shared rule changes only its own line in the saved file.
  const Rate = rsp.record({code: rsp.text(), rate: rsp.decimal()}, {identity: 'code'});
  const Line = rsp.record({id: rsp.text(), code: rsp.text(), qty: rsp.decimal()}, {identity: 'id'});
  const lines = rsp.source('lines', Line), rates = rsp.source('rates', Rate);
  const build = strict => {
    const rate = lines.lookup(rates, {on: {code: lines.code}, strict});
    const detail = rsp.output('detail', {oneRowPer: lines, columns: {id: lines.id, charge: lines.qty.times(rate.rate)}});
    const summary = rsp.output('summary', {oneRowPer: detail.id, columns: {charge: detail.charge.sum()}});
    return rsp.recipe('Shared', [detail, summary]);
  };
  const beforePath = path.join(root, 'before.iresiphi'), afterPath = path.join(root, 'after.iresiphi');
  build(false).save(beforePath);
  build(true).save(afterPath);
  const beforeLines = fs.readFileSync(beforePath, 'utf8').split('\n');
  const afterLines = fs.readFileSync(afterPath, 'utf8').split('\n');
  assert.equal(beforeLines.length, afterLines.length);
  const diffs = beforeLines.flatMap((line, i) => line === afterLines[i] ? [] : [[line, afterLines[i]]]);
  assert.deepEqual(diffs, [['      "strict": false', '      "strict": true']]);
});

test('rows that a result does not hold', async t => {
  const {root, files} = temporary(t);
  const refused = (result, name, code, message) => assert.throws(() => [...result.rows(name)], error => error.code === code && error.message.includes(message));
  const written = await rsp.run(recipe, files, {destination: path.join(root, 'bundle')});
  // tests/python_files.py expects the same text.
  refused(written, 'out', 'OUTPUT_WRITTEN', "OUTPUT_WRITTEN [result] output:out: the rows of out are in the run's destination and not in its result\n"
    + 'How to fix: Read them from that directory, with read_bundle in Python or readBundle in TypeScript. To have them in the result, run without a destination.');
  refused(written, 'ot', 'UNKNOWN_OUTPUT', 'the run has no output ot; did you mean out?');
  const kept = await rsp.run(recipe, files);
  refused(kept, 'constructor', 'UNKNOWN_OUTPUT', 'the run has no output constructor; it has out');
  const failed = await rsp.run(recipe, {items: rsp.csv(path.join(root, 'none.csv'))}).catch(error => error);
  refused(failed.report, 'out', 'UNKNOWN_OUTPUT', 'the run did not finish, so it has no rows of out');
});

test('evidence that a result does not hold', async t => {
  const {root, files} = temporary(t), policy = {evidence: 'full'};
  const kept = await rsp.run(recipe, files, {policy});
  assert.ok(kept.evidence().length > 0);
  assert.deepEqual([kept.evidence('candidate'), kept.evidence('allocation')], [[], []]);
  assert.throws(() => kept.evidence('lines'), {code: 'INVALID_ARGUMENT'});
  const written = await rsp.run(recipe, files, {policy, destination: path.join(root, 'bundle')});
  // tests/python_files.py expects the same text.
  assert.throws(() => written.evidence(), error => error.code === 'OUTPUT_WRITTEN' && error.message.includes(
    "OUTPUT_WRITTEN [result] output:_evidence: the primary evidence is in the run's destination and not in its result\n"
    + 'How to fix: Read the table _evidence from that directory, with read_bundle in Python or readBundle in TypeScript. To have the evidence in the result, run without a destination.'));
  assert.throws(() => written.evidence('candidate'), {code: 'OUTPUT_WRITTEN'});
  assert.deepEqual(written.evidence('allocation'), []);
});

test('a written directory reads back as the rows of a result', async t => {
  const {root, write} = temporary(t), destination = path.join(root, 'bundle');
  const Entry = rsp.record({id: rsp.text(), note: rsp.text({nullable: true}), amount: rsp.decimal({nullable: true}), units: rsp.integer(), sold: rsp.date(), paid: rsp.boolean()}, {identity: 'id'});
  const entries = rsp.source('entries', Entry, {array: ''});
  const {id, note, amount, units, sold, paid} = entries;
  const typed = rsp.recipe('Typed', rsp.output('out', {oneRowPer: entries, columns: {id, note, amount, units, sold, paid}}));
  const files = {entries: rsp.json(write('a.json', JSON.stringify([
    {id: '1', note: '\\N', amount: '12345678901234567890.10', units: '9007199254740993', sold: '2026-02-28', paid: true},
    {id: '2', note: 'a "b",\n\\c', amount: null, units: '-1', sold: '2024-02-29', paid: false},
    {id: '3', note: null, amount: '0.00', units: '0', sold: '2026-01-01', paid: true}])))};
  const policy = {evidence: 'full'}, kept = await rsp.run(typed, files, {policy});
  await rsp.run(typed, files, {policy, destination});
  const tables = await rsp.readBundle(destination);
  assert.deepEqual(tables.out, [...kept.rows('out')]);
  assert.deepEqual([tables.out[0].note, tables.out[0].units, tables.out[1].amount], ['\\N', 9007199254740993n, null]);
  assert.deepEqual(Object.keys(tables), ['_candidate_evidence', '_detail_evidence', '_evidence', '_reconciliation', 'out']);
  assert.equal(tables._evidence.length, kept.evidence().length);

  const refused = (directory, code) => assert.rejects(rsp.readBundle(directory), error => error instanceof rsp.IresiphiError && error.code === code);
  await refused(undefined, 'INVALID_ARGUMENT');
  const file = path.join(destination, JSON.parse(fs.readFileSync(path.join(destination, 'schema.json'), 'utf8')).csv.files.out);
  fs.writeFileSync(file, fs.readFileSync(file, 'utf8').replace('2024-02-29', '2023-02-29'));
  await refused(destination, 'INVALID_BUNDLE');
  fs.rmSync(path.join(destination, 'manifest.json'));
  await refused(destination, 'OUTPUT_IO');
});

test('inspect says how to read a file', async t => {
  const {root, write} = temporary(t);
  const sales = write('sales.csv', 'id,amount\nA1,"$1,234.50"\nA2,($10.00)\nTotal,\n');
  const found = await rsp.inspect(rsp.csv(sales), {key: 'id'});
  const [table] = found.tables;
  assert.deepEqual([found.adapter, found.files, table.rows, table.key.unique], ['csv', 1n, 3n, true]);
  const [, {name, reads_as: [amount]}] = table.columns;
  assert.deepEqual([name, amount.type], ['amount', 'decimal']);
  assert.deepEqual(table.notes.map(note => [note.code, note.places]), [['POSSIBLE_TOTAL', ['record:4']]]);
  // What it says is what a run takes.
  const file = rsp.csv(sales, {numberFormat: amount.number_format, leaveOut: {id: 'Total'}});
  assert.deepEqual(await amounts(recipe, file), ['1234.50', '-10.00']);

  assert.equal(table.columns[0].samples, undefined);
  const shown = await rsp.inspect(rsp.csv(sales), {policy: {diagnostic_values: true}});
  assert.deepEqual(shown.tables[0].columns[0].samples, ['A1', 'A2', 'Total']);
  await assert.rejects(rsp.inspect(rsp.csv(sales), {key: ['amuont']}), error => error.code === 'UNKNOWN_COLUMN' && /did you mean amount/.test(error.message));
  await assert.rejects(rsp.inspect(rsp.csv(path.join(root, 'none.csv'))), {code: 'SOURCE_ACCESS'});
  await assert.rejects(rsp.inspect({path: sales, adapter: 'text'}), {code: 'UNSUPPORTED_ADAPTER'});
});

// The library that decodes this Arrow file panics on it, which must not end the process.
test('a file that a decoder panics on is an error', async () => {
  const file = rsp.arrow('test/fixtures/damaged.arrow');
  await assert.rejects(rsp.inspect(file), {name: 'IresiphiError', code: 'INTERNAL_ERROR'});
  await assert.rejects(rsp.run(recipe, {items: file}), {name: 'IresiphiError', code: 'INTERNAL_ERROR'});
  const validate = () => recipe.validate({items: file}, undefined, 'full');
  assert.throws(validate, {name: 'IresiphiError', code: 'INTERNAL_ERROR'});
});

test('inspect lists the sheets and tables that a run needs by name', async t => {
  const {root} = temporary(t);
  const file = path.join(root, 'a.sqlite'), database = new DatabaseSync(file);
  database.exec("CREATE TABLE stock (id TEXT, amount TEXT); INSERT INTO stock VALUES ('1', '1.50')");
  database.close();
  assert.deepEqual((await rsp.inspect(rsp.sqlite(file))).tables.map(table => table.table), ['stock']);
  assert.deepEqual((await rsp.inspect(rsp.xlsx('test/fixtures/enrichment.xlsx'))).tables.map(table => table.sheet), ['Review']);
  await assert.rejects(amounts(recipe, rsp.sqlite(file)), /inspect it without one/);
});

describe('the README example', () => {
  const blocks = language => [...fs.readFileSync('../../README.md', 'utf8').matchAll(new RegExp(`^\`\`\`${language}\n(.*?)^\`\`\``, 'gms'))].map(match => match[1]);
  test('is the example file, compiles with type checking and prints what the README says', t => {
    const {root} = temporary(t);
    const modules = path.join(root, 'node_modules', '@iresiphi');
    fs.mkdirSync(modules, {recursive: true});
    fs.symlinkSync(process.cwd(), path.join(modules, 'node'));
    fs.symlinkSync(path.resolve('node_modules/@types'), path.join(root, 'node_modules', '@types'));
    const [program, ...others] = blocks('ts'), [expected] = blocks('text');
    assert.equal(others.length, 0);
    assert.equal(program, fs.readFileSync('examples/fpl.ts', 'utf8'));
    fs.writeFileSync(path.join(root, 'fpl.ts'), program);
    execFileSync(process.execPath, [require.resolve('typescript/bin/tsc'), '--strict', '--target', 'ES2022', '--module', 'node16', '--types', 'node', 'fpl.ts'],
      {cwd: root, stdio: ['ignore', 'inherit', 'inherit']});
    assert.equal(execFileSync(process.execPath, ['--require', path.resolve('test/fixtures/fpl_api.js'), 'fpl.js'], {cwd: root, encoding: 'utf8'}),
      expected.replaceAll('None', 'null'));
  });
});

test('a run keeps its batch limit through EOF and both pipeline paths', async t => {
  const {root, files, write} = temporary(t);
  write('items.csv', 'id,amount\na,1\nb,2\nc,3\nd,4\n');
  const policy = {limits: {batch_rows: 3}};
  const pipeline = rsp.plan(recipe, files, policy);
  const delivery = await pipeline.run(path.join(root, 'result'));
  for (const result of [await rsp.run(recipe, files, policy), await pipeline.collect(), delivery]) {
    assert.throws(() => result.batch('out', 4, 4), {code: 'RESOURCE_LIMIT', check: 'budget', remediation: /fewer rows/, loosens: /limits\.batch_rows/});
    assert.throws(() => result.batch('out', 0, 0), {code: 'INVALID_ARGUMENT'});
    if (result !== delivery) {
      assert.deepEqual([...result.batches('out')].map(rows => rows.length), [3, 1]);
      const a = result.rows('out'), b = result.rows('out');
      assert.deepEqual(a.next(), b.next());
      result.close();
      assert.throws(() => a.next(), {code: 'HANDLE_CLOSED'});
    }
    result.close();
  }
});
