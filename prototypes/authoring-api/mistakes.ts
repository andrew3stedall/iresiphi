/** Each line is a mistake the editor must catch; tsc fails if it stops being one. */
import * as rsp from './authoring.ts';
const Line = rsp.record({ sku: rsp.text(), quantity: rsp.decimal() }, { identity: 'sku' });
const Price = rsp.record({ sku: rsp.text(), price: rsp.decimal() }, { identity: 'sku' });
const line = rsp.source('lines', Line), prices = rsp.source('prices', Price);
const price = line.lookup(prices, { on: { sku: line.sku } });
line.quantity.times(price.price).times(2).times('1.1');  // fine
// @ts-expect-error misspelled field
line.quantty;
// @ts-expect-error misspelled target field
line.lookup(prices, { on: { skuu: line.sku } });
// @ts-expect-error text matched with a decimal
line.lookup(prices, { on: { sku: line.quantity } });
// @ts-expect-error decimal times text
line.quantity.times(line.sku);
// @ts-expect-error identity names no field
rsp.record({ sku: rsp.text() }, { identity: 'skuu' });
// @ts-expect-error layout names no field
rsp.source('x', Line, { fields: { qty: '/q' } });
// @ts-expect-error text has no total
line.sku.sum();
// @ts-expect-error a condition needs two conditions
line.quantity.moreThan(1).and(line.quantity);
// @ts-expect-error misspelled output column
rsp.output('review', { oneRowPer: line, columns: { sku: line.sku } }).skuu;
