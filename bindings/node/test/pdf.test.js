// Words and tables of a PDF, compared with what Rust and Python read. `tests/pdf_parity.rs` and
// `tests/pdf_reconcile.rs` make the files and the results that are compared here.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const rsp = require('..');

const fixtures = path.join(__dirname, '../../../tests/fixtures');
const file = path.join(fixtures, 'pdf_words.pdf');
const golden = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_words.parity.json'), 'utf8'));
const words = (options = {}) => rsp.pdf(file, {mode: 'words', ocr: 'never', ...options});

async function run(t, binding, policy = {}) {
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  const result = await rsp.run(recipe, {words: binding, others: words()}, {policy: {evidence: 'full', ...policy}});
  t.after(() => result.close());
  return result;
}
/** Whole numbers of a record are bigint, and those of the shared results are not. */
const plain = value => JSON.parse(JSON.stringify(value, (_, each) => typeof each === 'bigint' ? Number(each) : each));
const typed = rows => rows.map(row => Object.fromEntries(Object.entries(row).map(([name, {kind, value}]) =>
  [name, kind === 'null' ? null : kind === 'int64' ? BigInt(value) : value])));
const rows = typed(golden.rows);
const pick = (record, names) => Object.fromEntries(names.map(name => [name, record[name]]));
const placed = (records, reference) => plain(records.map(record => ({
  ...pick(record[reference], ['source', 'location', 'fingerprint']), field_locations: record.field_locations})));

test('the helper writes the binding of a PDF', () => {
  const settings = {mode: 'words', ocr: 'never', field_bboxes: true, units: 'points'};
  assert.deepEqual(words(), {path: file, adapter: 'pdf', settings});
  assert.deepEqual(words({fieldBboxes: false}).settings, {...settings, field_bboxes: false});
  assert.deepEqual(words({units: 'normalized'}).settings, {...settings, units: 'normalized'});
  assert.equal(rsp.pdf('a.pdf', {mode: 'words', ocr: 'never'}).path, path.resolve('a.pdf'));
});

test('inspect shows the fixed extraction area and the word boxes', async () => {
  const binding = rsp.pdf(file, {
    mode: 'document', ocr: 'never', labels: {address: {area: [0, 0, 612, 792]}},
  });
  const {layout} = await rsp.inspect(binding, {layout: true});
  assert.equal(layout.units, 'points');
  const boxes = layout.pages[0].boxes;
  assert.ok(boxes.some(box => box.kind === 'search' && box.name === 'address'));
  assert.ok(boxes.some(box => box.kind === 'value' && box.name === 'address'));
  assert.ok(boxes.some(box => box.kind === 'word'));
  assert.ok(boxes.every(box => !('text' in box)));
});

test('the words of a PDF are those that Rust and Python read', async t => {
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  assert.deepEqual([recipe.hash, recipe.canonicalJson()], [golden.recipe_hash, golden.canonical_json]);
  const result = await run(t, words());
  assert.equal(result.status, golden.status);
  assert.deepEqual([...result.rows('words_found')], rows);
  assert.deepEqual(plain(result.manifest.output_schema.words_found.columns), golden.schema);
  assert.deepEqual(plain(result.manifest.sources.words.formats), golden.formats);
  assert.deepEqual(placed(result.evidence(), 'source'), golden.primary);
  assert.deepEqual(placed(result.evidence('candidate'), 'candidate'), golden.candidate);
  assert.equal(result.evidence()[0].field_locations.text[0].page, 1n);
  const names = ['code', 'severity', 'subject', 'affected_count'];
  assert.deepEqual(plain(result.diagnostics.map(each => pick(each, names))), golden.diagnostics);
});

test('the places of the words can be left out', async t => {
  const result = await run(t, words({fieldBboxes: false}));
  assert.deepEqual([...result.rows('words_found')], rows);
  assert.ok(result.evidence().every(record => !('field_locations' in record)));
});

