"""PROTOTYPE check: each draft must compile to the recipe it replaces, hash for hash.

    python check.py [DIRECTORY_OF_TYPESCRIPT_RECIPES]
"""
import importlib
import re
import sys
from decimal import Decimal
from pathlib import Path

import iresiphi
from iresiphi import build as b

ROOT = Path(__file__).parents[2]


def readme_recipe():
    blocks = re.findall(r"```python\n(.*?)```", (ROOT / "README.md").read_text(encoding="utf-8"), re.S)[:2]
    # Drafts name a relationship after its two sources; the README calls this one "a_rate".
    scope = {}
    exec(blocks[0] + blocks[1].replace('{source}_rate"', '{source}_rates"'), scope)
    return scope["recipe"]


def summary_recipe():
    """The invoice review's first output and a grouping of it, with today's builders."""
    document = readme_recipe().to_dict()
    own = lambda name: b.ref("a_by_invoice", name)
    matched = b.equal(own("_status"), b.lit("matched"))
    lines = document["outputs"][0]
    # A measure may not share a line column's name, so the line column is renamed.
    kept = [b.column("a_review.billed" if c["name"] == "billed" else c["name"], c["expr"]) for c in lines["columns"]]
    measures = [
        {"name": "line_count", "function": "count_records", "expr": own("supplier")},
        {"name": "unresolved_count", "function": "count_records", "expr": own("supplier"), "filter": b.not_(matched)},
        {"name": "billed", "function": "sum", "expr": own("a_review.billed")},
        {"name": "billed_resolved", "function": "sum", "expr": own("a_review.billed"), "filter": matched},
        {"name": "expected_resolved", "function": "sum", "expr": own("expected"), "filter": matched},
    ]
    grouped = b.output("a_by_invoice", "a", kept, group_by=["supplier", "invoice"], aggregates=measures,
                       filter=b.less(b.lit(Decimal(100)), own("billed")))
    return iresiphi.Recipe(b.recipe(
        "Supplier summary", [s for s in document["sources"] if s["id"] != "b"], [lines, grouped],
        [r for r in document["relationships"] if r["from"] == "a"]))


today = {
    "invoice_review": readme_recipe(),
    "customer_month": iresiphi.load(ROOT / "examples/customer_month.iresiphi"),
    "nested_invoices": iresiphi.load(ROOT / "examples/nested_invoices.iresiphi"),
    "supplier_summary": summary_recipe(),
}
different = 0
for name, recipe in today.items():
    drafts = {"Python": importlib.import_module(name).recipe}
    if len(sys.argv) > 1:
        drafts["TypeScript"] = iresiphi.load(Path(sys.argv[1]) / f"{name}.json")
    for language, draft in drafts.items():
        same = draft.hash == recipe.hash
        different += not same
        print(f"{name:17} {language:10} {draft.hash[:12]} {'same as today' if same else 'DIFFERENT'}")
sys.exit(bool(different))
