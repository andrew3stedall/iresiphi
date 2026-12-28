const {test, describe} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const util = require('node:util');
const rsp = require('..');

/** Run over `files`, each the text of a CSV or JSON document. Rows of every output, by its id. */
async function collect(recipe, files) {
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-authoring-'));
  try {
    const bindings = Object.fromEntries(Object.entries(files).map(([name, text]) => {
      const adapter = /^\s*[[{]/.test(text) ? 'json' : 'csv', file = path.join(folder, `${name}.${adapter}`);
      fs.writeFileSync(file, text);
      return [name, rsp[adapter](file)];
    }));
    const result = await rsp.run(recipe, bindings);
    return Object.fromEntries(result.outputs.map(table => [table, [...result.rows(table)]]));
  } finally { fs.rmSync(folder, {recursive: true, force: true}); }
}
const oneOutput = (oneRowPer, columns, options = {}) => rsp.recipe('test', rsp.output('out', {oneRowPer, columns, ...options}));
const column = (rows, name) => rows.map(row => row[name]);
/** A row without the status columns every output has. */
const values = row => Object.fromEntries(Object.entries(row).filter(([name]) => !name.startsWith('_')));

const Line = rsp.record({id: rsp.text(), sku: rsp.text(), quantity: rsp.decimal(), sold: rsp.date()}, {identity: 'id'});
const Price = rsp.record({
  id: rsp.text(), sku: rsp.text(), price: rsp.decimal(), start: rsp.date(), end: rsp.date({nullable: true}),
}, {identity: 'id'});
const Refund = rsp.record({id: rsp.text(), line: rsp.text(), reason: rsp.text(), amount: rsp.decimal()}, {identity: 'id'});
const Reason = rsp.record({code: rsp.text(), label: rsp.text()}, {identity: 'code'});
const lines = rsp.source('lines', Line), prices = rsp.source('prices', Price);
const refunds = rsp.source('refunds', Refund), reasons = rsp.source('reasons', Reason);
const files = {
  lines: 'id,sku,quantity,sold\n1,A,2,2026-01-10\n2,A,3,2026-02-10\n3,B,1,2026-01-10\n4,Z,5,2026-01-10\n',
  prices: 'id,sku,price,start,end\np1,A,10.00,2026-01-01,2026-02-01\np2,A,12.50,2026-02-01,\\N\np3,B,0.125,2026-01-01,\\N\n',
  refunds: 'id,line,reason,amount\nr1,1,d,1.50\nr2,1,l,2.00\nr3,2,d,4.00\n',
  reasons: 'code,label\nd,damaged\nl,late\n',
};
const some = (...names) => Object.fromEntries(names.map(name => [name, files[name]]));
const SIGNS = '00eb64cc14819fbd10039d0df6c0f7fe8e1ff731183b9aa733f757e1f0bdd14e';
const QUOTIENTS = '475eefce7fd9c825acb2d3914867dcaedb76752ed169300f53c5915a3e213fbe';
const TEXTS = 'f9cb268fc45e782af780667703a6be409693fb63a2ffc3365a1506be5bca07cb';
const KEYS = '34c73e870e08a79c73ff458245a4fdf2c52cf2ae67a63a0c5dddbaafd812e97d';
const MEANS = '49ee19208bba35818dfd429f52d8c14f57f78fb458e0df61c438fdaca448c084';
const DATES = '07a1f8d7756a916349ecd2aba74be5833cfc6846bc25b4c288532c651b78e3ab';
const WHOLE_ELEMENTS = '677046e681e59fcd00e1f3872815e186df8c671b1ecd864dbae33bed0f0b9952';
/** Each line's price on the day it was sold. */
const priced = () => lines.lookup(prices, {on: {sku: lines.sku}, when: rsp.validOn(lines.sold, prices.start, prices.end)});

describe('the examples compile to the recipes the Python examples do', () => {
  const golden = JSON.parse(fs.readFileSync('../../tests/fixtures/authoring.parity.json', 'utf8'));
  for (const [name, hash] of Object.entries(golden))
    test(name, () => assert.equal(require(`../dist/examples/${name}.js`).recipe.hash, hash));
});

test('a recipe does not depend on what else was written', () => {
  const before = oneOutput(lines, {id: lines.id}).canonicalJson();
  priced(); lines.details(refunds, {on: {line: lines.id}});
  assert.equal(oneOutput(lines, {id: lines.id}).canonicalJson(), before);
});
test('every name can be imported by an ES module', async () => {
  const module = await import('@iresiphi/node');
  for (const name of Object.keys(rsp)) assert.equal(module[name], rsp[name], name);
});

describe('what each part of the vocabulary means when a recipe runs', () => {
  test('windows and exact percentiles run through finished outputs', async () => {
    const base = rsp.output('base', {oneRowPer: lines, columns: {id: lines.id, sku: lines.sku, quantity: lines.quantity}});
    const ranked = rsp.window('ranked', {over: base, columns: {
      position: {function: 'row_number', partitionBy: ['sku'], orderBy: [{field: 'quantity', descending: true}]},
      running: {function: 'running_sum', partitionBy: ['sku'], orderBy: [{field: 'quantity', descending: true}], value: 'quantity'},
    }});
    const stats = rsp.output('stats', {oneRowPer: ranked.sku, columns: {
      median: ranked.quantity.median({scale: 2}), p75: ranked.quantity.percentile('0.75', {scale: 2}),
    }});
    const recipe = rsp.recipe('window statistics', [base, ranked, stats]);
    assert.equal(recipe.hash, 'fb5878375855d71afc1586441ea3d1360b4f0e291b4090f57905932a9b4a6bd1');
    const rows = await collect(recipe, some('lines'));
    assert.deepEqual(column(rows.ranked, 'position'), [2n, 1n, 1n, 1n]);
    assert.deepEqual(column(rows.ranked, 'running'), ['5', '3', '1', '5']);
    const a = rows.stats.find(row => row.sku === 'A');
    assert.deepEqual([a.median, a.p75], ['2.50', '2.75']);
    assert.throws(() => ranked.running.sum(), /rows repeat/);
  });

  test('graduated charges split usage across a looked-up schedule', async () => {
    const bands = rsp.source('bands', rsp.record({
      id: rsp.text(), sku: rsp.text(), lower: rsp.decimal(), upper: rsp.decimal({nullable: true}), rate: rsp.decimal(),
    }, {identity: 'id'}));
    const band = lines.details(bands, {on: {sku: lines.sku}});
    const charge = rsp.graduated(lines.quantity, {
      lower: band.lower, upper: band.upper, rate: band.rate, bounds: 'half_open', scale: 2,
    });
    const review = rsp.output('review', {oneRowPer: lines, columns: {id: lines.id, charge}});
    const recipe = rsp.recipe('graduated charges', review);
    assert.equal(recipe.hash, '05f4fe1b191da37da526eea240ad3bc625957c29792a88cac9b40c582cf2f190');
    const {review: rows} = await collect(recipe, {
      ...some('lines'), bands: 'id,sku,lower,upper,rate\n1,A,0,2,5\n2,A,2,\\N,3\n',
    });
    assert.deepEqual(column(rows, 'charge'), ['10.00', '13.00', null, null]);
  });

  test('regular expressions match, extract and replace text', async () => {
    const items = rsp.source('items', rsp.record({id: rsp.text(), code: rsp.text({nullable: true})}, {identity: 'id'}));
    const pattern = '([A-Z]+)-([0-9]+)';
    const recipe = rsp.recipe('regex', rsp.output('out', {oneRowPer: items, columns: {
      matches: items.code.regexMatch(pattern), suffix: items.code.regexExtract(pattern, 2),
      clean: items.code.regexReplace(pattern, 'X'),
    }}));
    assert.equal(recipe.hash, '5b2649876f68f35e6129430babc1577e656d54386dd1ae8af13ce526a877b887');
    const {out} = await collect(recipe, {items: 'id,code\n1,EU-10 US-20\n2,other\n3,\\N\n'});
    assert.deepEqual(out.map(values), [
      {matches: true, suffix: '10', clean: 'X US-20'},
      {matches: false, suffix: null, clean: 'other'},
      {matches: null, suffix: null, clean: null},
    ]);
    assert.throws(() => rsp.recipe('bad', rsp.output('out', {oneRowPer: items, columns: {
      matches: items.code.regexMatch('['),
    }})), /regular expression/);
  });

  test('timestamps preserve exact instants and use local calendar parts', async () => {
    const events = rsp.source('events', rsp.record({id: rsp.text(), at: rsp.timestamp({nullable: true})}, {identity: 'id'}));
    const zone = 'America/New_York';
    const recipe = rsp.recipe('timestamps', rsp.output('out', {oneRowPer: events, columns: {
      day: events.at.toDate(zone), hour: events.at.hour(zone), instant: events.at.addSeconds(1).toText(),
    }}));
    assert.equal(recipe.hash, 'f874b67347ae1c9cffd7b65b60ba73d7fa279fb9728588581f537d10fe1b4be7');
    const {out} = await collect(recipe, {events:
      'id,at\nleap,2024-03-01T00:00:00.123456789Z\nbefore,2024-03-10T01:59:59-05:00\n' +
      'after,2024-03-10T03:00:00-04:00\nmissing,\\N\n'});
    assert.deepEqual(out.map(values), [
      {day: '2024-02-29', hour: 19n, instant: '2024-03-01T00:00:01.123456789Z'},
      {day: '2024-03-10', hour: 1n, instant: '2024-03-10T07:00:00Z'},
      {day: '2024-03-10', hour: 3n, instant: '2024-03-10T07:00:01Z'},
      {day: null, hour: null, instant: null},
    ]);
    await assert.rejects(collect(recipe, {events: 'id,at\nbad,2024-03-10T02:30:00\n'}), /timestamp/i);
  });

  test('values', async () => {
    const big = lines.quantity.atLeast(3);
    const {out} = await collect(oneOutput(lines, {
      double: lines.quantity.times(2), left: rsp.constant('decimal', 10).minus(lines.quantity).minus('0.5'), more: lines.quantity.plus(1n),
      big, small: big.not(), band: lines.quantity.moreThan(1).and(lines.quantity.lessThan(5)),
      either: lines.sku.equals('B').or(lines.sku.equals('A').not()), size: rsp.case(big, 'large', 'small'),
      early: lines.sold.atMost('2026-01-31'), whole: lines.quantity.toInteger(), text: lines.quantity.toText(),
      number: lines.id.toInteger().toDecimal(), day: lines.sold.toText().toDate(), constant: 'AUD', one: 1, yes: true,
    }), some('lines'));
    assert.deepEqual(values(out[0]), {
      double: '4', left: '7.5', more: '3', big: false, small: true, band: true, either: false, size: 'small', early: true,
      whole: 2n, text: '2', number: '1', day: '2026-01-10', constant: 'AUD', one: 1n, yes: true});
    assert.deepEqual(column(out, 'size'), ['small', 'large', 'small', 'large']);
  });

  test('sign and membership', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const item = rsp.source('items', rsp.record({
      id: rsp.text(), kind: rsp.text({nullable: true}), amount: rsp.decimal({nullable: true}), count: rsp.integer(),
    }, {identity: 'id'}));
    const review = rsp.output('review', {oneRowPer: item, columns: {
      kind: item.kind, amount: item.amount, credit: item.amount.negate(), size: item.amount.abs(), count: item.count.negate().abs(),
      off: item.amount.minus('2.5').abs().moreThan(1), listed: item.kind.isIn(['a', 'b', 'c']),
      one: item.amount.isIn(['-1.50']), other: item.kind.isIn(['a']).not(),
    }});
    const recipe = rsp.recipe('signs', [review, rsp.output('total', {oneRowPer: [], columns: {
      size: review.amount.sum().abs(), sizes: review.size.sum(), credit: review.credit.sum().negate()}})]);
    assert.equal(recipe.hash, SIGNS);
    const {review: rows, total} = await collect(recipe, {items: 'id,kind,amount,count\n1,a,-1.50,2\n2,d,3.00,-4\n3,\\N,\\N,0\n'});
    assert.deepEqual(values(rows[0]), {kind: 'a', amount: '-1.50', credit: '1.50', size: '1.50', count: 2n, off: true, listed: true, one: true, other: false});
    assert.deepEqual(values(rows[2]), {kind: null, amount: null, credit: null, size: null, count: 0n, off: null, listed: null, one: null, other: null});
    assert.deepEqual(values(total[0]), {size: '1.50', sizes: '4.50', credit: '1.50'});
  });

  test('text', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const item = rsp.source('items', rsp.record({
      id: rsp.text(), kind: rsp.text({nullable: true}), amount: rsp.decimal({nullable: true}), count: rsp.integer(),
    }, {identity: 'id'}));
    const review = rsp.output('review', {oneRowPer: item, columns: {
      clean: item.kind.trim().upper(), lower: item.kind.lower(),
      first: item.kind.trim().slice(0, 2), last: item.kind.slice(-2), most: item.kind.slice(1, -1),
      region: item.kind.part('-', 0).trim(), number: item.kind.part('-', 1),
      plain: item.kind.replace('-', '').replace(' ', ''),
      before: item.id.padStart(4, '0'), after: item.id.padEnd(3, '.'),
      key: rsp.joinText([item.id, item.count.toText(), 'x'], '/'), both: rsp.joinText([item.id, item.kind]),
      filled: rsp.joinText([item.id, rsp.coalesce(item.kind, '')], ':'),
    }});
    const recipe = rsp.recipe('texts', [review, rsp.output('total', {oneRowPer: review.clean, columns: {rows: rsp.count(review)}})]);
    assert.equal(recipe.hash, TEXTS);
    const names = ['clean', 'lower', 'first', 'last', 'most', 'region', 'number', 'plain', 'before', 'after', 'key', 'both', 'filled'];
    const {review: rows} = await collect(recipe, {items: 'id,kind,amount,count\n1,eu-10 ,1,2\n2,EU-10,1,-4\n3,\\N,1,0\n4,us,1,0\n'});
    assert.deepEqual(rows.map(row => names.map(name => row[name])), [
      ['EU-10', 'eu-10 ', 'eu', '0 ', 'u-10', 'eu', '10 ', 'eu10', '0001', '1..', '1/2/x', '1eu-10 ', '1:eu-10 '],
      ['EU-10', 'eu-10', 'EU', '10', 'U-1', 'EU', '10', 'EU10', '0002', '2..', '2/-4/x', '2EU-10', '2:EU-10'],
      [null, null, null, null, null, null, null, null, '0003', '3..', '3/0/x', null, '3:'],
      ['US', 'us', 'us', 'us', '', 'us', null, 'us', '0004', '4..', '4/0/x', '4us', '4:us'],
    ]);
  });
  test('dates', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const price = priced();
    const review = rsp.output('review', {oneRowPer: lines, columns: {
      due: lines.sold.addDays(30), terms: lines.sold.addDays(lines.quantity.toInteger()),
      month: lines.sold.addMonths(1), back: lines.sold.addMonths(-1n),
      held: lines.sold.daysSince(price.start), left: price.end.daysSince(lines.sold), since: lines.sold.daysSince('2026-01-31'),
    }});
    const recipe = rsp.recipe('dates', [review, rsp.output('total', {oneRowPer: [], columns: {
      held: review.held.average({scale: 1}), due: review.due.max()}})]);
    assert.equal(recipe.hash, DATES);
    const out = await collect(recipe, {prices: files.prices,
      lines: 'id,sku,quantity,sold\n1,A,2,2026-01-31\n2,A,3,2026-03-31\n3,Z,1,2024-02-29\n'});
    assert.deepEqual(out.review.map(row => [row.due, row.terms, row.month, row.back, row.held, row.left, row.since]), [
      ['2026-03-02', '2026-02-02', '2026-02-28', '2025-12-31', 30n, 1n, 0n],
      ['2026-04-30', '2026-04-03', '2026-04-30', '2026-02-28', 58n, null, 59n],
      ['2024-03-30', '2024-03-01', '2024-03-29', '2024-01-29', null, null, -702n]]);
    assert.deepEqual(values(out.total[0]), {held: '44.0', due: '2026-04-30'});
    assert.equal(String(price.end.daysSince(lines.sold)), 'lines_prices.end.daysSince(lines.sold)');
    const rates = rsp.output('rates', {oneRowPer: lines, columns: {length: price.end.daysSince(price.start)}});
    assert.throws(() => rates.length.sum(), /comes from a lookup/);
  });
  test('calculated keys', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const price = lines.lookup(prices, {on: [[prices.sku.trim().upper(), lines.sku.trim().upper()]],
      when: rsp.validOn(lines.sold, prices.start, prices.end)});
    const reason = price.lookup(reasons, {on: [['code', rsp.joinText([price.id.slice(0, 1), price.sku.trim().lower()], '-')]]});
    const refund = lines.details(refunds, {on: [[refunds.line.part('/', 0), lines.id]]});
    const recipe = rsp.recipe('keys', rsp.output('out', {oneRowPer: lines,
      columns: {price: price.price, label: reason.label, refunded: refund.amount.sum()}}));
    assert.equal(recipe.hash, KEYS);
    const {out} = await collect(recipe, {lines: 'id,sku,quantity,sold\n1, a,2,2026-01-10\n2,A ,3,2026-02-10\n3,Z,1,2026-02-10\n',
      prices: 'id,sku,price,start,end\np1,A\t,10.00,2026-01-01,2026-02-01\nq2,a,12.50,2026-02-01,\\N\n',
      reasons: 'code,label\np-a,first\nq-a,second\n',
      refunds: 'id,line,reason,amount\nr1,1/a,x,2.00\nr2,1/b,x,1.50\nr3,2,x,4.00\n'});
    assert.deepEqual(out.map(row => [row.price, row.label, row.refunded]),
      [['10.00', 'first', '3.50'], ['12.50', 'second', '4.00'], [null, null, null]]);
  });
  test('averages and distinct counts', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const refund = lines.details(refunds, {on: {line: lines.id}});
    const review = rsp.output('review', {oneRowPer: lines, columns: {
      sku: lines.sku, quantity: lines.quantity, refund: refund.amount.average({scale: 2}),
      reasons: refund.reason.countDistinct(),
      large: refund.amount.average({scale: 1, where: refund.amount.moreThan('1.75')}),
    }});
    const bySku = rsp.output('by_sku', {oneRowPer: [review.sku], columns: {
      refund: review.refund.average({scale: 3}), quantity: review.quantity.average({scale: 1}),
      reasons: review.reasons.countDistinct(), each: review.reasons.average({scale: 2}),
    }});
    const recipe = rsp.recipe('means', [review, bySku]);
    assert.equal(recipe.hash, MEANS);
    const out = await collect(recipe, {lines: files.lines, refunds: files.refunds});
    assert.deepEqual(out.review.map(row => [row.refund, row.reasons, row.large]),
      [['1.75', 2n, '2.0'], ['4.00', 1n, '4.0'], [null, 0n, null], [null, 0n, null]]);
    assert.deepEqual(out.by_sku.map(row => [row.sku, row.refund, row.quantity, row.reasons, row.each]),
      [['A', '2.875', '2.5', 2n, '1.50'], ['B', null, '1.0', 1n, '0.00'], ['Z', null, '5.0', 1n, '0.00']]);
    assert.equal(String(review.refund.average({scale: 3})), 'review.refund.average({scale: 3})');
    assert.equal(String(refund.reason.countDistinct()), 'refunds.reason.countDistinct()');
    assert.throws(() => refund.reason.average({scale: 2}), /refunds.reason is text, not a number to average/);
    assert.throws(() => lines.sku.countDistinct(), /nothing to total/);
    // Counting the values a lookup repeats adds nothing up, so it is allowed.
    const rates = rsp.output('rates', {oneRowPer: lines, columns: {rate: priced().price}});
    rates.rate.countDistinct();
    assert.throws(() => rates.rate.average({scale: 2}), /comes from a lookup/);
  });
  test('division', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const item = rsp.source('items', rsp.record({
      id: rsp.text(), kind: rsp.text({nullable: true}), amount: rsp.decimal({nullable: true}), count: rsp.integer(),
    }, {identity: 'id'}));
    const review = rsp.output('review', {oneRowPer: item, columns: {
      kind: item.kind, amount: item.amount, count: item.count,
      each: item.amount.divide(item.count.toDecimal(), {scale: 4, onZero: 'null'}),
      half: item.amount.divide(2, {scale: 2}), up: item.amount.divide('0.7', {scale: 0, rounding: 'away_from_zero'}),
      whole: item.count.divide(3, {scale: 3}), part: rsp.constant('integer', 1).divide(item.count, {scale: 2, onZero: 'null'}),
    }});
    const recipe = rsp.recipe('quotients', [review, rsp.output('total', {oneRowPer: [], columns: {
      mean: review.amount.sum().divide(rsp.count(review.amount).toDecimal(), {scale: 2}),
      share: review.amount.sum({where: review.kind.equals('a')}).divide(review.amount.sum(), {scale: 4}),
      halves: review.half.sum()}})]);
    assert.equal(recipe.hash, QUOTIENTS);
    const {review: rows, total} = await collect(recipe, {items: 'id,kind,amount,count\n1,a,-1.50,2\n2,d,3.00,-4\n3,\\N,\\N,0\n4,d,1.00,0\n'});
    assert.deepEqual(rows.map(row => [row.each, row.half, row.up, row.whole, row.part]), [
      ['-0.7500', '-0.75', '-3', '0.667', '0.50'],
      ['-0.7500', '1.50', '5', '-1.333', '-0.25'],
      [null, null, null, '0.000', null],
      [null, '0.50', '2', '0.000', null]]);
    assert.deepEqual(values(total[0]), {mean: '0.83', share: '-0.6000', halves: '1.25'});
    const price = priced();
    const rates = rsp.output('rates', {oneRowPer: lines, columns: {
      units: lines.quantity.divide(price.price, {scale: 2}), rate: price.price.divide(lines.quantity, {scale: 2}),
      inverse: rsp.constant('decimal', 1).divide(price.price, {scale: 2})}});
    rates.units.sum();
    assert.throws(() => rates.rate.sum(), /comes from a lookup/);
    assert.throws(() => rates.inverse.sum(), /comes from a lookup/);
    await assert.rejects(collect(oneOutput(lines, {over: lines.quantity.divide(0, {scale: 2})}), some('lines')),
      error => error.code === 'DIVISION_BY_ZERO' && error.message.includes('over: a divisor is zero (lines record 2)'));
  });

  test('an exact half away from zero', async () => {
    const item = rsp.source('items', rsp.record({id: rsp.text(), amount: rsp.decimal()}, {identity: 'id'}));
    const rounding = 'half_away_from_zero';
    const {out} = await collect(oneOutput(item, {
      rounded: item.amount.round(2, rounding), tenth: item.amount.divide(10, {scale: 2, rounding}),
    }), {items: 'id,amount\n1,0.125\n2,-0.125\n3,0.121\n4,0.25\n5,-0.25\n'});
    assert.deepEqual(column(out, 'rounded'), ['0.13', '-0.13', '0.12', '0.25', '-0.25']);
    assert.deepEqual(column(out, 'tenth'), ['0.01', '-0.01', '0.01', '0.03', '-0.03']);
  });

  test('lookup in effect on a date', async () => {
    const price = priced(), cost = lines.quantity.times(price.price);
    const {out} = await collect(oneOutput(lines, {
      price: price.price, known: rsp.coalesce(price.price, 0), missing: price.price.isNull(), cost: cost.round(2), up: cost.round(2, 'away_from_zero'),
    }), some('lines', 'prices'));
    assert.deepEqual(column(out, 'price'), ['10.00', '12.50', '0.125', null]);
    assert.deepEqual(column(out, 'known').at(-1), '0');
    assert.deepEqual(column(out, 'missing'), [false, false, false, true]);
    assert.deepEqual(column(out, 'cost'), ['20.00', '37.50', '0.12', null]);
    assert.equal(out[2].up, '0.13');
    assert.deepEqual(column(out, '_status'), ['matched', 'matched', 'matched', 'unmatched']);
  });

  test('lookup from a looked-up row', async () => {
    const line = refunds.lookup(lines, {on: {id: refunds.line}});
    const price = line.lookup(prices, {on: {sku: line.sku}, when: rsp.validOn(line.sold, prices.start, prices.end)});
    const {out} = await collect(oneOutput(refunds, {id: refunds.id, price: price.price}), some('lines', 'prices', 'refunds'));
    assert.deepEqual(column(out, 'price'), ['10.00', '10.00', '12.50']);
  });

  test('a calculated date chooses an interval without equality keys', async () => {
    const price = lines.lookup(prices, {when: rsp.validOn(lines.sold.addDays(1), prices.start, prices.end)});
    const {out} = await collect(oneOutput(lines, {price: price.price}), {
      lines: 'id,sku,quantity,sold\n1,A,2,2026-01-31\n',
      prices: 'id,sku,price,start,end\n1,A,10,2026-01-01,2026-02-01\n2,A,20,2026-02-01,\\N\n',
    });
    assert.deepEqual(column(out, 'price'), ['20']);
  });

  test('two lookups of one target', async () => {
    const moves = rsp.source('moves', rsp.record({id: rsp.text(), origin: rsp.text(), destination: rsp.text()}, {identity: 'id'}));
    const places = rsp.source('places', rsp.record({code: rsp.text(), city: rsp.text()}, {identity: 'code'}));
    const origin = moves.lookup(places, {name: 'origin', on: {code: moves.origin}});
    const destination = moves.lookup(places, {name: 'destination', on: {code: moves.destination}});
    const {out} = await collect(oneOutput(moves, {from: origin.city, to: destination.city}),
      {moves: 'id,origin,destination\n1,x,y\n', places: 'code,city\nx,Perth\ny,Hobart\n'});
    assert.deepEqual(values(out[0]), {from: 'Perth', to: 'Hobart'});
  });

  test('lookup in two ranges', async () => {
    const parcels = rsp.source('parcels', rsp.record({id: rsp.text(), weight: rsp.decimal(), zone: rsp.integer()}, {identity: 'id'}));
    const bands = rsp.source('bands', rsp.record({
      id: rsp.text(), low: rsp.decimal(), high: rsp.decimal({nullable: true}), first: rsp.integer(), last: rsp.integer(),
    }, {identity: 'id'}));
    const band = parcels.lookup(bands, {when: [
      rsp.inRange(parcels.weight.times('0.5'), bands.low, bands.high), rsp.inRange(parcels.zone, bands.first, bands.last, 'inclusive')]});
    const {out} = await collect(oneOutput(parcels, {band: band.id}),
      {parcels: 'id,weight,zone\n1,10,2\n2,20,2\n3,2,9\n', bands: 'id,low,high,first,last\na,0,10,1,2\nb,10,\\N,1,2\n'});
    assert.deepEqual(column(out, 'band'), ['a', 'b', null]);
  });

  test('details', async () => {
    const refund = lines.details(refunds, {on: {line: lines.id}});
    const {out} = await collect(oneOutput(lines, {
      refunds: rsp.count(refund), damaged: rsp.count(refund, {where: refund.reason.equals('d')}), reasons: rsp.count(refund.reason),
      total: refund.amount.sum(), late: refund.amount.sum({where: refund.reason.equals('l')}), least: refund.amount.min(), most: refund.amount.max(),
      net: lines.quantity.minus(rsp.coalesce(refund.amount.sum(), 0)),
      doubled: refund.amount.times(2).sum(), late_doubled: refund.amount.times(2).sum({where: refund.reason.equals('l')}),
      worst: rsp.case(refund.reason.equals('d'), refund.amount, '0.00').max(),
    }), some('lines', 'refunds'));
    assert.deepEqual(values(out[0]), {refunds: 2n, damaged: 1n, reasons: 2n, total: '3.50', late: '2.00', least: '1.50', most: '2.00', net: '-1.50',
      doubled: '7.00', late_doubled: '4.00', worst: '1.50'});
    assert.deepEqual(column(out, 'refunds'), [2n, 1n, 0n, 0n]);
  });

  test('one row per detail', async () => {
    const refund = lines.details(refunds, {on: {line: lines.id}});
    const reason = refund.lookup(reasons, {on: {code: refund.reason}});
    const {out} = await collect(oneOutput(refund, {id: refund.id, why: reason.label}), some('lines', 'refunds', 'reasons'));
    assert.deepEqual(column(out, 'why'), ['damaged', 'late', 'damaged']);
  });

  test('a charge that applies per line can include a looked-up fee', async () => {
    const rate = priced();
    const charge = rate.price.plus(lines.quantity.times(rate.price));
    const cost = rsp.case(charge.lessThan('40'), '40', charge);
    const review = rsp.output('review', {oneRowPer: lines, columns: {cost}});
    assert.throws(() => review.cost.sum(), /perLine: true/);
    const total = rsp.output('total', {oneRowPer: [], columns: {cost: review.cost.sum({perLine: true})}});
    const result = await collect(rsp.recipe('charges', [review, total]), some('lines', 'prices'));
    assert.equal(result.total[0].cost, '130.00');
  });

  test('an unrelated detail relationship leaves the selected parents intact', async () => {
    const refund = lines.details(refunds, {on: {line: lines.id}});
    const review = rsp.output('review', {oneRowPer: refund, columns: {id: refund.id}});
    const byReason = reasons.details(refunds, {on: {reason: reasons.code}});
    const totals = rsp.output('totals', {oneRowPer: reasons, columns: {amount: byReason.amount.sum()}});
    const before = await collect(rsp.recipe('refunds', review), some('lines', 'refunds'));
    const after = await collect(rsp.recipe('refunds', [review, totals]), some('lines', 'refunds', 'reasons'));
    assert.deepEqual(after.review, before.review);
    assert.deepEqual(column(after.review, '_status'), ['matched', 'matched', 'matched']);
  });

  test('eligible and filter', async () => {
    const price = priced();
    const {out} = await collect(oneOutput(lines, {id: lines.id, price: price.price}, {
      eligible: lines.quantity.lessThan(5), filter: price.price.moreThan(1).and(rsp.status().equals('matched')),
    }), some('lines', 'prices'));
    assert.deepEqual(column(out, 'id'), ['1', '2']);
  });

  test('unique', async () => {
    const checked = rsp.source('lines', Line, {unique: {once_a_day: ['sku', 'sold']}});
    const {out} = await collect(oneOutput(checked, {id: checked.id}), {lines: `${files.lines}5,A,9,2026-01-10\n`});
    assert.deepEqual(out.filter(row => row._status === 'duplicate').map(row => row.id), ['1', '5']);
  });

  test('summary', async () => {
    const price = priced(), review = rsp.output('review', {oneRowPer: lines, columns: {
      sku: lines.sku, quantity: lines.quantity, price: price.price, cost: lines.quantity.times(price.price)}});
    const resolved = rsp.status(review).equals('matched'), quantity = review.quantity.sum();
    const bySku = rsp.output('by_sku', {oneRowPer: review.sku, filter: quantity.moreThan(1).and(review.sku.equals('none').not()), columns: {
      lines: rsp.count(review), unresolved: rsp.count(review, {where: resolved.not()}), quantity,
      over: review.cost.minus(20).max({where: resolved}), priced: rsp.count(review.price)}});
    const {by_sku: out} = await collect(rsp.recipe('summary', [review, bySku]), some('lines', 'prices'));
    assert.deepEqual(out.map(values), [{sku: 'A', lines: 2n, unresolved: 0n, quantity: '5', over: '17.50', priced: 2n},
      {sku: 'Z', lines: 1n, unresolved: 1n, quantity: '5', over: null, priced: 0n}]);
    assert.deepEqual(column(out, '_status'), ['matched', 'unresolved']);
    assert.deepEqual(column(out, '_reason'), [null, '1 of 1 row: lines_prices unmatched: no candidate with an equal key']);
  });

  test('summary calculates with totals', async () => {
    const price = priced(), cost = lines.quantity.times(price.price);
    const review = rsp.output('review', {oneRowPer: lines, columns: {
      sku: lines.sku, quantity: lines.quantity, cost, left: lines.quantity.minus(cost)}});
    const quantity = review.quantity.sum();
    const bySku = rsp.output('by_sku', {oneRowPer: review.sku, filter: quantity.plus(review.quantity.max()).moreThan(2), columns: {
      // The line without a price counts in the total of quantity, and not in the total of left.
      of_totals: quantity.minus(review.cost.sum()),
      of_lines: review.left.sum(),
      resolved: rsp.case(rsp.status().equals('matched'), review.sku, 'some lines did not'),
      with_where: quantity.minus(review.quantity.sum({where: rsp.status(review).equals('matched')})),
      kind: 'stock',
      rounded: review.cost.sum().times('0.25').round(1),
    }});
    const recipe = rsp.recipe('summary', [review, bySku]);
    assert.deepEqual(JSON.parse(recipe.toJson()).outputs[1].aggregates.map(a => a.name),
      ['of_lines', 'sum(quantity)', 'sum(cost)', 'sum(quantity where)', 'max(quantity)']);
    const {by_sku: [a, z]} = await collect(recipe, {...some('prices'), lines: files.lines + '5,A,7,2025-01-10\n'}); // before the first price
    assert.deepEqual(values(a), {sku: 'A', of_totals: '-45.50', of_lines: '-52.50', resolved: 'some lines did not', with_where: '7', kind: 'stock', rounded: '14.4'});
    assert.equal(a._status, 'unresolved');
    assert.deepEqual([z.of_totals, z.of_lines, z.with_where], [null, null, null]);
  });

  test('single', async () => {
    const place = refunds.lookup(reasons, {on: {code: refunds.reason}});
    const review = rsp.output('review', {oneRowPer: refunds, columns: {reason: refunds.reason, label: place.label, amount: refunds.amount}});
    const {summary} = await collect(rsp.recipe('labels', rsp.output('summary', {oneRowPer: [review.reason], columns: {
      label: review.label.single(), amount: review.amount.sum()}})), some('refunds', 'reasons'));
    assert.deepEqual(summary.map(row => [row.label, row.amount]), [['damaged', '5.50'], ['late', '2.00']]);
  });

  test('summary of a filtered output and of a summary', async () => {
    const cost = lines.quantity.times(priced().price);
    const review = rsp.output('review', {oneRowPer: lines, columns: {sku: lines.sku, quantity: lines.quantity, cost}, filter: cost.moreThan(1)});
    const bySku = rsp.output('by_sku', {oneRowPer: review.sku, columns: {lines: rsp.count(review), cost: review.cost.sum()}});
    const byLines = rsp.output('by_lines', {oneRowPer: bySku.lines, filter: bySku.cost.sum().moreThan(0), columns: {
      skus: rsp.count(bySku), cost: bySku.cost.sum(), each: rsp.count(bySku, {where: rsp.status(bySku).equals('matched')})}});
    // Listed in any order, the recipe makes each output after the one it reads.
    const recipe = rsp.recipe('stages', [byLines, bySku, review]);
    assert.deepEqual(JSON.parse(recipe.toJson()).outputs.map(({id, anchor}) => [id, anchor]),
      [['review', 'lines'], ['by_sku', 'review'], ['by_lines', 'by_sku']]);
    const out = await collect(recipe, some('lines', 'prices'));
    assert.deepEqual(out.by_sku.map(values), [{sku: 'A', lines: 2n, cost: '57.50'}]);
    assert.deepEqual(out.by_lines.map(values), [{lines: 2n, skus: 1n, cost: '57.50', each: 1n}]);
  });

  test('one row for everything', async () => {
    const review = rsp.output('review', {oneRowPer: lines, columns: {
      sku: lines.sku, quantity: lines.quantity, cost: lines.quantity.times(priced().price)}});
    const quantity = review.quantity.sum();
    const total = rsp.output('total', {oneRowPer: [], columns: {lines: rsp.count(review), quantity, left: quantity.times(-1).plus(100)}});
    const bySku = rsp.output('by_sku', {oneRowPer: review.sku, columns: {most: review.quantity.max()}});
    const skus = rsp.output('skus', {oneRowPer: [], columns: {skus: rsp.count(bySku), most: bySku.most.max()}});
    const out = await collect(rsp.recipe('totals', [review, total, bySku, skus]), some('lines', 'prices'));
    assert.deepEqual(out.total.map(values), [{lines: 4n, quantity: '11', left: '89'}]);
    assert.deepEqual(out.skus.map(values), [{skus: 3n, most: '5'}]);
  });

  test('summary of details', async () => {
    const refund = lines.details(refunds, {on: {line: lines.id}});
    const each = rsp.output('each', {oneRowPer: refund, columns: {
      why: refund.lookup(reasons, {on: {code: refund.reason}}).label, amount: refund.amount}});
    const byReason = rsp.output('by_reason', {oneRowPer: each.why, columns: {amount: each.amount.sum()}});
    const {by_reason: out} = await collect(rsp.recipe('refunds', [each, byReason]),
      {...some('lines', 'reasons'), refunds: files.refunds + 'r4,9,l,1.00\n'}); // of a line that does not exist
    assert.deepEqual(out.map(row => [row.why, row.amount, row._status]), [['damaged', '5.50', 'matched'], ['late', '3.00', 'unresolved']]);
  });

  test('nested arrays', async () => {
    const Item = rsp.record({order: rsp.text(), id: rsp.text(), amount: rsp.decimal()}, {identity: ['order', 'id']});
    const items = rsp.source('items', Item, {fields: {amount: '/cost'}, nested: [['/orders', {order: '/number'}], ['/items', {}]]});
    const {out} = await collect(oneOutput(items, {order: items.order, amount: items.amount}), {items: JSON.stringify({orders: [
      {number: 'o1', items: [{id: '1', cost: '2.50'}, {id: '2', cost: '3'}]}, {number: 'o2', items: [{id: '1', cost: '4'}]}]})});
    assert.deepEqual(out.map(row => [row.order, row.amount]), [['o1', '2.50'], ['o1', '3'], ['o2', '4']]);
  });

  test('a list of plain values', async () => {
    // tests/python_authoring.py makes the same recipe and expects the same hash.
    const Whole = rsp.record({number: rsp.text({path: ''})}, {identity: 'number'});
    const Named = rsp.record({number: rsp.text()}, {identity: 'number'});
    for (const [record, layout] of [[Whole, {array: ''}], [Named, {array: '', fields: {number: ''}}], [Named, {nested: [['', {number: ''}]]}]]) {
      const invoices = rsp.source('invoices', record, layout);
      const recipe = oneOutput(invoices, {number: invoices.number});
      assert.equal(recipe.hash, WHOLE_ELEMENTS);
      const {out} = await collect(recipe, {invoices: '["INV-1", "INV-2"]'});
      assert.deepEqual(out.map(row => [row.number, row._status]), [['INV-1', 'matched'], ['INV-2', 'matched']]);
    }
  });
});