test('the places can be parts of the page', async t => {
  const {normalized} = golden;
  const result = await run(t, words({units: 'normalized'}));
  assert.deepEqual([...result.rows('words_found')], typed(normalized.rows));
  assert.deepEqual(plain(result.evidence()[0].field_locations), normalized.field_locations);
  assert.deepEqual(plain(result.manifest.sources.words.formats), normalized.formats);
});

test('a record can be a line or block', async t => {
  assert.deepEqual(Object.keys(golden.modes).sort(), ['blocks', 'lines']);
  for (const [mode, expected] of Object.entries(golden.modes)) {
    const recipe = new rsp.Recipe(expected.canonical_json);
    t.after(() => recipe.close());
    const result = await rsp.run(recipe, {words: words({mode})}, {policy: {evidence: 'full'}});
    t.after(() => result.close());
    assert.deepEqual([...result.rows('texts')], typed(expected.rows));
    assert.deepEqual(placed(result.evidence(), 'source'), expected.primary);
  }
});

test('a list of files is one source', async t => {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-pdf-')));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  const copy = path.join(root, 'copy.pdf');
  fs.copyFileSync(file, copy);
  const word = rsp.record({file: rsp.integer(), page: rsp.integer(), word_id: rsp.integer(), text: rsp.text()},
    {identity: ['file', 'page', 'word_id']});
  const source = rsp.source('words', word);
  const found = rsp.output('found', {oneRowPer: source, columns: {file: source.file, page: source.page, text: source.text}});
  const binding = rsp.pdf([file, copy], {mode: 'words', ocr: 'never'});
  assert.deepEqual(binding.path, [file, copy]);
  const result = await rsp.run(rsp.recipe('several', found), {words: binding}, {policy: {evidence: 'full'}});
  t.after(() => result.close());
  const found_rows = [...result.rows('found')], half = found_rows.length / 2;
  assert.deepEqual(found_rows.map(row => row.file), found_rows.map((_, at) => at < half ? 1n : 2n));
  assert.deepEqual(found_rows.slice(half).map(row => ({...row, file: 1n})), found_rows.slice(0, half));
  assert.equal(result.evidence()[half].source.location, 'file:2 page:1 word:1');
});

test('a PDF that cannot be read fails as in Rust and Python', async t => {
  const failure = async binding => {
    const error = await run(t, binding).then(() => assert.fail('the run succeeded'), error => error);
    assert.ok(error instanceof rsp.IresiphiError, error);
    return pick(error.record, ['code', 'phase', 'message', 'remediation']);
  };
  const {ocr, ...others} = words().settings;
  assert.deepEqual(await failure({...words(), settings: others}), golden.errors.ocr_left_out);
  assert.deepEqual(await failure(words({ocr: 'auto'})), golden.errors.ocr_auto);
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-pdf-')));
  t.after(() => fs.rmSync(root, {recursive: true, force: true}));
  const cutOff = path.join(root, 'cut_off.pdf');
  fs.writeFileSync(cutOff, fs.readFileSync(file).subarray(0, golden.cut_off_at));
  assert.deepEqual(await failure(rsp.pdf(cutOff, {mode: 'words', ocr: 'never'})), golden.errors.cut_off);
});

test('inspect says what Rust and Python say', async () => {
  const inspected = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_inspect.parity.json'), 'utf8'));
  for (const {mode, files, key, diagnostic_values, contents} of inspected) {
    const binding = rsp.pdf(files.map(name => path.join(fixtures, name)), {mode, ocr: 'never'});
    const found = await rsp.inspect(binding, {key, policy: {diagnostic_values}});
    assert.deepEqual(plain(found), contents);
    assert.equal(typeof found.pages.groups[1].rotation, 'bigint');
  }
});

