"""examples/nested_invoices.iresiphi: three grains read from one nested invoice file."""
import authoring as rsp


class Invoice(rsp.Record, identity="invoice_id"):
    invoice_id = rsp.text("/header/invoice_id")
    invoice_date = rsp.date("/header/invoice_date")
    invoice_total = rsp.decimal("/header/invoice_total")


class StoreGroup(rsp.Record, identity=["invoice_id", "product_id", "store_id"]):
    invoice_id = rsp.text()
    product_id = rsp.text()
    store_id = rsp.text()
    store_total = rsp.decimal()


class SalesLine(rsp.Record, identity="line_id"):
    line_id = rsp.text()
    invoice_id = rsp.text()
    store_id = rsp.text()
    product_id = rsp.text()
    invoice_date = rsp.date()
    quantity = rsp.decimal()
    line_total = rsp.decimal()


class StoreState(rsp.Record, identity="store_id"):
    store_id = rsp.text()
    state = rsp.text()


class Product(rsp.Record, identity="product_id"):
    product_id = rsp.text()
    product_name = rsp.text()
    category = rsp.text()


class Rate(rsp.Record, identity="rate_id"):
    rate_id = rsp.text()
    state = rsp.text()
    product_id = rsp.text()
    unit_rate = rsp.decimal()
    valid_from = rsp.date()
    valid_to = rsp.date()


invoices = rsp.source("invoices", Invoice, array="")
store_groups = rsp.source("store_groups", StoreGroup, nested=[
    ("", {"invoice_id": "/header/invoice_id"}),
    ("/products", {"product_id": "/product_id"}),
    ("/store_totals", {}),
])
sales_lines = rsp.source("sales_lines", SalesLine, nested=[
    ("", {"invoice_id": "/header/invoice_id", "invoice_date": "/header/invoice_date"}),
    ("/products", {"product_id": "/product_id"}),
    ("/store_totals", {"store_id": "/store_id"}),
    ("/sales", {}),
])
store_states = rsp.source("store_states", StoreState, array="")
products = rsp.source("products", Product, array="")
rate_card = rsp.source("rate_card", Rate, array="")


def line_review():
    line = sales_lines
    store = line.lookup(store_states, on={"store_id": line.store_id}, name="line_store")
    product = line.lookup(products, on={"product_id": line.product_id}, name="line_product")
    rate = line.lookup(
        rate_card, name="line_rate",
        on={"state": store.state, "product_id": line.product_id},
        when=rsp.valid_on(line.invoice_date, rate_card.valid_from, rate_card.valid_to),
    )
    expected = (line.quantity * rate.unit_rate).round(2)
    return rsp.output("line_review", one_row_per=line, columns={
        "line_id": line.line_id,
        "invoice_id": line.invoice_id,
        "invoice_date": line.invoice_date,
        "store_id": line.store_id,
        "product_id": line.product_id,
        "quantity": line.quantity,
        "line_total": line.line_total,
        "state": store.state,
        "product_name": product.product_name,
        "unit_rate": rate.unit_rate,
        "expected_total": expected,
        "variance": line.line_total - expected,
    })


def invoice_review():
    lines = invoices.details(sales_lines, on={"invoice_id": invoices.invoice_id}, name="invoice_lines")
    line_sum = rsp.coalesce(lines.line_total.sum(), 0)
    return rsp.output("invoice_review", one_row_per=invoices, columns={
        "invoice_id": invoices.invoice_id,
        "invoice_total": invoices.invoice_total,
        "line_sum": line_sum,
        "line_count": rsp.count(lines),
        "header_variance": invoices.invoice_total - line_sum,
    })


def store_review():
    group = store_groups
    lines = group.details(sales_lines, name="store_lines", on={
        "invoice_id": group.invoice_id, "product_id": group.product_id, "store_id": group.store_id})
    line_sum = rsp.coalesce(lines.line_total.sum(), 0)
    return rsp.output("store_review", one_row_per=group, columns={
        "invoice_id": group.invoice_id,
        "product_id": group.product_id,
        "store_id": group.store_id,
        "store_total": group.store_total,
        "line_sum": line_sum,
        "line_count": rsp.count(lines),
        "store_variance": group.store_total - line_sum,
    })


recipe = rsp.recipe("Store invoice line and rate reconciliation", [line_review(), invoice_review(), store_review()])
