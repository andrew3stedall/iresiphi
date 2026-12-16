#!/usr/bin/env python3
"""Generate the nested JSON invoice fixture from a CSV store invoice fixture.

    python scripts/generate_nested_store_invoice_fixture.py \\
        examples/store-invoice-500k examples/store-invoice-500k-json

Writes the input files, and the bindings and policy for running
examples/nested_invoices.iresiphi on them.
"""
import argparse
import csv
from collections import defaultdict
from decimal import Decimal
import json
from pathlib import Path


def csv_rows(path):
    with path.open(encoding="utf-8", newline="") as stream:
        yield from csv.DictReader(stream)


def write_array(path, rows):
    with path.open("w", encoding="utf-8") as stream:
        stream.write("[\n")
        for index, row in enumerate(rows):
            if index:
                stream.write(",\n")
            json.dump(row, stream, separators=(",", ":"))
        stream.write("\n]\n")


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def build(source, root):
    root.mkdir(parents=True, exist_ok=True)
    for name in ("products", "store_states", "rate_card"):
        write_array(root / f"{name}.json", csv_rows(source / f"{name}.csv"))

    invoices = {}
    groups = defaultdict(dict)
    for header in csv_rows(source / "invoice_headers.csv"):
        invoices[header["invoice_id"]] = {"header": header, "products": []}
    for line in csv_rows(source / "sales_lines.csv"):
        invoice_id = line["invoice_id"]
        product_id = line["product_id"]
        invoice = invoices[invoice_id]
        products = groups[invoice_id]
        if product_id not in products:
            product = {"product_id": product_id, "stores": {}}
            products[product_id] = product
            invoice["products"].append(product)
        product = products[product_id]
        store_id = line["store_id"]
        store = product["stores"].setdefault(store_id, {"total": Decimal(0), "sales": []})
        store["total"] += Decimal(line["line_total"])
        store["sales"].append({key: line[key] for key in ("line_id", "quantity", "line_total")})
    for invoice in invoices.values():
        for product in invoice["products"]:
            product["store_totals"] = [
                {"store_id": store_id, "store_total": str(store["total"]), "sales": store["sales"]}
                for store_id, store in product.pop("stores").items()
            ]
    write_array(root / "invoices.json", invoices.values())

    # The recipe reads invoices, store groups and sales lines from one file.
    files = {"sales_lines": "invoices", "store_groups": "invoices", **{
        name: name for name in ("invoices", "products", "store_states", "rate_card")
    }}
    write_json(root / "bindings.json", {
        name: {"path": str(root / f"{filename}.json"), "adapter": "json", "settings": {}}
        for name, filename in files.items()
    })
    policy = read_json(source / "policy.json")
    policy["allowed_read_roots"] = policy["allowed_output_roots"] = [str(root)]
    if "candidate_pairs" in policy["limits"]:
        # Checking store subtotals matches every sales line once more than
        # the CSV recipe does.
        policy["limits"]["candidate_pairs"] += policy["limits"]["anchor_rows"]
    write_json(root / "policy.json", policy)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("source", type=Path, help="The CSV fixture to read")
    parser.add_argument("directory", type=Path, help="Where to write the JSON fixture")
    args = parser.parse_args()
    build(args.source.resolve(), args.directory.resolve())