const Store = rsp.record({id: rsp.text(), region: rsp.text(), size: rsp.integer({nullable: true})}, {identity: 'id'});
const StoreMonth = Store.with({month: rsp.month()});
const Goal = rsp.record({region: rsp.text(), month: rsp.text(), goal: rsp.decimal()}, {identity: ['region', 'month']});
const stores = rsp.source('stores', Store), goals = rsp.source('goals', Goal);
describe('populations', () => {
  const sales = rsp.source('sales', rsp.record({id: rsp.text(), store: rsp.text(), sold: rsp.date(), amount: rsp.decimal()}, {identity: 'id'}));
  const files = {
    stores: 'id,region,size\ns1,N,1\ns2,N,2\ns3,S,1\n',
    sales: 'id,store,sold,amount\n1,s1,2026-01-31,5.00\n2,s1,2026-02-01,6.00\n3,s2,2026-01-02,7.00\n',
    goals: 'region,month,goal\nN,2026-01,10.00\nN,2026-02,20.00\nS,2026-01,9.00\nS,2026-02,9.00\n',
  };
  test('months from a source bring it into the recipe', async () => {
    const calendar = rsp.population('store_months', StoreMonth, {each: stores, months: goals.month, where: stores.region.equals('N')});
    const sold = calendar.details(sales, {on: {store: calendar.id}, when: rsp.inMonth(sales.sold, calendar.month), complete: true});
    const {out} = await collect(oneOutput(calendar, {id: calendar.id, month: calendar.month, sales: sold.amount.sum(), doubled: sold.amount.times(2).sum()}), files);
    assert.deepEqual(out.map(row => [row.id, row.month, row.sales, row.doubled]),
      [['s1', '2026-01', '5.00', '10.00'], ['s1', '2026-02', '6.00', '12.00'], ['s2', '2026-01', '7.00', '14.00'], ['s2', '2026-02', '0', '0']]);
  });
  test('shares add up to what was shared', async () => {
    const calendar = rsp.population('store_months', StoreMonth, {each: stores, months: goals.month});
    const goal = calendar.lookup(goals, {on: {region: calendar.region, month: calendar.month}});
    const shares = rsp.output('shares', {oneRowPer: calendar, columns: {region: calendar.region, month: calendar.month, goal: goal.goal,
      share: rsp.allocate(goal.goal, {by: calendar.size, scale: 2, residual: 'largest_remainder'})}});
    const regions = rsp.output('regions', {oneRowPer: [shares.region, shares.month], columns: {
      goal: shares.goal.single(), share: shares.share.sum(), left: shares.goal.single().minus(shares.share.sum())}});
    const {regions: out} = await collect(rsp.recipe('shares', [shares, regions]), {stores: files.stores, goals: files.goals});
    assert.deepEqual(out.map(row => [row.region, row.month, row.goal, Number(row.left)]).sort(),
      [['N', '2026-01', '10.00', 0], ['N', '2026-02', '20.00', 0], ['S', '2026-01', '9.00', 0], ['S', '2026-02', '9.00', 0]]);
    // The goal is one number however many stores repeat it, and however it is named.
    for (const value of [shares.goal, shares.goal.plus(0), regions.goal, regions.goal.plus(0), regions.left])
      assert.throws(() => value.sum(), /sum at its original grain/);
    regions.share.sum();
  });
  test('allocate', async () => {
    const calendar = rsp.population('store_months', StoreMonth, {each: stores, months: ['2026-01']});
    const goal = calendar.lookup(goals, {on: {region: calendar.region, month: calendar.month}});
    const share = rsp.allocate(goal.goal, {by: calendar.size, scale: 2, residual: 'largest_remainder',
      among: calendar.id.equals('s3').not(), nullWeight: 'zero', unallocated: 'report'});
    const {out} = await collect(oneOutput(calendar, {id: calendar.id, share}, {filter: share.moreThan(1)}), {stores: files.stores, goals: files.goals});
    assert.deepEqual(out.map(row => [row.id, row.share]), [['s1', '3.33'], ['s2', '6.67']]);
  });
});

