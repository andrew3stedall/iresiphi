/** examples/nested_invoices.iresiphi: three grains read from one nested invoice file. */
import * as rsp from '@iresiphi/node';

const Invoice = rsp.record({
  invoice_id: rsp.text({ path: '/header/invoice_id' }),
  invoice_date: rsp.date({ path: '/header/invoice_date' }),
  invoice_total: rsp.decimal({ path: '/header/invoice_total' }),
}, { identity: 'invoice_id' });

const StoreGroup = rsp.record({
  invoice_id: rsp.text(),
  product_id: rsp.text(),
  store_id: rsp.text(),
  store_total: rsp.decimal(),
}, { identity: ['invoice_id', 'product_id', 'store_id'] });

const SalesLine = rsp.record({
  line_id: rsp.text(),
  invoice_id: rsp.text(),
  store_id: rsp.text(),
  product_id: rsp.text(),
  invoice_date: rsp.date(),
  quantity: rsp.decimal(),
  line_total: rsp.decimal(),
}, { identity: 'line_id' });

const StoreState = rsp.record({ store_id: rsp.text(), state: rsp.text() }, { identity: 'store_id' });

const Product = rsp.record({
  product_id: rsp.text(),
  product_name: rsp.text(),
  category: rsp.text(),
}, { identity: 'product_id' });

const Rate = rsp.record({
  rate_id: rsp.text(),
  state: rsp.text(),
  product_id: rsp.text(),
  unit_rate: rsp.decimal(),
  valid_from: rsp.date(),
  valid_to: rsp.date(),
}, { identity: 'rate_id' });

const invoices = rsp.source('invoices', Invoice, { array: '' });
const storeGroups = rsp.source('store_groups', StoreGroup, { nested: [
  ['', { invoice_id: '/header/invoice_id' }],
  ['/products', { product_id: '/product_id' }],
  ['/store_totals', {}],
] });
const salesLines = rsp.source('sales_lines', SalesLine, { nested: [
  ['', { invoice_id: '/header/invoice_id', invoice_date: '/header/invoice_date' }],
  ['/products', { product_id: '/product_id' }],
  ['/store_totals', { store_id: '/store_id' }],
  ['/sales', {}],
] });
const storeStates = rsp.source('store_states', StoreState, { array: '' });
const products = rsp.source('products', Product, { array: '' });
const rateCard = rsp.source('rate_card', Rate, { array: '' });

function lineReview() {
  const line = salesLines;
  const store = line.lookup(storeStates, { name: 'line_store', on: { store_id: line.store_id } });
  const product = line.lookup(products, { name: 'line_product', on: { product_id: line.product_id } });
  const rate = line.lookup(rateCard, {
    name: 'line_rate',
    on: { state: store.state, product_id: line.product_id },
    when: rsp.validOn(line.invoice_date, rateCard.valid_from, rateCard.valid_to),
  });
  const expected = line.quantity.times(rate.unit_rate).round(2);
  return rsp.output('line_review', {
    oneRowPer: line,
    columns: {
      line_id: line.line_id,
      invoice_id: line.invoice_id,
      invoice_date: line.invoice_date,
      store_id: line.store_id,
      product_id: line.product_id,
      quantity: line.quantity,
      line_total: line.line_total,
      state: store.state,
      product_name: product.product_name,
      unit_rate: rate.unit_rate,
      expected_total: expected,
      variance: line.line_total.minus(expected),
    },
  });
}

function invoiceReview() {
  const lines = invoices.details(salesLines, { name: 'invoice_lines', on: { invoice_id: invoices.invoice_id } });
  const lineSum = rsp.coalesce(lines.line_total.sum(), 0);
  return rsp.output('invoice_review', {
    oneRowPer: invoices,
    columns: {
      invoice_id: invoices.invoice_id,
      invoice_total: invoices.invoice_total,
      line_sum: lineSum,
      line_count: rsp.count(lines),
      header_variance: invoices.invoice_total.minus(lineSum),
    },
  });
}

function storeReview() {
  const group = storeGroups;
  const lines = group.details(salesLines, {
    name: 'store_lines',
    on: { invoice_id: group.invoice_id, product_id: group.product_id, store_id: group.store_id },
  });
  const lineSum = rsp.coalesce(lines.line_total.sum(), 0);
  return rsp.output('store_review', {
    oneRowPer: group,
    columns: {
      invoice_id: group.invoice_id,
      product_id: group.product_id,
      store_id: group.store_id,
      store_total: group.store_total,
      line_sum: lineSum,
      line_count: rsp.count(lines),
      store_variance: group.store_total.minus(lineSum),
    },
  });
}

export const recipe = rsp.recipe('Store invoice line and rate reconciliation', [lineReview(), invoiceReview(), storeReview()]);
