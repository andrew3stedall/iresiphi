#!/usr/bin/env python3
"""Build nested JSON from the existing fixture, or prepare a JSON recipe run."""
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
    write_json(root / "recipe-template.json", read_json(source / "recipe.iresiphi"))
    write_json(root / "policy-template.json", read_json(source / "policy.json"))


def prepare(root):
    # The adapter can project one array per source. Expand the repeating
    # products, store groups and sales here, preserving the parent keys.
    invoices = read_json(root / "invoices.json")

    def lines():
        for invoice in invoices:
            header = invoice["header"]
            for product in invoice["products"]:
                for store in product["store_totals"]:
                    for sale in store["sales"]:
                        yield {
                            **sale,
                            "invoice_id": header["invoice_id"],
                            "invoice_date": header["invoice_date"],
                            "product_id": product["product_id"],
                            "store_id": store["store_id"],
                        }

    write_array(root / "sales_projection.json", lines())
    recipe = read_json(root / "recipe-template.json")
    for source in recipe["sources"]:
        source["projection"]["array"] = ""
        prefix = "/header/" if source["id"] == "invoices" else "/"
        for field in source["projection"]["fields"].values():
            field["path"] = prefix + field["path"]
    write_json(root / "recipe.iresiphi", recipe)

    files = {"sales_lines": "sales_projection", **{
        name: name for name in ("invoices", "products", "store_states", "rate_card")
    }}
    write_json(root / "bindings.json", {
        name: {"path": str(root / f"{filename}.json"), "adapter": "json", "settings": {}}
        for name, filename in files.items()
    })
    policy = read_json(root / "policy-template.json")
    policy["allowed_read_roots"] = policy["allowed_output_roots"] = [str(root)]
    policy["limits"]["file_bytes"] = max(64 * 1024**2, *((root / f"{name}.json").stat().st_size for name in files.values()))
    write_json(root / "policy.json", policy)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--from-csv", type=Path, help="Create the nested fixture from an existing CSV fixture")
    args = parser.parse_args()
    root = args.directory.resolve()
    if args.from_csv:
        build(args.from_csv, root)
    prepare(root)
