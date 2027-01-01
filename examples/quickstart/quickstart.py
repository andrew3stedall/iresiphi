# /// script
# requires-python = ">=3.12,<3.16"
# dependencies = ["iresiphi"]
# ///
"""Save a recipe, run it on two monthly deliveries, trace its results and repair it.

Run it in a directory that does not exist yet:

    uv run quickstart.py work

It writes the synthetic deliveries it needs into ``work`` and prints what each
step found. Each step also checks its result, so the script stops with an error
if the library no longer behaves as docs/monthly-files.md describes."""
import difflib
import json
import os
import shutil
import subprocess
import sys
from decimal import Decimal
from pathlib import Path

import iresiphi as rsp

# Each month a supplier sends one invoice, and the contract team sends the item
# mapping and the dated rates. The files are synthetic and kept per delivery.
DELIVERIES = {
    "2026-11": {
        "invoices.json": {"supplier": "A", "invoice": "A-1101", "date": "2026-11-12", "lines": [
            {"id": "1", "item": "service A", "quantity": "2", "billed": "110"},
            {"id": "2", "item": "pallet fee", "quantity": "1", "billed": "20"},
            {"id": "3", "item": "fuel", "quantity": "1", "billed": "30"},
            {"id": "4", "item": "service A", "quantity": "1", "billed": "50"},
        ]},
        "mapping.csv": "id,supplier,raw,item\nm1,A,service A,svc\nm2,A,fuel,fuel\n",
        # r2 and r3 overlap: both give a fuel rate on 12 November.
        "rates.csv": "id,supplier,item,rate,start,end\n"
                     "r1,A,svc,50,2026-01-01,\nr2,A,fuel,25,2026-01-01,2027-01-01\nr3,A,fuel,28,2026-11-01,\n",
    },
    "2026-12": {
        "invoices.json": {"supplier": "A", "invoice": "A-1201", "date": "2026-12-10", "lines": [
            {"id": "1", "item": "service A", "quantity": "3", "billed": "150"},
            {"id": "2", "item": "pallet fee", "quantity": "2", "billed": "40"},
            {"id": "3", "item": "fuel", "quantity": "2", "billed": "56"},
        ]},
        "mapping.csv": "id,supplier,raw,item\nm1,A,service A,svc\nm2,A,fuel,fuel\nm3,A,pallet fee,pallet\n",
        "rates.csv": "id,supplier,item,rate,start,end\n"
                     "r1,A,svc,50,2026-01-01,\nr2,A,fuel,25,2026-01-01,2026-11-01\nr3,A,fuel,28,2026-11-01,\n"
                     "r4,A,pallet,20,2026-12-01,\n",
    },
    # The supplier's new system writes amounts with a decimal comma.
    "2027-01": {
        "invoices.json": {"supplier": "A", "invoice": "A-0101", "date": "2027-01-14", "lines": [
            {"id": "1", "item": "service A", "quantity": "1", "billed": "50,00"},
            {"id": "2", "item": "fuel", "quantity": "1", "billed": "28,00"},
        ]},
    },
    # The contract team renames the rate column.
    "2027-02": {
        "invoices.json": {"supplier": "A", "invoice": "A-0201", "date": "2027-02-11", "lines": [
            {"id": "1", "item": "service A", "quantity": "2", "billed": "100"},
        ]},
        "rates.csv": "id,supplier,item,unit_rate,start,end\nr1,A,svc,50,2026-01-01,\nr3,A,fuel,28,2026-11-01,\n",
    },
}


def write_deliveries(work):
    for month, delivered in DELIVERIES.items():
        folder = work / "deliveries" / month
        folder.mkdir(parents=True)
        for name, content in delivered.items():
            text = json.dumps(content, indent=1) if name.endswith(".json") else content
            (folder / name).write_text(text, encoding="utf-8")


def files_for(work, month, **settings):
    """The bindings of one delivery. A file not sent this month is last month's."""
    def latest(name):
        for candidate in sorted((work / "deliveries").iterdir(), reverse=True):
            if candidate.name <= month and (candidate / name).exists():
                return candidate / name
        raise FileNotFoundError(name)
    return {
        "lines": rsp.json(latest("invoices.json"), **settings),
        "mapping": rsp.csv(latest("mapping.csv")),
        "rates": rsp.csv(latest("rates.csv")),
    }


# --- The recipe -------------------------------------------------------------