test('the tables of a PDF are those that Rust and Python read', async t => {
  const drawn = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_tables.parity.json'), 'utf8'));
  const tables = (options = {}) => rsp.pdf(path.join(fixtures, 'pdf_tables.pdf'), {
    mode: 'table', ocr: 'never', headerRows: 2, repeatedColumns: ['Order'], leaveOut: {Order: {starts_with: 'Subtotal'}},
    pages: [1, '2-'], crop: [0, 0, '612.0', 700], verticalStrategy: 'lines_strict', snapTolerance: '2.5',
    numberFormat: {thousands: ','}, ...options});
  assert.deepEqual(tables().settings, drawn.settings);
  const recipe = new rsp.Recipe(drawn.canonical_json);
  t.after(() => recipe.close());
  const read = binding => rsp.run(recipe, {rows: binding}, {policy: {evidence: 'full'}});
  const result = await read(tables());
  t.after(() => result.close());
  assert.deepEqual([...result.rows('out')], typed(drawn.rows));
  assert.deepEqual(placed(result.evidence(), 'source'), drawn.primary);
  assert.deepEqual(plain(pick(result.manifest.sources.rows, Object.keys(drawn.source))), drawn.source);
  assert.deepEqual(plain(await rsp.inspect(tables(), {key: ['page', 'table', 'row']})), drawn.contents);
  await assert.rejects(read(tables({tableIndex: 2})), error => {
    assert.deepEqual(pick(error.record, Object.keys(drawn.table_index_2)), drawn.table_index_2);
    return true;
  });
  await assert.rejects(read(tables({snapTolerance: 2.5})), {code: 'NON_PORTABLE'});
  assert.throws(() => words({tableIndex: 2}), {code: 'INVALID_BINDING'});
  const every = {
    headerRow: 1, columns: ['a', null], tableIndex: 1, wrappedColumns: ['a'], continuation: 'same_columns', stopAt: {a: 'Total'}, explicitVerticalLines: [1, '2.5'], explicitHorizontalLines: [3], withinBbox: [0, 0, 1, 1], outsideBbox: [0, 0, 1, 1],
    horizontalStrategy: 'lines', joinTolerance: 1, intersectionTolerance: 1, edgeMinLength: 1, dateFormat: 'a',
    timestampFormat: 'b', timezone: 'c'};
  const names = Object.keys(every).map(name => name.replace(/[A-Z]/g, letter => `_${letter.toLowerCase()}`));
  assert.deepEqual(pick(tables(every).settings, names), Object.fromEntries(names.map((name, at) => [name, Object.values(every)[at]])));
});

test('a table without lines is what Rust and Python read', async t => {
  const golden = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_text_tables.parity.json'), 'utf8'));
  const table = (options = {}) => rsp.pdf(path.join(fixtures, 'pdf_text_tables.pdf'), {
    mode: 'table', ocr: 'never', verticalStrategy: 'text', horizontalStrategy: 'text', wrappedColumns: ['Description'],
    repeatedColumns: ['Order'], leaveOut: {Description: ''}, numberFormat: {thousands: ','}, ...options});
  assert.deepEqual(table().settings, golden.settings);
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  const read = binding => rsp.run(recipe, {rows: binding}, {policy: {evidence: 'full'}});
  const result = await read(table());
  t.after(() => result.close());
  assert.deepEqual([...result.rows('out')], typed(golden.rows));
  assert.deepEqual(placed(result.evidence(), 'source'), golden.primary);
  assert.deepEqual(plain(pick(result.manifest.sources.rows, Object.keys(golden.source))), golden.source);
  assert.deepEqual(plain(await rsp.inspect(table())), golden.contents);
  await assert.rejects(read(table({wrappedColumns: undefined})), error => {
    assert.deepEqual(pick(error.record, Object.keys(golden.not_wrapped)), golden.not_wrapped);
    return true;
  });
});

