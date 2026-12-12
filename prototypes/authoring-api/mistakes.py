"""Each mistake must fail on its own line, with a message that says what to do."""
import authoring as rsp


class Line(rsp.Record, identity="sku"):
    sku = rsp.text()
    quantity = rsp.decimal()
    sold = rsp.date()


class Price(rsp.Record, identity="sku"):
    sku = rsp.text()
    price = rsp.decimal()
    start = rsp.date()
    end = rsp.date()


class Refund(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    amount = rsp.decimal()


line = rsp.source("lines", Line)
other = rsp.source("others", Line)
prices = rsp.source("prices", Price)
refunds = rsp.source("refunds", Refund)
price = line.lookup(prices, on={"sku": line.sku})
refund = line.details(refunds, on={"sku": line.sku})
line.quantity * price.price * 2  # fine
review = rsp.output("review", one_row_per=line, columns={"sku": line.sku, "quantity": line.quantity})


def column(value):
    return rsp.output("x", one_row_per=line, columns={"x": value})


for title, mistake in {
    "misspelled field": lambda: line.quantty,
    "misspelled lookup key": lambda: line.lookup(prices, on={"skuu": line.sku}),
    "key of another type": lambda: line.lookup(prices, on={"sku": line.quantity}),
    "two lookups, one name": lambda: line.lookup(prices, on={"sku": line.sku}, strict=True),
    "price date of the match": lambda: line.lookup(
        prices, name="p", on={"sku": line.sku}, when=rsp.valid_on(line.sold, price.start, price.end)),
    "decimal times text": lambda: line.quantity * line.sku,
    "float": lambda: line.quantity * 1.1,
    "`and` for &": lambda: line.quantity > 1 and line.quantity < 5,
    "misplaced field": lambda: rsp.source("x", Line, fields={"qty": "/q"}),
    "value of another source": lambda: column(other.quantity),
    "details without a total": lambda: column(refund.amount),
    "total of a single value": lambda: column(line.quantity.sum()),
    "misspelled output column": lambda: review.quantty,
    "per-row value in a group": lambda: rsp.output("x", one_row_per=[review.sku], columns={"q": review.quantity}),
}.items():
    try:
        mistake()
    except Exception as error:
        print(f"{title:25} {str(error).splitlines()[0]}")
    else:
        raise SystemExit(f"{title}: went unnoticed")