describe('stacks', () => {
  const carrierA = JSON.stringify([
    {carrier: 'A', invoice: '1', period: '2026-11', lines: [{line: '1', charge: '10.00'}, {line: '2', charge: '2.50'}]},
    {carrier: 'A', invoice: '2', period: '2026-12', lines: [{line: '1', charge: '4.00'}]},
  ]);
  // Invoice 1 line 1 has the same keys as carrier A's: both rows stay.
  const carrierB = 'carrier,invoice,period,line,charge\nB,1,2026-11,1,7.00\nB,7,2026-12,1,3.25\n';
  const {recipe} = require('../dist/examples/stacked_freight.js');

  test('one run over nested JSON and a flat CSV file', async () => {
    const out = await collect(recipe, {carrier_a: carrierA, carrier_b: carrierB});
    assert.deepEqual(out.lines.map(r => [r.carrier, r.invoice, r.line, r.charge]), [
      ['A', '1', '1', '10.00'], ['A', '1', '2', '2.50'], ['A', '2', '1', '4.00'], ['B', '1', '1', '7.00'], ['B', '7', '1', '3.25']]);
    const totals = out.by_carrier_period.map(r => [r.carrier, r.period, r.charge, r.lines]).sort();
    assert.deepEqual(totals.map(String), [['A', '2026-11', '12.50', 2], ['A', '2026-12', '4.00', 1],
      ['B', '2026-11', '7.00', 1], ['B', '2026-12', '3.25', 1]].map(String));
    assert.deepEqual(recipe.toDict ? recipe.toDict().outputs[2].stack : JSON.parse(recipe.toJson()).outputs[2].stack, ['b_lines']);
  });

  test('mistakes', () => {
    const items = rsp.source('items', Line);
    const first = rsp.output('first', {oneRowPer: items, columns: {id: items.id, sku: items.sku}});
    const other = rsp.output('other', {oneRowPer: items, columns: {id: items.id, quantity: items.quantity}});
    const same = rsp.output('same', {oneRowPer: items, columns: {id: items.id, sku: items.quantity}});
    assert.throws(() => rsp.stack('all', [first]), /a list of two or more outputs/);
    assert.throws(() => rsp.stack('all', first), /a list of two or more outputs/);
    assert.throws(() => rsp.stack('all', [first, other]), /only one of them has quantity, sku/);
    assert.throws(() => rsp.stack('all', [first, same, same]), /same is listed twice/);
    assert.throws(() => rsp.recipe('all', [first, same, rsp.stack('all', [first, same])]), /stacked columns have one type/);
    const second = rsp.output('second', {oneRowPer: items, columns: {id: items.id, sku: items.sku}});
    assert.throws(() => rsp.recipe('r', [rsp.stack('all', [first, second])]),
      /all summarises the rows of first, which the recipe does not make/);
  });
});

