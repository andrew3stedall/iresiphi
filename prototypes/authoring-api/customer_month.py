"""examples/customer_month.iresiphi: sales and a share of the regional target, per customer and month."""
import authoring as rsp


class Customer(rsp.Record, identity="CustNo"):
    CustNo = rsp.text()
    SalesArea = rsp.text()
    Share = rsp.integer()


class CustomerMonth(Customer):
    month = rsp.month()


class Transaction(rsp.Record, identity="receipt_id"):
    receipt_id = rsp.text()
    buyer_ref = rsp.text()
    booked_at = rsp.date(nullable=True)
    gross = rsp.decimal()


class Target(rsp.Record, identity=["Territory", "Period"]):
    Territory = rsp.text()
    Period = rsp.text()
    Goal = rsp.decimal(nullable=True)


customers = rsp.source("customers", Customer)
transactions = rsp.source("transactions", Transaction)
targets = rsp.source("targets", Target)

# A customer with no sales in a month still gets a row for it.
customer_month = rsp.population("customer_month", CustomerMonth, each=customers, months=["2026-01", "2026-02"])

sales = customer_month.details(
    transactions, name="sales",
    on={"buyer_ref": customer_month.CustNo},
    when=rsp.in_month(transactions.booked_at, customer_month.month),
    complete=True,
)
target = customer_month.lookup(
    targets, name="region_target",
    on={"Territory": customer_month.SalesArea, "Period": customer_month.month},
)

recipe = rsp.recipe("customer month targets", [
    rsp.output("customer_targets", one_row_per=customer_month, columns={
        "CustNo": customer_month.CustNo,
        "month": customer_month.month,
        "sales": sales.gross.sum(),
        "transactions": rsp.count(sales),
        "target_context": target.Goal,
        "allocated_target": rsp.allocate(target.Goal, by=customer_month.Share,
                                         scale=2, residual="largest_remainder"),
    }),
])