def invoice_review(rate_column="rate"):
    class InvoiceLine(rsp.Record, identity=["supplier", "invoice", "id"]):
        supplier = rsp.text()
        invoice = rsp.text()
        date = rsp.date()
        id = rsp.text()
        item = rsp.text()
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
        rate = rsp.decimal(path=rate_column)
        start = rsp.date()
        end = rsp.date(nullable=True)

    line = rsp.source("lines", InvoiceLine, array="/lines",
                      header={"supplier": "/supplier", "invoice": "/invoice", "date": "/date"})
    mappings = rsp.source("mapping", ItemMapping)
    rates = rsp.source("rates", Rate)

    mapping = line.lookup(mappings, on={"supplier": line.supplier, "raw": line.item})
    rate = line.lookup(rates, on={"supplier": line.supplier, "item": mapping.item},
                       when=rsp.valid_on(line.date, rates.start, rates.end))
    expected = (line.quantity * rate.rate).round(2)

    review = rsp.output("review", one_row_per=line, columns={
        "invoice": line.invoice,
        "id": line.id,
        "item": line.item,
        "billed": line.billed,
        "expected": expected,
        "variance": line.billed - expected,
    })
    by_invoice = rsp.output("by_invoice", one_row_per=review.invoice, columns={
        "lines": rsp.count(review),
        "billed": review.billed.sum(),
        "variance": review.variance.sum(),
    })
    return rsp.recipe("Invoice review", [review, by_invoice])


# --- Steps -------------------------------------------------------------------

def step(title):
    print(f"\n== {title}")


def evidence(bundle, table):
    return [json.loads(row["record_json"]) for row in rsp.read_bundle(bundle)[table]]


def save_over(recipe, path):
    """Saving never overwrites, so write a new file and move it into place."""
    fresh = path.with_suffix(".new")
    recipe.save(fresh)
    fresh.replace(path)


def git(work, *args):
    """Git with none of this machine's settings, so the diff looks the same everywhere."""
    plain = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    return subprocess.run(["git", *args], cwd=work, env=plain, check=True, capture_output=True,
                          text=True).stdout