describe('a mistake the compiler cannot see fails on the line that holds it', () => {
  const price = priced(), refund = lines.details(refunds, {on: {line: lines.id}}), other = rsp.source('others', Line);
  const review = rsp.output('review', {oneRowPer: lines, columns: {sku: lines.sku, quantity: lines.quantity, price: price.price}});
  const bySku = rsp.output('by_sku', {oneRowPer: review.sku, columns: {lines: rsp.count(review)}});
  const summary = (columns, options = {}) => rsp.output('x', {oneRowPer: review.sku, columns, ...options});
  const fails = (message, mistake) => test(message, () => assert.throws(mistake, error => {
    assert.ok(error instanceof TypeError, String(error));
    assert.ok(error.message.includes(message), `${error.message}\nshould include\n${message}`);
    return true;
  }));
  // Names, which only JavaScript callers get this far with.
  fails('lines has no field "quantty"; did you mean "quantity"?', () => lines.quantty);
  fails('output review has no column "skuu"; did you mean "sku"?', () => review.skuu);
  fails('prices has no field "skuu"; did you mean "sku"?', () => lines.lookup(prices, {on: {skuu: lines.sku}}));
  fails('the record has no field "qty"', () => rsp.source('x', Line, {fields: {qty: '/q'}}));
  fails('the record has no field "idd"', () => rsp.record({id: rsp.text()}, {identity: 'idd'}));
  fails('rename the field', () => rsp.record({lookup: rsp.text()}, {identity: 'lookup'}));
  // Expressions.
  fails('lines.quantity is decimal, but lines.sku is text', () => lines.quantity.times(lines.sku));
  fails('lines.sku is text, not a number', () => lines.sku.plus(1));
  fails('.toDecimal()', () => lines.quantity.times(lines.id.toInteger()));
  fails("write it as text, such as '1.1'", () => lines.quantity.times(1.1));
  fails('is not a decimal, such as', () => lines.quantity.times('1,1'));
  fails("is not a date, such as '2026-01-31'", () => lines.sold.equals('31/01/2026'));
  fails('lines.sku is text, and 5 is not text', () => lines.sku.equals(5));
  fails('lines.sku.isNull()', () => lines.sku.equals(null));
  fails('and lines.sku is not one', () => lines.quantity.moreThan(1).and(lines.sku));
  fails('calculate with its methods', () => lines.quantity > 1);
  fails('lines.sku is text, not a number', () => lines.sku.negate());
  fails('cannot write lines.sku.abs()', () => lines.sku.abs());
  fails('takes a list of at least one value', () => lines.sku.isIn([]));
  fails('takes a list of at least one value', () => lines.sku.isIn('A'));
  fails('lines.sku is text, and 1 is not text', () => lines.sku.isIn(['A', 1]));
  fails('only a decimal is rounded', () => lines.sku.round(2));
  fails('such as .plus(), .divide()', () => lines.quantity / 2);
  fails('lines.sku is text, not a number', () => lines.sku.divide(2, {scale: 2}));
  fails('from 0 to 38, not undefined', () => lines.quantity.divide(2));
  fails('from 0 to 38, not 39', () => lines.quantity.divide(2, {scale: 39}));
  fails('from 0 to 38, not 2.5', () => lines.quantity.round(2.5));
  fails('no rounding half_up', () => lines.quantity.divide(2, {scale: 2, rounding: 'half_up'}));
  fails("onZero is 'error' or 'null'", () => lines.quantity.divide(2, {scale: 2, onZero: 0}));
  fails('the number 0.5 is not exact', () => lines.quantity.divide(0.5, {scale: 2}));
  fails('convert the integer with .toDecimal()', () => lines.quantity.divide(lines.id.toInteger(), {scale: 2}));
  fails('cannot write lines.quantity.trim(): lines.quantity is decimal, not text; convert it with .toText()', () => lines.quantity.trim());
  fails('start is a whole number, not 1.5', () => lines.sku.slice(1.5));
  fails('index is a whole number, not undefined', () => lines.sku.part('-'));
  fails('separator is text written in the recipe', () => lines.sku.part(lines.id, 0));
  fails('old needs at least one character', () => lines.sku.replace('', 'x'));
  fails('cannot write lines.sku.addDays(): lines.sku is text, not a date; convert text with .toDate()', () => lines.sku.addDays(1));
  fails('cannot write lines.sku.daysSince(): lines.sku is text, not a date', () => lines.sku.daysSince(lines.sold));
  fails('lines.sku is text', () => lines.sold.daysSince(lines.sku));
  fails('days is a whole number, not 1.5', () => lines.sold.addDays(1.5));
  fails('days is a whole number, and lines.quantity is decimal; convert it with .toInteger()', () => lines.sold.addDays(lines.quantity));
  fails('use .addDays(), .addMonths() or .daysSince()', () => lines.sold.minus(lines.sold));
  fails('fill is one character, not "00"', () => lines.sku.padStart(4, '00'));
  fails('from 1 to 1000, not 0', () => lines.sku.padEnd(0, '0'));
  fails('lines.quantity is decimal; convert it with .toText()', () => rsp.joinText([lines.sku, lines.quantity]));
  fails('joinText() takes a list of at least one value', () => rsp.joinText([]));
  fails('lines.sku is text, and 1 is not text', () => rsp.case(lines.sku.equals('A'), lines.sku, 1));
  fails('not a number to sum', () => refund.reason.sum());
  // Rows.
  fails('the other of each others row; match them with .lookup(), and read others.quantity from the rows', () => lines.quantity.plus(other.quantity));
  fails('total refunds.amount first, such as refunds.amount.sum()', () => lines.quantity.plus(refund.amount));
  fails('total them with .sum()', () => oneOutput(lines, {x: refund.amount}));
  fails('this output has one row per lines row', () => oneOutput(lines, {x: other.quantity}));
  fails('nothing to total', () => lines.quantity.sum());
  const reason = refund.lookup(reasons, {on: {code: refund.reason}});
  fails('reads a lookup or another total; make an output with oneRowPer the refunds source', () => rsp.coalesce(reason.label, refund.reason).max());
  fails('label.equals("late") reads a lookup or another total', () => refund.amount.sum({where: reason.label.equals('late')}));
  fails('where reads lines.sku', () => refund.amount.sum({where: lines.sku.equals('A')}));
  fails('count() takes', () => rsp.count(lines));
  fails('pass the rows it was looked up from', () => oneOutput(price, {}));
  fails('make one row per refunds source row and lookup() lines', () => oneOutput(refund, {sku: lines.sku}));
  fails('oneRowPer takes rows, not a record', () => oneOutput(Line, {}));
  fails('oneRowPer takes rows that source() returned', () => oneOutput('lines', {}));
  fails('lookup() takes rows, not a record', () => lines.lookup(Price, {on: {sku: lines.sku}}));
  fails('sku is a field of a record', () => oneOutput(lines, {sku: Line.fields.sku}));
  fails('eligible is decided before any lookup', () => oneOutput(lines, {}, {eligible: price.price.moreThan(1)}));
  // Relationships.
  fails('prices.sku is text, but lines.quantity is decimal', () => lines.lookup(prices, {on: {sku: lines.quantity}}));
  fails('on.sku: rows match on fields, and A is not one', () => lines.lookup(prices, {on: {sku: 'A'}}));
  fails('reads none', () => lines.lookup(prices, {on: {sku: rsp.constant('text', 'A')}}));
  fails("validOn(): calculate the value from fields of lines", () => lines.lookup(prices, {on: {sku: lines.sku},
    when: rsp.validOn(rsp.coalesce(price.start, lines.sold).addDays(1), prices.start, prices.end)}));
  fails('on.prices.sku.trim(): prices.sku is not a value of lines rows', () => lines.lookup(prices, {on: [[prices.sku.trim(), prices.sku]]}));
  fails('lines.sku.trim() is not a value of prices rows', () => lines.lookup(prices, {on: [[lines.sku.trim(), lines.sku]]}));
  fails('is not a value of lines_prices rows', () => price.lookup(reasons, {on: {code: lines.sku.trim()}}));
  fails("calculated from one row's fields, and refunds.amount.sum().toText() reads more", () => lines.lookup(prices, {on: {sku: refund.amount.sum().toText()}}));
  fails('and lines.sku is not a pair', () => lines.lookup(prices, {on: [lines.sku]}));
  fails('on must say which', () => lines.lookup(prices, {on: {}}));
  fails('must be a field of prices itself', () => lines.lookup(prices, {on: {sku: lines.sku}, when: rsp.validOn(lines.sold, price.start, price.end)}));
  fails('pass what source() returned', () => lines.lookup(price, {on: {sku: lines.sku}}));
  fails('complete applies to the rows of a population', () => lines.details(refunds, {on: {line: lines.id}, complete: true}));
  fails('two different relationships are called "lines_prices"',
    () => oneOutput(lines, {dated: price.price, undated: lines.lookup(prices, {on: {sku: lines.sku}}).price}));
  fails('two different sources are called "lines"',
    () => rsp.recipe('x', [review, rsp.output('y', {oneRowPer: rsp.source('lines', Line), columns: {a: 'b'}})]));
  // Summaries.
  fails('q: review.quantity has many values for each row; total it', () => summary({q: review.quantity}));
  fails('x totals nothing', () => summary({q: 'none'}));
  fails('perLine: true', () => review.price.sum());
  fails('review.price.plus(review.quantity) comes from a lookup', () => review.price.plus(review.quantity).sum());
  fails('status is read by where and filter', () => rsp.status(review).max());
  fails('x totals nothing; give it a column such as count(by_sku)', () => rsp.output('x', {oneRowPer: bySku.sku, columns: {}}));
  fails('x totals nothing; give it a column such as count(lines)', () => rsp.output('x', {oneRowPer: [], columns: {n: 1}}));
  fails('has many values', () => rsp.output('x', {oneRowPer: [], columns: {n: review.sku}}));
  fails('is not read from review', () => rsp.output('x', {oneRowPer: [], columns: {n: rsp.count(review), m: rsp.count(bySku)}}));
  fails('or columns of one earlier output', () => rsp.output('x', {oneRowPer: [], columns: {sku: lines.sku}}));
  const again = rsp.output('x', {oneRowPer: bySku.sku, columns: {skus: rsp.count(bySku)}});
  const last = rsp.output('last', {oneRowPer: again.skus, columns: {n: rsp.count(again)}});
  fails("last summarises the rows of x, which the recipe does not make; write recipe('all', [review, by_sku, x, last])",
    () => rsp.recipe('all', [review, last]));
  fails('x summarises another output called "by_sku" than this recipe has',
    () => rsp.recipe('all', [rsp.output('by_sku', {oneRowPer: review.sku, columns: {n: rsp.count(review)}}), again]));
  fails('sku is already a column', () => summary({sku: rsp.count(review)}));
  fails('has many values', () => summary({n: rsp.count(review)}, {filter: review.quantity.moreThan(1)}));
  fails('only filter can read it', () => oneOutput(lines, {s: rsp.status()}));
  // Populations.
  const calendar = rsp.population('p', StoreMonth, {each: stores, months: ['2026-01']});
  const goal = calendar.lookup(goals, {on: {region: calendar.region, month: calendar.month}});
  fails('Customer.with({month: month()})', () => rsp.population('p', Store, {each: stores, months: ['2026-01']}));
  fails('an allocation is a column by itself',
    () => oneOutput(calendar, {x: rsp.coalesce(rsp.allocate(goal.goal, {by: calendar.size, scale: 2, residual: 'report'}), 0)}));
  fails('give the condition as population({where})', () => oneOutput(calendar, {x: calendar.id}, {eligible: calendar.region.equals('N')}));
  fails('read through one lookup', () => rsp.allocate(calendar.size, {by: calendar.size, scale: 2, residual: 'report'}));
});

