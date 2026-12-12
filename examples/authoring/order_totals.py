"""What each order's items come to, against the total written on the order."""
import iresiphi as rsp


class Order(rsp.Record, identity="id"):
    id = rsp.text()
    region = rsp.text()
    customer = rsp.text()
    total = rsp.decimal()


class Item(rsp.Record, identity=["order", "line"]):
    order = rsp.text()
    line = rsp.text()
    quantity = rsp.decimal()
    unit_price = rsp.decimal()


order = rsp.source("orders", Order)
item = order.details(rsp.source("items", Item), on={"order": order.id})

items_total = (item.quantity * item.unit_price).sum()

orders = rsp.output("order_totals", one_row_per=order, columns={
    "id": order.id,
    "region": order.region,
    "customer": order.customer,
    "total": order.total,
    "items": rsp.count(item),
    "items_total": items_total,
    "difference": order.total - rsp.coalesce(items_total, 0),
})

recipe = rsp.recipe("Order totals", orders)
