#!/usr/bin/env python3
"""Generate deterministic synthetic store invoice reconciliation data.

Small smoke fixture:
    python scripts/generate_store_invoice_fixture.py /tmp/store-fixture

Scale to the scenario in the request (5 million sales lines):
    python scripts/generate_store_invoice_fixture.py /tmp/store-fixture \
        --stores 500 --products 1000 --lines-per-store 10000

The fixture is deliberately relational: invoice headers, product master,
store-to-state mapping, effective-dated rate card, and invoice sales lines are
separate files. This avoids requiring a reader to explode multiple nested JSON
arrays before joining and reconciling the data.
"""
import argparse
import csv
import hashlib
import json
import random
from datetime import date, timedelta
from pathlib import Path


SEED = 20261211
STATES = ["NSW", "VIC", "QLD", "SA", "WA", "TAS", "NT", "ACT"]
CATEGORIES = ["produce", "dairy", "pantry", "beverages", "frozen", "household"]
PRODUCT_STEMS = [
    "apple", "milk", "coffee", "rice", "bread", "cheese", "tea", "pasta",
    "yoghurt", "tomato", "orange", "chicken", "soap", "juice", "oats",
    "butter", "flour", "water", "cereal", "detergent", "beans", "salmon",
]


def write_csv(path, header, rows):
    with path.open("w", encoding="utf-8", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(header)
        writer.writerows(rows)


def money(cents):
    return f"{cents // 100}.{cents % 100:02d}"


def sha256_file(path):
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def field(path, kind="string", nullable=False):
    result = {"path": path, "data_type": {"kind": kind}}
    if nullable:
        result["nullable"] = True
    return result


def source(source_id, fields, identity, array=None):
    projection = {"fields": fields}
    if array is not None:
        projection["array"] = array
    return {"id": source_id, "identity": identity, "grain": identity,
            "projection": projection}


def ref(source_id, field_name, path=None):
    return {"op": "field", "source": source_id, "field": field_name,
            "path": path or []}


def make_recipe():
    sources = [
        source("invoices", {
            "invoice_id": field("invoice_id"), "store_id": field("store_id"),
            "invoice_date": field("invoice_date", "date"),
            "invoice_total": field("invoice_total", "decimal"),
        }, ["invoice_id"]),
        source("sales_lines", {
            "line_id": field("line_id"), "invoice_id": field("invoice_id"),
            "store_id": field("store_id"), "product_id": field("product_id"),
            "invoice_date": field("invoice_date", "date"),
            "quantity": field("quantity", "decimal"),
            "line_total": field("line_total", "decimal"),
        }, ["line_id"]),
        source("store_states", {"store_id": field("store_id"), "state": field("state")}, ["store_id"]),
        source("products", {
            "product_id": field("product_id"), "product_name": field("product_name"),
            "category": field("category"),
        }, ["product_id"]),
        source("rate_card", {
            "rate_id": field("rate_id"), "state": field("state"),
            "product_id": field("product_id"), "unit_rate": field("unit_rate", "decimal"),
            "valid_from": field("valid_from", "date"), "valid_to": field("valid_to", "date"),
        }, ["rate_id"]),
    ]
    relationships = [
        {"id": "invoice_lines", "from": "invoices", "to": "sales_lines",
         "from_keys": ["invoice_id"], "to_keys": ["invoice_id"],
         "cardinality": "one_to_many"},
        {"id": "line_store", "from": "sales_lines", "to": "store_states",
         "from_keys": ["store_id"], "to_keys": ["store_id"],
         "cardinality": "many_to_one"},
        {"id": "line_product", "from": "sales_lines", "to": "products",
         "from_keys": ["product_id"], "to_keys": ["product_id"],
         "cardinality": "many_to_one"},
        {"id": "line_rate", "from": "sales_lines", "to": "rate_card",
         "from_keys": ["line_store.state", "product_id"],
         "to_keys": ["state", "product_id"], "cardinality": "many_to_one",
         "validity": {"date": "invoice_date", "valid_from": "valid_from", "valid_to": "valid_to"}},
    ]
    expected = {"op": "quantize", "expr": {
        "op": "multiply", "left": ref("sales_lines", "quantity"),
        "right": ref("rate_card", "unit_rate", ["line_rate"])},
        "scale": 2, "rounding": "half_even"}
    return {
        "format_version": "0.1",
        "name": "Store invoice line and rate reconciliation",
        "sources": sources,
        "relationships": relationships,
        "features": [],
        "outputs": [
            {"id": "line_review", "anchor": "sales_lines", "columns": [
                {"name": name, "expr": ref("sales_lines", name)}
                for name in ["line_id", "invoice_id", "invoice_date", "store_id", "product_id", "quantity", "line_total"]
            ] + [
                {"name": "state", "expr": ref("store_states", "state", ["line_store"])},
                {"name": "product_name", "expr": ref("products", "product_name", ["line_product"])},
                {"name": "unit_rate", "expr": ref("rate_card", "unit_rate", ["line_rate"])},
                {"name": "expected_total", "expr": expected},
                {"name": "variance", "expr": {"op": "subtract", "left": ref("sales_lines", "line_total"), "right": expected}},
            ]},
            {"id": "invoice_review", "anchor": "invoices", "columns": [
                {"name": "invoice_id", "expr": ref("invoices", "invoice_id")},
                {"name": "invoice_total", "expr": ref("invoices", "invoice_total")},
                {"name": "line_sum", "expr": {"op": "aggregate", "relationship": "invoice_lines", "function": "sum", "field": "line_total"}},
                {"name": "line_count", "expr": {"op": "aggregate", "relationship": "invoice_lines", "function": "count_records"}},
                {"name": "header_variance", "expr": {"op": "subtract",
                    "left": ref("invoices", "invoice_total"),
                    "right": {"op": "aggregate", "relationship": "invoice_lines", "function": "sum", "field": "line_total"}}},
            ]},
        ],
    }


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--stores", type=int, default=8)
    parser.add_argument("--products", type=int, default=60)
    parser.add_argument("--lines-per-store", type=int, default=100)
    parser.add_argument("--seed", type=int, default=SEED)
    return parser.parse_args()


def generate(args):
    if min(args.stores, args.products, args.lines_per_store) < 1:
        raise SystemExit("stores, products, and lines-per-store must be positive")
    rng = random.Random(args.seed)
    root = args.directory.resolve()
    root.mkdir(parents=True, exist_ok=True)

    states = [STATES[i % len(STATES)] for i in range(args.stores)]
    rng.shuffle(states)
    store_rows = [(f"S{i + 1:04d}", states[i]) for i in range(args.stores)]
    write_csv(root / "store_states.csv", ["store_id", "state"], store_rows)

    products = []
    for i in range(args.products):
        stem = PRODUCT_STEMS[i % len(PRODUCT_STEMS)]
        name = f"{stem.title()} {i + 1:04d}"
        category = CATEGORIES[i % len(CATEGORIES)]
        # A broad, category-sensitive shelf-price distribution in cents.
        base = rng.randint(140, 1800)
        if category in {"household", "frozen"}:
            base += rng.randint(300, 2200)
        products.append((f"P{i + 1:05d}", name, category, base))
    write_csv(root / "products.csv", ["product_id", "product_name", "category"],
              [(pid, name, category) for pid, name, category, _ in products])

    # Two adjacent effective periods per state/product exercise date-qualified
    # lookup. Rates vary by product and state, but remain stable within a period.
    rate_rows = []
    rate_by_key = {}
    for state in STATES[:min(len(STATES), max(4, len(set(states))))]:
        for product_index, (product_id, _name, _category, shelf_cents) in enumerate(products):
            for period, start, end, factor in [
                ("A", "2025-01-01", "2027-01-01", 0.91),
                ("B", "2027-01-01", "2029-01-01", 0.94),
            ]:
                state_adjustment = (STATES.index(state) % 5 - 2) * 0.003
                product_adjustment = (product_index % 7 - 3) * 0.002
                cents = max(1, round(shelf_cents * (factor + state_adjustment + product_adjustment)))
                rate_id = f"R-{state}-{product_id}-{period}"
                rate_rows.append((rate_id, state, product_id, money(cents), start, end))
                rate_by_key[(state, product_id, period)] = cents
    write_csv(root / "rate_card.csv",
              ["rate_id", "state", "product_id", "unit_rate", "valid_from", "valid_to"],
              rate_rows)

    # Product popularity is skewed: a smaller set of products accounts for
    # more sales, while every product remains eligible to appear.
    weights = [1.0 / ((i + 1) ** 0.72) for i in range(args.products)]
    product_choices = [product for product, weight in zip(products, weights)
                       for _ in range(max(1, round(weight * 1000)))]

    invoice_rows = []
    line_count = 0
    billed_total_cents = 0
    expected_total_cents = 0
    line_overcharge_count = 0
    invoice_mismatch_count = 0
    line_path = root / "sales_lines.csv"
    with line_path.open("w", encoding="utf-8", newline="") as file:
        writer = csv.writer(file, lineterminator="\n")
        writer.writerow(["line_id", "invoice_id", "store_id", "product_id", "invoice_date", "quantity", "line_total"])
        for store_index, (store_id, state) in enumerate(store_rows):
            invoice_id = f"INV-{store_id}-2026"
            invoice_date = date(2026, 1, 1) + timedelta(days=rng.randrange(730))
            period = "A" if invoice_date < date(2027, 1, 1) else "B"
            invoice_cents = 0
            for line_index in range(args.lines_per_store):
                product_id, _name, _category, _shelf = rng.choice(product_choices)
                quantity = rng.choices([1, 2, 3, 4, 6, 12], [38, 27, 15, 10, 7, 3])[0]
                unit_rate = rate_by_key[(state, product_id, period)]
                expected_cents = unit_rate * quantity
                # Most lines match the contract. A small, realistic tail has a
                # few cents of variance; a smaller set has a deliberate pricing
                # exception for diagnostics.
                if rng.random() < 0.018:
                    delta = rng.choice([-1, 1]) * rng.randint(5, 125)
                elif rng.random() < 0.12:
                    delta = rng.choice([-2, -1, 1, 2])
                else:
                    delta = 0
                billed_cents = max(1, expected_cents + delta)
                if delta > 0:
                    line_overcharge_count += 1
                line_id = f"L-{store_id}-{line_index + 1:05d}"
                writer.writerow([line_id, invoice_id, store_id, product_id, invoice_date.isoformat(), quantity, money(billed_cents)])
                invoice_cents += billed_cents
                billed_total_cents += billed_cents
                expected_total_cents += expected_cents
                line_count += 1
            # Every 7th store has a small header discrepancy, allowing invoice
            # rollups to catch a total that does not equal its projected lines.
            declared_cents = invoice_cents
            if (store_index + 1) % 7 == 0:
                declared_cents += rng.choice([-1, 1]) * rng.randint(25, 300)
                invoice_mismatch_count += 1
            invoice_rows.append((invoice_id, store_id, invoice_date.isoformat(), money(declared_cents)))
    write_csv(root / "invoice_headers.csv", ["invoice_id", "store_id", "invoice_date", "invoice_total"], invoice_rows)

    (root / "recipe.iresiphi").write_text(json.dumps(make_recipe(), indent=2) + "\n", encoding="utf-8")
    bindings = {source_id: {"path": str(root / file_name), "adapter": "csv", "settings": {}}
                for source_id, file_name in [
                    ("invoices", "invoice_headers.csv"), ("sales_lines", "sales_lines.csv"),
                    ("store_states", "store_states.csv"), ("products", "products.csv"),
                    ("rate_card", "rate_card.csv"),
                ]}
    (root / "bindings.json").write_text(json.dumps(bindings, indent=2) + "\n", encoding="utf-8")
    (root / "policy.json").write_text(json.dumps({
        "allowed_read_roots": [str(root)], "allowed_output_roots": [str(root)],
        "limits": ({
            "anchor_rows": line_count,
            "candidate_pairs": line_count * 4,
            "output_bytes": max(268_435_456, line_count * 1024),
            "retained_bytes": max(268_435_456, line_count * 1024),
        } if line_count > 100_000 else {}),
        "diagnostic_values": False,
    }, indent=2) + "\n", encoding="utf-8")

    files = ["invoice_headers.csv", "products.csv", "store_states.csv", "rate_card.csv", "sales_lines.csv", "recipe.iresiphi"]
    inputs = {name: {"bytes": (root / name).stat().st_size,
                     "sha256": sha256_file(root / name)}
              for name in files}
    manifest = {
        "seed": args.seed,
        "counts": {"stores": args.stores, "products": args.products,
                   "invoices": len(invoice_rows), "sales_lines": line_count,
                   "rate_rows": len(rate_rows)},
        "expected": {"billed_line_total": money(billed_total_cents),
                     "contract_line_total": money(expected_total_cents),
                     "positive_line_variances": line_overcharge_count,
                     "invoice_header_mismatches": invoice_mismatch_count},
        "files": inputs,
    }
    (root / "fixture-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(manifest, indent=2))


if __name__ == "__main__":
    generate(parse_args())