test('lookups that each read two fields of the one before build in linear time', () => {
  const length = 28, Link = rsp.record({a: rsp.text(), b: rsp.text()}, {identity: 'a'});
  const sources = Array.from({length: length + 1}, (_, i) => rsp.source(`s${i}`, Link)), rows = sources[0];
  const chain = () => {
    let last = rows.lookup(sources[1], {on: {a: rows.a}, name: 'r1'});
    for (let i = 2; i <= length; i++) last = rows.lookup(sources[i], {on: {a: last.a, b: last.b}, name: `r${i}`});
    return last;
  };
  const builds = columns => {
    // Processor time, which does not count waiting for a busy machine.
    const start = process.cpuUsage(), recipe = oneOutput(rows, columns), took = process.cpuUsage(start).user / 1000;
    assert.ok(took < 1000, `took ${took} ms`);
    assert.deepEqual(JSON.parse(recipe.toJson()).relationships.map(found => found.id).sort(),
      Array.from({length}, (_, i) => `r${i + 1}`).sort());
  };
  builds({v: chain().a});
  // Two equal chains built separately are compared with each other.
  builds({v: chain().a, w: chain().b});
});

describe('fields named as what every object inherits', () => {
  for (const name of ['constructor', 'toString', 'valueOf', 'hasOwnProperty']) {
    test(`${name} is read as any other field`, async () => {
      const cars = rsp.source('cars', rsp.record({id: rsp.text(), [name]: rsp.text()}, {identity: 'id'}));
      const makers = rsp.source('makers', rsp.record({[name]: rsp.text(), country: rsp.text()}, {identity: name}));
      const maker = cars.lookup(makers, {on: {[name]: cars[name]}});
      const review = rsp.output('review', {oneRowPer: cars, columns: {id: cars.id, [name]: cars[name], country: maker.country}});
      const byMaker = rsp.output('by_maker', {oneRowPer: review[name], columns: {cars: rsp.count(review)}});
      const recipe = rsp.recipe('cars', [review, byMaker]);
      assert.equal(JSON.parse(recipe.toJson()).sources[0].projection.fields[name].path, name);
      const out = await collect(recipe, {cars: `id,${name}\n1,Lotus\n2,Lotus\n`, makers: `${name},country\nLotus,UK\n`});
      assert.deepEqual(out.review.map(row => [row[name], row.country]), [['Lotus', 'UK'], ['Lotus', 'UK']]);
      assert.deepEqual(out.by_maker.map(row => [row[name], row.cars]), [['Lotus', 2n]]);
      // The rows and the output still print, as in an error message.
      assert.equal(`${cars} ${review}`, `<rows of cars: id, ${name}> <output review: id, ${name}, country>`);
    });
    test(`${name} is missing where it was not declared`, () => {
      const output = rsp.output('review', {oneRowPer: lines, columns: {id: lines.id}});
      assert.throws(() => lines[name], {name: 'TypeError', message: `lines has no field "${name}"; it has id, sku, quantity, sold`});
      assert.throws(() => output[name], {name: 'TypeError', message: `output review has no column "${name}"; it has id`});
    });
  }
  test('__proto__ is kept as a field and a column', () => {
    const cars = rsp.source('cars', rsp.record({id: rsp.text(), ['__proto__']: rsp.text()}, {identity: 'id'}));
    assert.equal(util.inspect(cars['__proto__']), 'cars.__proto__');
    const review = rsp.output('review', {oneRowPer: cars, columns: {id: cars.id, ['__proto__']: cars.id}});
    assert.equal(util.inspect(review['__proto__']), 'review.__proto__');
    assert.throws(() => lines['__proto__'], {name: 'TypeError', message: /^lines has no field "__proto__"/});
  });
  test('rows where a value belongs are named by the error', () => {
    assert.throws(() => lines.quantity.plus(lines), /lines\.quantity is decimal, and <rows of lines: id, sku, quantity, sold> is not a decimal/);
    assert.throws(() => rsp.output('x', {oneRowPer: lines, columns: {}, filter: lines}), /and <rows of lines: .*> is not one/);
  });
});
test('values, rows and outputs print as they were written', async () => {
  assert.equal(util.inspect(lines.quantity.times(priced().price).round(2)), 'lines.quantity.times(lines_prices.price).round(2)');
  assert.equal(util.inspect(lines), '<rows of lines: id, sku, quantity, sold>');
  assert.equal(await lines, lines); // rows are not mistaken for a promise
});