test('a table over several pages is what Rust and Python read', async t => {
  const golden = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_long_tables.parity.json'), 'utf8'));
  const table = (options = {}) => rsp.pdf(path.join(fixtures, 'pdf_long_tables.pdf'), {
    mode: 'table', ocr: 'never', continuation: 'same_columns', stopAt: {Order: 'Total'},
    leaveOut: {Order: {starts_with: 'Carried'}}, repeatedColumns: ['Order'], wrappedColumns: ['Item'],
    numberFormat: {thousands: ','}, ...options});
  assert.deepEqual(table().settings, golden.settings);
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  const read = binding => rsp.run(recipe, {rows: binding}, {policy: {evidence: 'full'}});
  const result = await read(table());
  t.after(() => result.close());
  assert.deepEqual([...result.rows('out')], typed(golden.rows));
  assert.deepEqual(placed(result.evidence(), 'source'), golden.primary);
  assert.deepEqual(plain(pick(result.manifest.sources.rows, Object.keys(golden.source))), golden.source);
  assert.deepEqual(plain(await rsp.inspect(table(), {key: ['page', 'table', 'row']})), golden.contents);
  await assert.rejects(read(table({continuation: 'repeated_header'})), error => {
    assert.deepEqual(pick(error.record, Object.keys(golden.repeated_header)), golden.repeated_header);
    return true;
  });
});

test('documents with labels are what Rust and Python read', async t => {
  const golden = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_documents.parity.json'), 'utf8'));
  const file = path.join(fixtures, 'pdf_documents.pdf');
  const invoices = (options = {}) => rsp.pdf(file, {
    mode: 'document', ocr: 'never', startsAt: 'Invoice number',
    labels: {
      'Bill to': {direction: 'below', lines: 2, stopAt: '7'},
      'Total due': {box: [300, '420.5', -2, 14], valueRegex: '[0-9,.]+'}},
    outsideBbox: [40, 195, 360, 245], dateFormat: 'DD/MM/YYYY', numberFormat: {thousands: ','}, ...options});
  assert.deepEqual(invoices().settings, golden.settings);
  assert.deepEqual(invoices({labels: {a: 'left', b: {text: ['B'], take: undefined}}}).settings.labels, {a: 'left', b: {text: ['B']}});
  assert.throws(() => invoices({labels: {a: {stop_at: 'B'}}}), {code: 'INVALID_BINDING'});
  assert.throws(() => invoices({headerRow: 1}), {code: 'INVALID_BINDING'});
  const lines = rsp.pdf(file, {mode: 'table', ocr: 'never', numberFormat: {thousands: ','}});
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  const read = binding => rsp.run(recipe, {invoices: binding, lines}, {policy: {evidence: 'full'}});
  const result = await read(invoices());
  t.after(() => result.close());
  assert.deepEqual([...result.rows('found')], typed(golden.rows));
  assert.deepEqual(placed(result.evidence('candidate'), 'candidate'), golden.candidate);
  assert.deepEqual(plain(pick(result.manifest.sources.invoices, Object.keys(golden.source))), golden.source);
  for (const [name, diagnostic_values] of [['contents', false], ['contents_with_values', true]]) {
    const contents = await rsp.inspect(invoices(), {key: ['file', 'page'], policy: {diagnostic_values}});
    assert.deepEqual(plain(contents), golden[name]);
  }
  await assert.rejects(read(invoices({startsAt: undefined})), error => {
    assert.deepEqual(pick(error.record, Object.keys(golden.without_starts_at)), golden.without_starts_at);
    return true;
  });
});