def main(work):
    work = Path(work).resolve()
    work.mkdir()
    write_deliveries(work)
    saved = work / "review.iresiphi"
    bundles = work / "bundles"
    bundles.mkdir()

    step("1. Save the recipe and reopen it")
    invoice_review().save(saved)
    recipe = rsp.load(saved)
    print("saved", saved.name, "hash", recipe.hash[:12])
    assert recipe.hash == invoice_review().hash
    tracked = shutil.which("git") is not None
    if tracked:
        git(work, "init", "-q")
        git(work, "add", saved.name)
        git(work, "-c", "user.name=quickstart", "-c", "user.email=quickstart@example.invalid",
            "commit", "-q", "--no-gpg-sign", "-m", "Invoice review")

    step("2. Run the November delivery")
    november = files_for(work, "2026-11")
    assert rsp.validate(recipe, november)["valid"]
    result = rsp.run(recipe, november, destination=bundles / "2026-11")
    print("status", result.status)
    for d in result.diagnostics:
        print(" ", d["severity"], d["code"], d["subject"], "-", d["affected_count"], "line(s)")
    tables = rsp.read_bundle(bundles / "2026-11")
    assert {"review", "by_invoice"} <= set(tables), "every declared output is written"
    for row in tables["review"]:
        print(f"  line {row['id']} {row['item']:<10} billed {row['billed']:>4} expected {row['expected']} "
              f"variance {row['variance']} {row['_status']}")
    totals = tables["by_invoice"][0]
    print(f"  invoice {totals['invoice']}: {totals['lines']} lines, billed {totals['billed']}, "
          f"{totals['_status']}")
    statuses = [row["_status"] for row in tables["review"]]
    assert statuses == ["matched", "unmatched", "ambiguous", "matched"], statuses
    assert totals["billed"] == Decimal("210") and totals["_status"] == "unresolved"

    step("3. Trace the unmapped line (default evidence)")
    unmapped = next(e for e in evidence(bundles / "2026-11", "_evidence")
                    if e["output"] == "review" and e["status"] == "unmatched")
    print("  source", unmapped["source"]["source"], "at", unmapped["source"]["location"])
    print("  raw item", repr(unmapped["original"]["item"]))
    print("  reason", unmapped["reason"]["value"])
    assert unmapped["source"]["location"] == "/lines/1" and unmapped["original"]["item"] == "pallet fee"

    step("4. Find both overlapping rate candidates")
    overlapping = [e for e in evidence(bundles / "2026-11", "_candidate_evidence")
                   if e["output"] == "review" and e["relationship"] == "lines_rates"]
    for e in overlapping:
        print("  line at", e["anchor"]["location"], "->", e["candidate"]["location"], "of rates:",
              e["original"]["id"], "rate", e["original"]["rate"], "from", e["original"]["start"],
              "to", e["original"]["end"] or "open", "-", e["status"])
    assert sorted(e["original"]["id"] for e in overlapping) == ["r2", "r3"]

    step("5. Explain the matched overcharge (full evidence)")
    full = rsp.policy(evidence="full")
    rsp.run(recipe, november, full, destination=bundles / "2026-11-full")
    overcharge = next(e for e in evidence(bundles / "2026-11-full", "_evidence")
                      if e["output"] == "review" and e["original"]["id"] == "1")
    print("  line", overcharge["original"]["id"], "quantity", overcharge["original"]["quantity"],
          "billed", overcharge["original"]["billed"], "-", overcharge["status"])
    for hop in reversed(overcharge["relationships"]):
        chosen = hop["candidates"][0]
        print("  ", hop["relationship"], hop["status"], "->", chosen["reference"]["source"],
              chosen["reference"]["location"], chosen["raw"])
    assert [hop["status"] for hop in overcharge["relationships"]] == ["matched", "matched"]
    print("  expected 2 x 50 = 100.00, so the line is 10.00 over")

    step("6. Rebind the December delivery to the saved recipe")
    reopened = rsp.load(saved)
    december = files_for(work, "2026-12")
    result = rsp.run(reopened, december, destination=bundles / "2026-12")
    print("status", result.status, "- recipe hash unchanged:", result.manifest["recipe_hash"] == recipe.hash)
    assert result.manifest["recipe_hash"] == recipe.hash
    for row in rsp.read_bundle(bundles / "2026-12")["review"]:
        print(f"  line {row['id']} {row['item']:<10} expected {row['expected']} {row['_status']}")

    step("7. Recover from invalid input")
    january = files_for(work, "2027-01")
    target = bundles / "2027-01"
    try:
        rsp.run(recipe, january, destination=target)
        raise AssertionError("a decimal comma is not read without a number_format")
    except rsp.IresiphiError as error:
        print("failed:", error.code, error.message)
        print("  fix:", error.remediation.split(". ")[0] + ".")
        assert error.code == "INVALID_DECIMAL"
    leftovers = [p.name for p in bundles.iterdir() if p.name.startswith(".iresiphi-")]
    print("  bundle written:", target.exists(), "- staging left:", leftovers)
    assert not target.exists() and not leftovers
    january = files_for(work, "2027-01", number_format={"decimal": ","})
    result = rsp.run(recipe, january, destination=target)
    print("with number_format decimal=',':", result.status, "- recipe hash unchanged:",
          result.manifest["recipe_hash"] == recipe.hash)
    assert result.status == "succeeded" and result.manifest["recipe_hash"] == recipe.hash

    step("8. Repair the recipe after a source changes shape")
    february = files_for(work, "2027-02")
    report = rsp.validate(recipe, february)
    check = next(c for c in report["checks"] if c["status"] == "failed")
    problem = check["diagnostic"]
    print("valid", report["valid"], "-", problem["code"], problem["message"])
    print("  affects", problem["affected_outputs"])
    print("  fix:", problem["remediation"].split(". ")[0] + ".")
    assert problem["code"] == "INVALID_PROJECTION" and "rate" in problem["message"]

    # Before changing it, ask the recipe which outputs read the rate.
    schema = rsp.explain(recipe, february)["output_schema"]
    readers = [f"{output}.{column['name']}" for output, table in schema.items() for column in table["columns"]
               if any(o["source"] == "source:rates" and o["field"] == "rate" for o in column.get("origins", []))]
    print("  columns that read rates.rate:", ", ".join(sorted(readers)))
    assert sorted(readers) == ["by_invoice.variance", "review.expected", "review.variance"]

    before = saved.read_text(encoding="utf-8")
    repaired = invoice_review(rate_column="unit_rate")
    save_over(repaired, saved)
    after = saved.read_text(encoding="utf-8")
    if tracked:
        diff = git(work, "diff", "--no-color", "--no-ext-diff", "--unified=0", "--", saved.name)
    else:
        diff = "".join(difflib.unified_diff(before.splitlines(True), after.splitlines(True), n=0))
    changed = [line for line in diff.splitlines() if line[:1] in "+-" and line[:3] not in ("+++", "---")]
    print("  saved recipe diff:")
    for line in changed:
        print("   ", line)
    assert len(changed) == 2 and "unit_rate" in changed[1], changed
    print("  new hash", repaired.hash[:12], "- was", recipe.hash[:12])
    assert repaired.hash != recipe.hash
    result = rsp.run(rsp.load(saved), february, destination=bundles / "2027-02")
    print("status", result.status)
    assert result.status == "succeeded"
    print("\nDone. The bundles are in", bundles.relative_to(work.parent).as_posix())


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: uv run quickstart.py WORK_DIRECTORY")
    main(sys.argv[1])
