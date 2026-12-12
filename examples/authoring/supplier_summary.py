"""Grouping and filters, on the invoice review's lines."""
import iresiphi as rsp
from invoice_review import review, supplier_a

lines = review("a_review", supplier_a)
resolved = rsp.status(lines) == "matched"
billed = lines.billed.sum()
billed_resolved = lines.billed.sum(where=resolved)

recipe = rsp.recipe("Supplier summary", [
    lines,
    rsp.output(
        "a_by_invoice",
        one_row_per=[lines.supplier, lines.invoice],
        columns={
            "line_count": rsp.count(lines),
            "unresolved_count": rsp.count(lines, where=~resolved),
            "billed": billed,
            "billed_resolved": billed_resolved,
            "variance": billed_resolved - lines.expected.sum(where=resolved),
        },
        filter=billed > 100,
    ),
])