test('one recipe reconciles CSV, JSON and PDF as in Rust and Python', async t => {
  const golden = JSON.parse(fs.readFileSync(path.join(fixtures, 'pdf_invoices.parity.json'), 'utf8'));
  const folder = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-pdf-')));
  t.after(() => fs.rmSync(folder, {recursive: true}));
  const at = name => path.join(folder, name);
  for (const [name, text] of Object.entries(golden.files)) fs.writeFileSync(at(name), text);
  fs.copyFileSync(path.join(fixtures, 'pdf_invoices.pdf'), at('invoices.pdf'));
  const labels = {invoice: {text: 'Invoice number'}, date: {text: 'Invoice date'}};
  const formats = {dateFormat: 'DD/MM/YYYY', numberFormat: {thousands: ','}};
  const headers = rsp.pdf(at('invoices.pdf'), {
    mode: 'document', ocr: 'never', startsAt: 'invoice',
    labels: {...labels, total: {text: 'Total due', box: [300, 420, -2, 14]}}, ...formats});
  const lines = labels => rsp.pdf(at('invoices.pdf'), {
    mode: 'table', ocr: 'never', labels, startsAt: 'invoice', continuation: 'repeated_header',
    columns: {line: 'No.', item: 'Item code', quantity: 'Qty', amount: 'Line total'}, ...formats});
  assert.deepEqual({headers: headers.settings, lines: lines(labels).settings}, golden.settings);
  const rates = rsp.csv(at('rates.csv'));
  const documents = rsp.json([at('1.json'), at('2.json')]);
  const recipe = new rsp.Recipe(golden.canonical_json);
  t.after(() => recipe.close());
  assert.equal(recipe.hash, golden.recipe_hash);
  const policy = {evidence: 'full'};
  const each = {
    pdf: [headers, lines(labels)], json: [documents, documents],
    csv: [rsp.csv(at('headers.csv')), rsp.csv(at('lines.csv'))]};
  for (const [name, [own, details]] of Object.entries(each)) {
    const bindings = {headers: own, lines: details, rates};
    const result = await rsp.run(recipe, bindings, {policy});
    t.after(() => result.close());
    for (const [output, rows] of Object.entries(golden.rows)) {
      assert.deepEqual([...result.rows(output)], typed(rows));
    }
    assert.equal(result.manifest.recipe_hash, golden.recipe_hash);
    if (name !== 'pdf') continue;
    const evidence = plain([...result.evidence()]).map(({output, status, source, field_locations}) =>
      ({output, status, location: source.location, field_locations}));
    assert.deepEqual(evidence, golden.evidence);
    const {sources} = plain(result.manifest);
    assert.deepEqual(sources.headers.shared_read, golden.shared_read);
    assert.deepEqual(pick(sources.lines, Object.keys(golden.lines)), golden.lines);
    (await rsp.run(recipe, bindings, {policy, destination: at('bundle')})).close();
    const kept = (await rsp.readBundle(at('bundle')))._evidence.map(row => JSON.parse(row.record_json));
    assert.deepEqual(kept.map(record => record.field_locations), golden.evidence.map(record => record.field_locations));
  }
  const adds = new rsp.Recipe(golden.adds_up.canonical_json);
  t.after(() => adds.close());
  await assert.rejects(rsp.run(adds, {headers, lines: lines(golden.adds_up.labels), rates}, {policy}), error => {
    assert.deepEqual(pick(error.record, Object.keys(golden.adds_up.error)), golden.adds_up.error);
    return true;
  });
});

test('a limit can be set', async t => {
  for (const limit of ['pdf_pages', 'pdf_stream_bytes', 'pdf_tokens']) {
    await assert.rejects(run(t, words(), {limits: {[limit]: 1}}), error => {
      assert.equal(error.code, 'RESOURCE_LIMIT');
      return error.message.includes(`limits.${limit}`);
    });
    const result = await run(t, words(), {limits: {[limit]: 100_000}});
    assert.equal(result.manifest.limits[limit], 100_000n);
  }
});

test('relative bounds and table column layout geometry work in Node', async () => {
  const file = path.join(fixtures, 'pdf_documents.pdf');
  const relative = rsp.pdf(file, {
    mode: 'document',
    ocr: 'never',
    labels: {
      Buyer: {below: ['Bill to'], above: 'Total due', rightOf: 'From', leftOf: 'Invoice number'},
    },
  });
  assert.deepEqual(relative.settings.labels.Buyer, {
    below: ['Bill to'],
    above: 'Total due',
    right_of: 'From',
    left_of: 'Invoice number',
  });

  const table = rsp.pdf(path.join(fixtures, 'pdf_tables.pdf'), {
    mode: 'table',
    ocr: 'never',
    headerRows: 2,
  });
  const found = await rsp.inspect(table, {layout: true, policy: {diagnostic_values: true}});
  const boxes = found.layout.pages[0].boxes;
  const cols = boxes.filter(b => b.kind === 'column');
  assert.ok(cols.length >= 3);
  assert.equal(cols[0].column, 1n);
  assert.ok(boxes.some(b => b.kind === 'cell' && b.row != null && b.text));
});
