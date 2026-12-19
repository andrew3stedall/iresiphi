/**
 * Freight from two carriers that send different layouts, reviewed and totalled as one.
 *
 * Carrier A sends nested JSON: invoices, each with its lines. Carrier B sends one flat CSV
 * row per line. Each has an output with the same columns, and `stack` makes them one
 * table, so a single summary totals every carrier by period. Nothing is prepared first.
 */
import * as rsp from '@iresiphi/node';

const Line = rsp.record({
  carrier: rsp.text(),
  invoice: rsp.text(),
  period: rsp.text(),
  line: rsp.text(),
  charge: rsp.decimal(),
}, { identity: ['invoice', 'line'] });

const carrierA = rsp.source('carrier_a', Line, { nested: [
  ['', { carrier: '/carrier', invoice: '/invoice', period: '/period' }],
  ['/lines', {}],
] });
const carrierB = rsp.source('carrier_b', Line);

const linesOf = (source: typeof carrierA, id: string) => rsp.output(id, {
  oneRowPer: source,
  columns: {
    carrier: source.carrier,
    invoice: source.invoice,
    period: source.period,
    line: source.line,
    charge: source.charge,
  },
});

const aLines = linesOf(carrierA, 'a_lines');
const bLines = linesOf(carrierB, 'b_lines');
const lines = rsp.stack('lines', [aLines, bLines]);
const byCarrierPeriod = rsp.output('by_carrier_period', {
  oneRowPer: [lines.carrier, lines.period],
  columns: { charge: lines.charge.sum(), lines: rsp.count(lines) },
});

export const recipe = rsp.recipe('Freight from two layouts', [aLines, bLines, lines, byCarrierPeriod]);
