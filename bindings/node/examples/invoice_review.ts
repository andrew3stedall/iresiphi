/** Invoice reconciliation: check what two suppliers billed against their contracted rates. */
import * as rsp from '@iresiphi/node';

const InvoiceLine = rsp.record({
  supplier: rsp.text(),
  date: rsp.date(),
  currency: rsp.text(),
  invoice: rsp.text(),
  id: rsp.text(),
  raw: rsp.text(),
  quantity: rsp.decimal(),
  billed: rsp.decimal(),
}, { identity: ['supplier', 'invoice', 'id'] });

const ItemMapping = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  raw: rsp.text(),
  item: rsp.text(),
}, { identity: 'id' });

const Rate = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  item: rsp.text(),
  rate: rsp.decimal(),
  start: rsp.date(),
  end: rsp.date({ nullable: true }),
}, { identity: 'id' });

const Enrichment = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  amount: rsp.decimal(),
}, { identity: ['supplier', 'id'] });

const Component = rsp.record({
  id: rsp.text(),
  supplier: rsp.text(),
  invoice: rsp.text(),
  line: rsp.text(),
  amount: rsp.decimal(),
}, { identity: 'id' });

// Two suppliers send the same record in different layouts.
export const supplierA = rsp.source('a', InvoiceLine, {
  array: '/lines',
  header: { supplier: '/supplier', date: '/date', currency: '/currency' },
  fields: { raw: '/item' }, // the rest are stored under their own names
});
const supplierB = rsp.source('b', InvoiceLine, {
  array: '/details',
  header: { supplier: '/vendor', date: '/issued', currency: '/currency' },
  fields: { id: '/position', raw: '/description', quantity: '/units', billed: '/charge' },
});
const mappings = rsp.source('mapping', ItemMapping);
const rates = rsp.source('rates', Rate);
const enrichments = rsp.source('enrichment', Enrichment);
const components = rsp.source('components', Component);

/** Compare what a supplier billed with the rate in effect on the invoice date. */
export function review(name: string, line: rsp.RowOf<typeof InvoiceLine>) {
  const mapping = line.lookup(mappings, { on: { supplier: line.supplier, raw: line.raw } });
  const rate = line.lookup(rates, {
    on: { supplier: line.supplier, item: mapping.item },
    when: rsp.validOn(line.date, rates.start, rates.end),
  });
  const enrichment = line.lookup(enrichments, { on: { supplier: line.supplier, id: line.id } });
  const parts = line.details(components, { on: { supplier: line.supplier, invoice: line.invoice, line: line.id } });

  const expected = line.quantity.times(rate.rate).round(2);

  return rsp.output(name, {
    oneRowPer: line,
    columns: {
      supplier: line.supplier,
      invoice: line.invoice,
      id: line.id,
      currency: line.currency,
      billed: line.billed,
      enriched: enrichment.amount,
      expected,
      variance: line.billed.minus(expected),
    },
    include: parts, // no column reads the components, but the evidence lists them
  });
}

export const recipe = rsp.recipe('Invoice reconciliation', [
  review('a_review', supplierA),
  review('b_review', supplierB),
]);
