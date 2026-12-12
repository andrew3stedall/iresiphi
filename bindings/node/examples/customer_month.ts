/** examples/customer_month.iresiphi: sales and a share of the regional target, per customer and month. */
import * as rsp from '@iresiphi/node';

const Customer = rsp.record({
  CustNo: rsp.text(),
  SalesArea: rsp.text(),
  Share: rsp.integer(),
}, { identity: 'CustNo' });

const CustomerMonth = Customer.with({ month: rsp.month() });

const Transaction = rsp.record({
  receipt_id: rsp.text(),
  buyer_ref: rsp.text(),
  booked_at: rsp.date({ nullable: true }),
  gross: rsp.decimal(),
}, { identity: 'receipt_id' });

const Target = rsp.record({
  Territory: rsp.text(),
  Period: rsp.text(),
  Goal: rsp.decimal({ nullable: true }),
}, { identity: ['Territory', 'Period'] });

const customers = rsp.source('customers', Customer);
const transactions = rsp.source('transactions', Transaction);
const targets = rsp.source('targets', Target);

// A customer with no sales in a month still gets a row for it.
const customerMonth = rsp.population('customer_month', CustomerMonth, { each: customers, months: ['2026-01', '2026-02'] });

const sales = customerMonth.details(transactions, {
  name: 'sales',
  on: { buyer_ref: customerMonth.CustNo },
  when: rsp.inMonth(transactions.booked_at, customerMonth.month),
  complete: true,
});
const target = customerMonth.lookup(targets, {
  name: 'region_target',
  on: { Territory: customerMonth.SalesArea, Period: customerMonth.month },
});

export const recipe = rsp.recipe('customer month targets', [
  rsp.output('customer_targets', {
    oneRowPer: customerMonth,
    columns: {
      CustNo: customerMonth.CustNo,
      month: customerMonth.month,
      sales: sales.gross.sum(),
      transactions: rsp.count(sales),
      target_context: target.Goal,
      allocated_target: rsp.allocate(target.Goal, { by: customerMonth.Share, scale: 2, residual: 'largest_remainder' }),
    },
  }),
]);
