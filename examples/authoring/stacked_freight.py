"""Freight from two carriers that send different layouts, reviewed and totalled as one.

Carrier A sends nested JSON: invoices, each with its lines. Carrier B sends one flat CSV
row per line. Each has an output with the same columns, and ``stack`` makes them one
table, so a single summary totals every carrier by period. Nothing is prepared first."""
import iresiphi as rsp


class Line(rsp.Record, identity=["invoice", "line"]):
    carrier = rsp.text()
    invoice = rsp.text()
    period = rsp.text()
    line = rsp.text()
    charge = rsp.decimal()


carrier_a = rsp.source("carrier_a", Line, nested=[
    ("", {"carrier": "/carrier", "invoice": "/invoice", "period": "/period"}),
    ("/lines", {}),
])
carrier_b = rsp.source("carrier_b", Line)


def lines_of(source, id):
    return rsp.output(id, one_row_per=source, columns={
        "carrier": source.carrier,
        "invoice": source.invoice,
        "period": source.period,
        "line": source.line,
        "charge": source.charge,
    })


a_lines = lines_of(carrier_a, "a_lines")
b_lines = lines_of(carrier_b, "b_lines")
lines = rsp.stack("lines", [a_lines, b_lines])
by_carrier_period = rsp.output("by_carrier_period", one_row_per=[lines.carrier, lines.period], columns={
    "charge": lines.charge.sum(),
    "lines": rsp.count(lines),
})

recipe = rsp.recipe("Freight from two layouts", [a_lines, b_lines, lines, by_carrier_period])
