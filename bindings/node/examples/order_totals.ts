/** Orders whose items do not come to the total written on them, by customer and by region. */
import * as rsp from '@iresiphi/node';

const Order = rsp.record({
  id: rsp.text(),
  region: rsp.text(),
  customer: rsp.text(),
  total: rsp.decimal(),
}, { identity: 'id' });

const Item = rsp.record({
  order: rsp.text(),
  line: rsp.text(),
  quantity: rsp.decimal(),
  unit_price: rsp.decimal(),
}, { identity: ['order', 'line'] });

const order = rsp.source('orders', Order);
const item = order.details(rsp.source('items', Item), { on: { order: order.id } });

const itemsTotal = item.quantity.times(item.unit_price).sum();

const difference = order.total.minus(rsp.coalesce(itemsTotal, 0));

const orders = rsp.output('orders_to_check', {
  oneRowPer: order,
  columns: {
    id: order.id,
    region: order.region,
    customer: order.customer,
    total: order.total,
    items: rsp.count(item),
    items_total: itemsTotal,
    difference,
  },
  filter: difference.equals(0).not(),
});

const customers = rsp.output('customers_to_check', {
  oneRowPer: [orders.region, orders.customer],
  columns: {
    orders: rsp.count(orders),
    difference: orders.difference.sum(),
  },
});

const regions = rsp.output('regions_to_check', {
  oneRowPer: customers.region,
  columns: {
    customers: rsp.count(customers),
    orders: customers.orders.sum(),
    difference: customers.difference.sum(),
    largest: customers.difference.max(),
  },
});

const everything = rsp.output('total_to_check', {
  oneRowPer: [],
  columns: {
    orders: rsp.count(orders),
    difference: orders.difference.sum(),
  },
});

export const recipe = rsp.recipe('Order totals', [orders, customers, regions, everything]);
