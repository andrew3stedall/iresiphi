"""Orders whose items do not come to the total written on them, by customer and by region."""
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

difference = order.total - rsp.coalesce(items_total, 0)

orders = rsp.output("orders_to_check", one_row_per=order, columns={
    "id": order.id,
    "region": order.region,
    "customer": order.customer,
    "total": order.total,
    "items": rsp.count(item),
    "items_total": items_total,
    "difference": difference,
}, filter=difference != 0)

customers = rsp.output("customers_to_check", one_row_per=[orders.region, orders.customer], columns={
    "orders": rsp.count(orders),
    "difference": orders.difference.sum(),
})

regions = rsp.output("regions_to_check", one_row_per=customers.region, columns={
    "customers": rsp.count(customers),
    "orders": customers.orders.sum(),
    "difference": customers.difference.sum(),
    "largest": customers.difference.max(),
})

everything = rsp.output("total_to_check", one_row_per=[], columns={
    "orders": rsp.count(orders),
    "difference": orders.difference.sum(),
})

recipe = rsp.recipe("Order totals", [orders, customers, regions, everything])
