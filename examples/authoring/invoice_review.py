# /// script
# requires-python = ">=3.12,<3.16"
# dependencies = ["iresiphi"]
# ///
"""Invoice reconciliation: check what two suppliers billed against their contracted rates.

Write the recipe file with ``uv run invoice_review.py``.
"""
import iresiphi as rsp


class InvoiceLine(rsp.Record, identity=["supplier", "invoice", "id"]):
    supplier = rsp.text()
    date = rsp.date()
    currency = rsp.text()
    invoice = rsp.text()
    id = rsp.text()
    raw = rsp.text()
    quantity = rsp.decimal()
    billed = rsp.decimal()


class ItemMapping(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    raw = rsp.text()
    item = rsp.text()


class Rate(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    item = rsp.text()
    rate = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


class Enrichment(rsp.Record, identity=["supplier", "id"]):
    id = rsp.text()
    supplier = rsp.text()
    amount = rsp.decimal()


class Component(rsp.Record, identity="id"):
    id = rsp.text()
    supplier = rsp.text()
    invoice = rsp.text()
    line = rsp.text()
    amount = rsp.decimal()


# Two suppliers send the same record in different layouts.
supplier_a = rsp.source(
    "a", InvoiceLine, array="/lines",
    header={"supplier": "/supplier", "date": "/date", "currency": "/currency"},
    fields={"raw": "/item"},  # the rest are stored under their own names
)
supplier_b = rsp.source(
    "b", InvoiceLine, array="/details",
    header={"supplier": "/vendor", "date": "/issued", "currency": "/currency"},
    fields={"id": "/position", "raw": "/description", "quantity": "/units", "billed": "/charge"},
)
mappings = rsp.source("mapping", ItemMapping)
rates = rsp.source("rates", Rate)
enrichments = rsp.source("enrichment", Enrichment)
components = rsp.source("components", Component)


def review(name: str, line: InvoiceLine):
    """Compare what a supplier billed with the rate in effect on the invoice date."""
    mapping = line.lookup(mappings, on={"supplier": line.supplier, "raw": line.raw})
    rate = line.lookup(
        rates,
        on={"supplier": line.supplier, "item": mapping.item},
        when=rsp.valid_on(line.date, rates.start, rates.end),
    )
    enrichment = line.lookup(enrichments, on={"supplier": line.supplier, "id": line.id})
    parts = line.details(components, on={"supplier": line.supplier, "invoice": line.invoice, "line": line.id})

    expected = (line.quantity * rate.rate).round(2)

    return rsp.output(name, one_row_per=line, columns={
        "supplier": line.supplier,
        "invoice": line.invoice,
        "id": line.id,
        "currency": line.currency,
        "billed": line.billed,
        "enriched": enrichment.amount,
        "expected": expected,
        "variance": line.billed - expected,
    }, include=parts)  # no column reads the components, but the evidence lists them


recipe = rsp.recipe("Invoice reconciliation", [
    review("a_review", supplier_a),
    review("b_review", supplier_b),
])

if __name__ == "__main__":
    rsp.save(recipe, "invoice_review.iresiphi")
