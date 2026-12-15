/** Each line is a mistake the compiler must catch. `npm run typecheck` fails if it stops being one. */
import * as rsp from '@iresiphi/node';
const Line = rsp.record({sku: rsp.text(), quantity: rsp.decimal(), count: rsp.integer(), sold: rsp.date()}, {identity: 'sku'});
const Price = rsp.record({sku: rsp.text(), price: rsp.decimal(), start: rsp.date(), end: rsp.date()}, {identity: 'sku'});
const line = rsp.source('lines', Line), prices = rsp.source('prices', Price);
const price = line.lookup(prices, {on: {sku: line.sku}});
const review = rsp.output('review', {oneRowPer: line, columns: {sku: line.sku, quantity: line.quantity, unit: 'kg', one: 1}});

// Correct, so that an error below is the mistake and not the setup.
line.quantity.times(price.price).times(2).times('1.1');
review.unit.equals('kg'); line.sku.trim().padStart(4, '0').equals('A'); rsp.joinText([line.sku, 'x'], '-').part('-', 0); review.one.plus(1);
const bySku = rsp.output('by_sku', {oneRowPer: [review.sku, review.unit], columns: {quantity: review.quantity.sum()}});
bySku.sku.equals('A'); rsp.output('by_unit', {oneRowPer: bySku.unit, columns: {quantity: bySku.quantity.max()}}).unit.equals('kg');
const size: rsp.Expr<'text'> = rsp.case(line.quantity.moreThan(1), 'large', 'small');
const either: rsp.Expr<'decimal'> = rsp.case(line.quantity.moreThan(1), line.quantity, 0);
function review2(rows: rsp.RowOf<typeof Line>): rsp.Expr<'decimal'> { return rows.quantity; }
void size; void either; review2(line);
new rsp.Recipe({format_version: '0.1', name: 'x', sources: [], outputs: []});

// @ts-expect-error misspelled field
line.quantty;
// @ts-expect-error not a column of the summary
bySku.one;
// @ts-expect-error misspelled target field
line.lookup(prices, {on: {skuu: line.sku}});
// @ts-expect-error text matched with a decimal
line.lookup(prices, {on: {sku: line.quantity}});
// @ts-expect-error a calculated key of text matched with a decimal
line.lookup(prices, {on: [[prices.sku.trim(), line.quantity]]});
// @ts-expect-error misspelled target field in a pair
line.lookup(prices, {on: [['skuu', line.sku.trim()]]});
// @ts-expect-error a key without the value it must equal
line.lookup(prices, {on: [[prices.sku]]});
// @ts-expect-error a record is not rows
line.lookup(Price, {on: {sku: line.sku}});
// @ts-expect-error a range of dates
rsp.inRange(line.quantity, prices.start, prices.end);
// @ts-expect-error decimal times text
line.quantity.times(line.sku);
// @ts-expect-error decimal times integer
line.quantity.times(line.count);
// @ts-expect-error text has no sum
line.sku.sum();
// @ts-expect-error text is not rounded
line.sku.round(2);
// @ts-expect-error a decimal is not text
line.quantity.trim();
// @ts-expect-error text joined with a decimal
rsp.joinText([line.sku, line.quantity]);
// @ts-expect-error a division says how many decimal places it keeps
line.quantity.divide(2);
// @ts-expect-error text has no quotient
line.sku.divide(2, {scale: 2});
// @ts-expect-error a condition needs two conditions
line.quantity.moreThan(1).and(line.quantity);
// @ts-expect-error text compared with a number
line.sku.equals(5);
// @ts-expect-error branches of different types
rsp.case(line.sku.equals('a'), line.sku, 1);
// @ts-expect-error branches of different types
rsp.case(line.sku.equals('a'), 'b', 1);
// @ts-expect-error JavaScript operators do not work on values
line.quantity * 2;
// @ts-expect-error JavaScript operators do not work on values
line.quantity > 1;
// @ts-expect-error JavaScript operators do not work on values
line.sku === 'A';
// @ts-expect-error identity names no field
rsp.record({sku: rsp.text()}, {identity: 'skuu'});
// @ts-expect-error rows use that name themselves
rsp.record({lookup: rsp.text()}, {identity: 'lookup'});
// @ts-expect-error layout names no field
rsp.source('x', Line, {fields: {qty: '/q'}});
// @ts-expect-error check names no field
rsp.source('x', Line, {unique: {once: ['qty']}});
// @ts-expect-error misspelled output column
review.skuu;
// @ts-expect-error a record is not rows
rsp.output('x', {oneRowPer: Line, columns: {}});
// @ts-expect-error a field of a record is not a value
rsp.output('x', {oneRowPer: line, columns: {sku: Line.fields.sku}});
// @ts-expect-error a source is not an output
rsp.status(line);
// @ts-expect-error a misspelled document
new rsp.Recipe({nmae: 'x', sorces: [], outputs: 7});
// @ts-expect-error a function the format does not have
new rsp.Recipe({format_version: '0.1', name: 'x', sources: [], outputs: [{id: 'o', anchor: 's', columns: [{name: 'a', expr: {op: 'average'}}]}]});
// @ts-expect-error columns have names
rsp.output('x', {oneRowPer: line, columns: [line.sku]});
// @ts-expect-error an output is not rows
rsp.output('x', {oneRowPer: review, columns: {}});
// @ts-expect-error keys are matched by field, not listed by name
line.lookup(prices, {on: 'sku'});
// @ts-expect-error a comparison is not a key
line.lookup(prices, {on: line.sku.equals(prices.sku)});
// @ts-expect-error text has no sign
line.sku.abs();
// @ts-expect-error a list of text
line.sku.isIn([1]);
// @ts-expect-error a list, not one value
line.sku.isIn('A');
// @ts-expect-error text has no average
line.sku.average({scale: 2});
// @ts-expect-error an average says how many decimal places it keeps
line.quantity.average();
// @ts-expect-error a distinct count takes rows to count, not a number of places
line.sku.countDistinct({scale: 2});
// @ts-expect-error text is not a date
line.sku.addDays(1);
// @ts-expect-error a decimal is not a number of days
line.sold.addDays(line.quantity);
// @ts-expect-error days are counted between dates
line.sold.daysSince(line.sku);
