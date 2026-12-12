/** What each order's items come to, against the total written on the order. */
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

const orders = rsp.output('order_totals', {
  oneRowPer: order,
  columns: {
    id: order.id,
    region: order.region,
    customer: order.customer,
    total: order.total,
    items: rsp.count(item),
    items_total: itemsTotal,
    difference: order.total.minus(rsp.coalesce(itemsTotal, 0)),
  },
});

export const recipe = rsp.recipe('Order totals', orders);
