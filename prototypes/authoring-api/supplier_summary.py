"""Grouping and filters, on the invoice review's lines."""
import authoring as rsp
from invoice_review import review, supplier_a

lines = review("a_review", supplier_a)
resolved = rsp.status(lines) == "matched"
billed = lines.billed.sum()

recipe = rsp.recipe("Supplier summary", [
    lines,
    rsp.output(
        "a_by_invoice",
        one_row_per=[lines.supplier, lines.invoice],
        columns={
            "line_count": rsp.count(lines),
            "unresolved_count": rsp.count(lines, where=~resolved),
            "billed": billed,
            "billed_resolved": lines.billed.sum(where=resolved),
            "expected_resolved": lines.expected.sum(where=resolved),
        },
        filter=billed > 100,
    ),
])
