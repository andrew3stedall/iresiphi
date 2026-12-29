"""The authoring API: it writes today's recipe documents, and its values run.

Golden recipes come from the builders, the fixture generator and ``examples/*.iresiphi``,
which the Rust suites run. A hash that matches means the same canonical document.
"""
import copy
import datetime
import importlib
import json
import pickle
import sys
import tempfile
import unittest
from decimal import Decimal
from pathlib import Path

import iresiphi as rsp
from iresiphi import build as b

import python_support as support

D = Decimal
EXAMPLES = support.REPO / "examples"


def example(name):
    folder = str(EXAMPLES / "authoring")
    if folder not in sys.path:
        sys.path.insert(0, folder)
    return importlib.import_module(name).recipe


def collect(recipe, evidence=None, **files):
    """Run over ``files``, each the text of a CSV or JSON document. Rows of every output, by its id."""
    with tempfile.TemporaryDirectory() as folder:
        bindings = {}
        for name, text in files.items():
            adapter = "json" if text.lstrip()[0] in "[{" else "csv"
            path = Path(folder) / f"{name}.{adapter}"
            path.write_text(text, encoding="utf-8")
            bindings[name] = getattr(rsp, adapter)(path)
        with rsp.run(recipe, bindings, rsp.policy(evidence=evidence)) as result:
            return {table: list(result.rows(table)) for table in result.outputs}


class Line(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    quantity = rsp.decimal()
    sold = rsp.date()


class Price(rsp.Record, identity="id"):
    id = rsp.text()
    sku = rsp.text()
    price = rsp.decimal()
    start = rsp.date()
    end = rsp.date(nullable=True)


class Refund(rsp.Record, identity="id"):
    id = rsp.text()
    line = rsp.text()
    reason = rsp.text()
    amount = rsp.decimal()


class Reason(rsp.Record, identity="code"):
    code = rsp.text()
    label = rsp.text()


class Signed(rsp.Record, identity="id"):
    id = rsp.text()
    kind = rsp.text(nullable=True)
    amount = rsp.decimal(nullable=True)
    count = rsp.integer()


SIGNS = "00eb64cc14819fbd10039d0df6c0f7fe8e1ff731183b9aa733f757e1f0bdd14e"

# What test_division builds, in both languages.
QUOTIENTS = "475eefce7fd9c825acb2d3914867dcaedb76752ed169300f53c5915a3e213fbe"
TEXTS = "f9cb268fc45e782af780667703a6be409693fb63a2ffc3365a1506be5bca07cb"
KEYS = "34c73e870e08a79c73ff458245a4fdf2c52cf2ae67a63a0c5dddbaafd812e97d"
MEANS = "49ee19208bba35818dfd429f52d8c14f57f78fb458e0df61c438fdaca448c084"
DATES = "07a1f8d7756a916349ecd2aba74be5833cfc6846bc25b4c288532c651b78e3ab"
WHOLE_ELEMENTS = "677046e681e59fcd00e1f3872815e186df8c671b1ecd864dbae33bed0f0b9952"

lines = rsp.source("lines", Line)
prices = rsp.source("prices", Price)
refunds = rsp.source("refunds", Refund)
reasons = rsp.source("reasons", Reason)

LINES = "id,sku,quantity,sold\n1,A,2,2026-01-10\n2,A,3,2026-02-10\n3,B,1,2026-01-10\n4,Z,5,2026-01-10\n"
PRICES = ("id,sku,price,start,end\np1,A,10.00,2026-01-01,2026-02-01\np2,A,12.50,2026-02-01,\\N\n"
          "p3,B,0.125,2026-01-01,\\N\n")
REFUNDS = "id,line,reason,amount\nr1,1,d,1.50\nr2,1,l,2.00\nr3,2,d,4.00\n"
REASONS = "code,label\nd,damaged\nl,late\n"


def priced():
    """Each line's price on the day it was sold."""
    return lines.lookup(prices, on={"sku": lines.sku}, when=rsp.valid_on(lines.sold, prices.start, prices.end))


def column(rows, name):
    return [row[name] for row in rows]


def one_output(one_row_per, columns, **options):
    return rsp.recipe("test", rsp.output("out", one_row_per=one_row_per, columns=columns, **options))


class GoldenRecipes(unittest.TestCase):
    """Each example compiles to the recipe it replaces."""

    def same(self, recipe, golden):
        self.assertEqual(json.loads(recipe.canonical_json()), json.loads(golden.canonical_json()))
        self.assertEqual(recipe.hash, golden.hash)

    def invoice_review(self):
        document = json.dumps(support.load_generator().make_recipe())
        # The example leaves the relationship its default name, which comes from the source.
        document = json.loads(document.replace('_rate"', '_rates"'))
        return {**document, "name": "Invoice reconciliation"}

    def test_invoice_review(self):
        self.same(example("invoice_review"), rsp.Recipe(self.invoice_review()))

    def test_customer_month(self):
        self.same(example("customer_month"), rsp.load(EXAMPLES / "customer_month.iresiphi"))

    def test_nested_invoices(self):
        self.same(example("nested_invoices"), rsp.load(EXAMPLES / "nested_invoices.iresiphi"))

    def test_supplier_summary(self):
        document = self.invoice_review()
        review = document["outputs"][0]

        def own(name):
            return b.ref("a_by_invoice", name)
        matched = b.equal(own("_status"), b.lit("matched"))
        summary = b.output(
            "a_by_invoice", "a", review["columns"], group_by=["supplier", "invoice"],
            filter=b.less(b.lit(D(100)), own("billed")), aggregates=[
                {"name": "line_count", "function": "count_records", "expr": own("supplier")},
                {"name": "unresolved_count", "function": "count_records", "expr": own("supplier"),
                 "filter": b.not_(matched)},
                {"name": "billed", "function": "sum", "expr": own("billed")},
                {"name": "billed_resolved", "function": "sum", "expr": own("billed"), "filter": matched},
                # Read by the variance and not a column itself.
                {"name": "sum(expected where)", "function": "sum", "expr": own("expected"), "filter": matched,
                 "hidden": True},
            ], computed=[b.column("variance", b.subtract(own("billed_resolved"), own("sum(expected where)")))])
        self.same(example("supplier_summary"), rsp.Recipe(b.recipe(
            "Supplier summary", [s for s in document["sources"] if s["id"] != "b"], [review, summary],
            [r for r in document["relationships"] if r["from"] == "a"])))

    def test_node_shares_these_hashes(self):
        """bindings/node/test/authoring.test.js compares its own examples with the same file."""
        shared = json.loads((support.REPO / "tests/fixtures/authoring.parity.json").read_text(encoding="utf-8"))
        self.assertEqual({name: example(name).hash for name in shared}, shared)

    def test_a_recipe_does_not_depend_on_what_else_was_written(self):
        before = one_output(lines, {"id": lines.id}).canonical_json()
        priced()
        lines.details(refunds, on={"line": lines.id})
        self.assertEqual(one_output(lines, {"id": lines.id}).canonical_json(), before)


class Running(unittest.TestCase):
    """What each part of the vocabulary means when a recipe runs."""

    def test_values(self):
        big = lines.quantity >= 3
        out = collect(one_output(lines, {
            "double": 2 * lines.quantity,
            "left": 10 - lines.quantity - D("0.5"),
            "more": 1 + lines.quantity,
            "big": big,
            "small": ~big,
            "band": (lines.quantity > 1) & (lines.quantity < 5),
            "either": (lines.sku == "B") | (lines.sku != "A"),
            "size": rsp.case(big, "large", "small"),
            "early": lines.sold <= datetime.date(2026, 1, 31),
            "whole": lines.quantity.to_integer(),
            "text": lines.quantity.to_text(),
            "number": lines.id.to_integer().to_decimal(),
            "day": lines.sold.to_text().to_date(),
            "constant": "AUD",
        }), lines=LINES)["out"]
        first = {name: value for name, value in out[0].items() if not name.startswith("_")}
        self.assertEqual(first, {
            "double": D(4), "left": D("7.5"), "more": D(3), "big": False, "small": True, "band": True,
            "either": False, "size": "small", "early": True, "whole": 2, "text": "2", "number": D(1),
            "day": datetime.date(2026, 1, 10), "constant": "AUD"})
        self.assertEqual(column(out, "size"), ["small", "large", "small", "large"])
        self.assertEqual(column(out, "either"), [False, False, True, True])

    def test_sign_and_membership(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        item = rsp.source("items", Signed)
        half = item.amount - D("2.5")
        review = rsp.output("review", one_row_per=item, columns={
            "kind": item.kind, "amount": item.amount, "credit": -item.amount, "size": abs(item.amount),
            "count": abs(-item.count), "off": abs(half) > 1, "listed": item.kind.is_in(["a", "b", "c"]),
            "one": item.amount.is_in([D("-1.50")]), "other": ~item.kind.is_in(["a"])})
        total = rsp.output("total", one_row_per=[], columns={
            "size": abs(review.amount.sum()), "sizes": review["size"].sum(), "credit": -review.credit.sum()})
        recipe = rsp.recipe("signs", [review, total])
        self.assertEqual(recipe.hash, SIGNS)
        out = collect(recipe, items="id,kind,amount,count\n1,a,-1.50,2\n2,d,3.00,-4\n3,\\N,\\N,0\n")
        first, second, third = ({n: v for n, v in row.items() if not n.startswith("_")} for row in out["review"])
        self.assertEqual(first, {"kind": "a", "amount": D("-1.50"), "credit": D("1.50"), "size": D("1.50"), "count": 2,
                                 "off": True, "listed": True, "one": True, "other": False})
        self.assertEqual(second, {"kind": "d", "amount": D("3.00"), "credit": D("-3.00"), "size": D("3.00"), "count": 4,
                                  "off": False, "listed": False, "one": False, "other": True})
        self.assertEqual(third, {"kind": None, "amount": None, "credit": None, "size": None, "count": 0,
                                 "off": None, "listed": None, "one": None, "other": None})
        self.assertEqual([out["total"][0][name] for name in ("size", "sizes", "credit")], [D("1.50"), D("4.50"), D("1.50")])
        # A list longer than a document may nest.
        many = one_output(lines, {"id": lines.id, "listed": lines.id.is_in([str(n) for n in range(2, 1002)])})
        self.assertEqual(column(collect(many, lines=LINES)["out"], "listed"), [False, True, True, True])
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={"sku": lines.sku, "size": abs(price.price)})
        with self.assertRaisesRegex(TypeError, "comes from a lookup"):
            review["size"].sum()

    def test_division(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        item = rsp.source("items", Signed)
        review = rsp.output("review", one_row_per=item, columns={
            "kind": item.kind, "amount": item.amount, "count": item.count,
            "each": item.amount.divide(item.count.to_decimal(), scale=4, on_zero="null"),
            "half": item.amount.divide(2, scale=2), "up": item.amount.divide(D("0.7"), scale=0, rounding="away_from_zero"),
            "whole": item.count.divide(3, scale=3), "part": rsp.constant(1).divide(item.count, scale=2, on_zero="null")})
        total = rsp.output("total", one_row_per=[], columns={
            "mean": review.amount.sum().divide(rsp.count(review.amount).to_decimal(), scale=2),
            "share": review.amount.sum(where=review.kind == "a").divide(review.amount.sum(), scale=4),
            "halves": review.half.sum()})
        recipe = rsp.recipe("quotients", [review, total])
        self.assertEqual(recipe.hash, QUOTIENTS)
        out = collect(recipe, items="id,kind,amount,count\n1,a,-1.50,2\n2,d,3.00,-4\n3,\\N,\\N,0\n4,d,1.00,0\n")
        rows = [[row[n] for n in ("each", "half", "up", "whole", "part")] for row in out["review"]]
        self.assertEqual([[None if v is None else str(v) for v in row] for row in rows], [
            ["-0.7500", "-0.75", "-3", "0.667", "0.50"],
            ["-0.7500", "1.50", "5", "-1.333", "-0.25"],
            [None, None, None, "0.000", None],
            [None, "0.50", "2", "0.000", None]])
        self.assertEqual({row["_status"] for row in out["review"]}, {"matched"})
        self.assertEqual([out["total"][0][name] for name in ("mean", "share", "halves")], [D("0.83"), D("-0.6000"), D("1.25")])
        # A lookup's value repeats, so it has no total of its own unless the row's value is over it.
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "units": lines.quantity.divide(price.price, scale=2),
            "rate": price.price.divide(lines.quantity, scale=2), "inverse": rsp.constant(D(1)).divide(price.price, scale=2)})
        review.units.sum()
        for name in ("rate", "inverse"):
            with self.assertRaisesRegex(TypeError, "comes from a lookup"):
                review[name].sum()
        zero = one_output(lines, {"over": lines.quantity.divide(0, scale=2)})
        with self.assertRaises(rsp.IresiphiError) as raised:
            collect(zero, lines=LINES)
        self.assertEqual(raised.exception.code, "DIVISION_BY_ZERO")
        self.assertIn("over: a divisor is zero (lines record 2)", str(raised.exception))
        self.assertIn("on_zero", str(raised.exception))

    def test_text(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        item = rsp.source("items", Signed)
        review = rsp.output("review", one_row_per=item, columns={
            "clean": item.kind.trim().upper(), "lower": item.kind.lower(),
            "first": item.kind.trim().slice(0, 2), "last": item.kind.slice(-2), "most": item.kind.slice(1, -1),
            "region": item.kind.part("-", 0).trim(), "number": item.kind.part("-", 1),
            "plain": item.kind.replace("-", "").replace(" ", ""),
            "before": item.id.pad_start(4, "0"), "after": item.id.pad_end(3, "."),
            "key": rsp.join_text([item.id, item.count.to_text(), "x"], "/"), "both": rsp.join_text([item.id, item.kind]),
            "filled": rsp.join_text([item.id, rsp.coalesce(item.kind, "")], ":")})
        recipe = rsp.recipe("texts", [review, rsp.output("total", one_row_per=review.clean, columns={"rows": rsp.count(review)})])
        self.assertEqual(recipe.hash, TEXTS)
        out = collect(recipe, items="id,kind,amount,count\n1,eu-10 ,1,2\n2,EU-10,1,-4\n3,\\N,1,0\n4,us,1,0\n")
        rows = [[value for name, value in row.items() if not name.startswith("_")] for row in out["review"]]
        self.assertEqual(rows, [
            ["EU-10", "eu-10 ", "eu", "0 ", "u-10", "eu", "10 ", "eu10", "0001", "1..", "1/2/x", "1eu-10 ", "1:eu-10 "],
            ["EU-10", "eu-10", "EU", "10", "U-1", "EU", "10", "EU10", "0002", "2..", "2/-4/x", "2EU-10", "2:EU-10"],
            [None, None, None, None, None, None, None, None, "0003", "3..", "3/0/x", None, "3:"],
            ["US", "us", "us", "us", "", "us", None, "us", "0004", "4..", "4/0/x", "4us", "4:us"]])
        self.assertEqual({row["clean"]: row["rows"] for row in out["total"]}, {"EU-10": 2, None: 1, "US": 1})

    def test_windows_and_percentiles(self):
        base = rsp.output("base", one_row_per=lines, columns={
            "id": lines.id, "sku": lines.sku, "quantity": lines.quantity,
        })
        ranked = rsp.window("ranked", over=base, columns={
            "position": {"function": "row_number", "partition_by": ["sku"],
                         "order_by": [{"field": "quantity", "descending": True}]},
            "running": {"function": "running_sum", "partition_by": ["sku"],
                        "order_by": [{"field": "quantity", "descending": True}], "value": "quantity"},
        })
        stats = rsp.output("stats", one_row_per=ranked.sku, columns={
            "median": ranked.quantity.median(scale=2),
            "p75": ranked.quantity.percentile("0.75", scale=2),
        })
        recipe = rsp.recipe("window statistics", [base, ranked, stats])
        self.assertEqual(recipe.hash, "fb5878375855d71afc1586441ea3d1360b4f0e291b4090f57905932a9b4a6bd1")
        rows = collect(recipe, lines=LINES)
        self.assertEqual([row["position"] for row in rows["ranked"]], [2, 1, 1, 1])
        self.assertEqual([row["running"] for row in rows["ranked"]], [D("5"), D("3"), D("1"), D("5")])
        by_sku = {row["sku"]: row for row in rows["stats"]}
        self.assertEqual((by_sku["A"]["median"], by_sku["A"]["p75"]), (D("2.50"), D("2.75")))
        with self.assertRaises(TypeError):
            ranked.running.sum()

    def test_graduated(self):
        class Band(rsp.Record, identity="id"):
            id = rsp.text()
            sku = rsp.text()
            lower = rsp.decimal()
            upper = rsp.decimal(nullable=True)
            rate = rsp.decimal()

        bands = rsp.source("bands", Band)
        band = lines.details(bands, on={"sku": lines.sku})
        charge = rsp.graduated(lines.quantity, lower=band.lower, upper=band.upper,
                               rate=band.rate, bounds="half_open", scale=2)
        review = rsp.output("review", one_row_per=lines, columns={"id": lines.id, "charge": charge})
        recipe = rsp.recipe("graduated charges", review)
        self.assertEqual(recipe.hash, "05f4fe1b191da37da526eea240ad3bc625957c29792a88cac9b40c582cf2f190")
        rows = collect(recipe, lines=LINES, bands="id,sku,lower,upper,rate\n1,A,0,2,5\n2,A,2,\\N,3\n")["review"]
        self.assertEqual([row["charge"] for row in rows], [D("10.00"), D("13.00"), None, None])

    def test_regex(self):
        class Item(rsp.Record, identity="id"):
            id = rsp.text()
            code = rsp.text(nullable=True)

        items = rsp.source("items", Item)
        pattern = r"([A-Z]+)-([0-9]+)"
        recipe = rsp.recipe("regex", rsp.output("out", one_row_per=items, columns={
            "matches": items.code.regex_match(pattern),
            "suffix": items.code.regex_extract(pattern, 2),
            "clean": items.code.regex_replace(pattern, "X"),
        }))
        self.assertEqual(recipe.hash, "5b2649876f68f35e6129430babc1577e656d54386dd1ae8af13ce526a877b887")
        rows = collect(recipe, items="id,code\n1,EU-10 US-20\n2,other\n3,\\N\n")["out"]
        self.assertEqual([(row["matches"], row["suffix"], row["clean"]) for row in rows], [
            (True, "10", "X US-20"), (False, None, "other"), (None, None, None),
        ])
        with self.assertRaisesRegex(rsp.IresiphiError, "regular expression"):
            rsp.recipe("bad", rsp.output("out", one_row_per=items, columns={
                "matches": items.code.regex_match("["),
            }))

    def test_timestamps(self):
        class Event(rsp.Record, identity="id"):
            id = rsp.text()
            at = rsp.timestamp(nullable=True)

        events = rsp.source("events", Event)
        zone = "America/New_York"
        recipe = rsp.recipe("timestamps", rsp.output("out", one_row_per=events, columns={
            "day": events.at.to_date(zone),
            "hour": events.at.hour(zone),
            "instant": events.at.add_seconds(1).to_text(),
        }))
        self.assertEqual(recipe.hash, "f874b67347ae1c9cffd7b65b60ba73d7fa279fb9728588581f537d10fe1b4be7")
        rows = collect(recipe, events=(
            "id,at\n"
            "leap,2024-03-01T00:00:00.123456789Z\n"
            "before,2024-03-10T01:59:59-05:00\n"
            "after,2024-03-10T03:00:00-04:00\n"
            "missing,\\N\n"
        ))["out"]
        self.assertEqual([(row["day"], row["hour"], row["instant"]) for row in rows], [
            (datetime.date(2024, 2, 29), 19, "2024-03-01T00:00:01.123456789Z"),
            (datetime.date(2024, 3, 10), 1, "2024-03-10T07:00:00Z"),
            (datetime.date(2024, 3, 10), 3, "2024-03-10T07:00:01Z"),
            (None, None, None),
        ])

        self.assertEqual(
            rsp.from_tagged({"kind": "timestamp", "value": "2024-03-01T00:00:00.123456789Z"}),
            "2024-03-01T00:00:00.123456789Z",
        )
        with self.assertRaisesRegex(rsp.IresiphiError, "timestamp"):
            collect(recipe, events="id,at\nbad,2024-03-10T02:30:00\n")

    def test_dates(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "due": lines.sold.add_days(30), "terms": lines.sold.add_days(lines.quantity.to_integer()),
            "month": lines.sold.add_months(1), "back": lines.sold.add_months(-1),
            "held": lines.sold.days_since(price.start), "left": price.end.days_since(lines.sold),
            "since": lines.sold.days_since(datetime.date(2026, 1, 31))})
        recipe = rsp.recipe("dates", [review, rsp.output("total", one_row_per=[], columns={
            "held": review.held.average(scale=1), "due": review.due.max()})])
        self.assertEqual(recipe.hash, DATES)
        out = collect(recipe, prices=PRICES,
                      lines="id,sku,quantity,sold\n1,A,2,2026-01-31\n2,A,3,2026-03-31\n3,Z,1,2024-02-29\n")
        day = datetime.date.fromisoformat
        self.assertEqual([[row[n] for n in ("due", "terms", "month", "back", "held", "left", "since")] for row in out["review"]], [
            [day("2026-03-02"), day("2026-02-02"), day("2026-02-28"), day("2025-12-31"), 30, 1, 0],
            [day("2026-04-30"), day("2026-04-03"), day("2026-04-30"), day("2026-02-28"), 58, None, 59],
            [day("2024-03-30"), day("2024-03-01"), day("2024-03-29"), day("2024-01-29"), None, None, -702]])
        self.assertEqual([out["total"][0][n] for n in ("held", "due")], [D("44.0"), day("2026-04-30")])
        # The days between two looked-up dates repeat, as the dates do.
        rates = rsp.output("rates", one_row_per=lines, columns={"length": price.end.days_since(price.start)})
        with self.assertRaisesRegex(TypeError, "comes from a lookup"):
            rates.length.sum()
        with self.assertRaises(rsp.IresiphiError) as raised:
            collect(one_output(lines, {"late": lines.sold.add_days(9999999)}), lines=LINES)
        self.assertEqual(raised.exception.code, "DATE_OUT_OF_RANGE")

    def test_calculated_keys(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        price = lines.lookup(prices, on=[(prices.sku.trim().upper(), lines.sku.trim().upper())],
                             when=rsp.valid_on(lines.sold, prices.start, prices.end))
        reason = price.lookup(reasons, on=[("code", rsp.join_text([price.id.slice(0, 1), price.sku.trim().lower()], "-"))])
        refund = lines.details(refunds, on=[(refunds.line.part("/", 0), lines.id)])
        recipe = rsp.recipe("keys", rsp.output("out", one_row_per=lines, columns={
            "price": price.price, "label": reason.label, "refunded": refund.amount.sum()}))
        self.assertEqual(recipe.hash, KEYS)
        reason_step = next(step for step in json.loads(recipe.canonical_json())["relationships"] if step["to"] == "reasons")
        # The second lookup's key is read from the rows it starts at, and a plain field stays a name.
        self.assertEqual(reason_step["from_keys"][0]["values"][0]["expr"],
                         {"op": "field", "source": "prices", "field": "id", "path": []})
        self.assertEqual(reason_step["to_keys"], ["code"])
        out = collect(recipe, lines="id,sku,quantity,sold\n1, a,2,2026-01-10\n2,A ,3,2026-02-10\n3,Z,1,2026-02-10\n",
                      prices="id,sku,price,start,end\np1,A\t,10.00,2026-01-01,2026-02-01\nq2,a,12.50,2026-02-01,\\N\n",
                      reasons="code,label\np-a,first\nq-a,second\n",
                      refunds="id,line,reason,amount\nr1,1/a,x,2.00\nr2,1/b,x,1.50\nr3,2,x,4.00\n")["out"]
        self.assertEqual(column(out, "price"), [D("10.00"), D("12.50"), None])
        self.assertEqual(column(out, "label"), ["first", "second", None])
        self.assertEqual(column(out, "refunded"), [D("3.50"), D("4.00"), None])

    def test_averages_and_distinct_counts(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        refund = lines.details(refunds, on={"line": lines.id})
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "refund": refund.amount.average(scale=2),
            "reasons": refund.reason.count_distinct(),
            "large": refund.amount.average(scale=1, where=refund.amount > D("1.75"))})
        by_sku = rsp.output("by_sku", one_row_per=[review.sku], columns={
            "refund": review.refund.average(scale=3), "quantity": review.quantity.average(scale=1),
            "reasons": review.reasons.count_distinct(), "each": review.reasons.average(scale=2)})
        recipe = rsp.recipe("means", [review, by_sku])
        self.assertEqual(recipe.hash, MEANS)
        out = collect(recipe, lines=LINES, refunds=REFUNDS)
        self.assertEqual([[row[n] for n in ("refund", "reasons", "large")] for row in out["review"]],
                         [[D("1.75"), 2, D("2.0")], [D("4.00"), 1, D("4.0")], [None, 0, None], [None, 0, None]])
        self.assertEqual([[row[n] for n in ("sku", "refund", "quantity", "reasons", "each")] for row in out["by_sku"]],
                         [["A", D("2.875"), D("2.5"), 2, D("1.50")], ["B", None, D("1.0"), 1, D("0.00")],
                          ["Z", None, D("5.0"), 1, D("0.00")]])
        # An average is a sum over a count, so a reviewer reads it as one.
        measures = json.loads(recipe.canonical_json())["outputs"][0]
        self.assertEqual(sorted((m["name"], m["function"]) for m in measures["aggregates"]), [
            ("count(quantity)", "count_non_null"), ("count(reasons)", "count_non_null"), ("count(refund)", "count_non_null"),
            ("reasons", "count_distinct"), ("sum(quantity)", "sum"), ("sum(reasons)", "sum"), ("sum(refund)", "sum")])
        self.assertEqual(str(review.refund.average(scale=3)), "review.refund.average(scale=3)")
        self.assertEqual(str(refund.reason.count_distinct()), "refunds.reason.count_distinct()")
        with self.assertRaisesRegex(TypeError, "refunds.reason is text, not a number to average"):
            refund.reason.average(scale=2)
        with self.assertRaisesRegex(TypeError, "nothing to total"):
            lines.sku.count_distinct()
        # Counting the values a lookup repeats adds nothing up, so it is allowed.
        price = priced()
        rates = rsp.output("rates", one_row_per=lines, columns={"rate": price.price})
        rates.rate.count_distinct()
        with self.assertRaisesRegex(TypeError, "comes from a lookup"):
            rates.rate.average(scale=2)

    def test_an_exact_half_away_from_zero(self):
        item = rsp.source("items", Signed)
        mode = "half_away_from_zero"
        review = rsp.output("review", one_row_per=item, columns={
            "amount": item.amount, "rounded": item.amount.round(2, mode), "tenth": item.amount.divide(10, 2, mode)})
        total = rsp.output("total", one_row_per=[], columns={
            "average": review.amount.average(2, mode), "middle": review.amount.median(scale=2, rounding=mode)})
        out = collect(rsp.recipe("halves", [review, total]),
                      items="id,kind,amount,count\n1,a,0.125,1\n2,a,-0.125,1\n3,a,0.121,1\n4,a,0.25,1\n5,a,-0.25,1\n6,a,0.129,1\n")
        self.assertEqual([str(value) for value in column(out["review"], "rounded")],
                         ["0.13", "-0.13", "0.12", "0.25", "-0.25", "0.13"])
        self.assertEqual([str(value) for value in column(out["review"], "tenth")],
                         ["0.01", "-0.01", "0.01", "0.03", "-0.03", "0.01"])
        # The mean is 0.25 / 6, and the median is halfway between 0.121 and 0.125.
        self.assertEqual([str(out["total"][0][name]) for name in ("average", "middle")], ["0.04", "0.12"])

    def test_lookup_in_effect_on_a_date(self):
        price = priced()
        out = collect(one_output(lines, {
            "price": price.price,
            "known": rsp.coalesce(price.price, 0),
            "missing": price.price.is_null(),
            "cost": (lines.quantity * price.price).round(2),
            "cost_up": (lines.quantity * price.price).round(2, "away_from_zero"),
        }), lines=LINES, prices=PRICES)["out"]
        self.assertEqual(column(out, "price"), [D("10.00"), D("12.50"), D("0.125"), None])
        self.assertEqual(column(out, "known"), [D("10.00"), D("12.50"), D("0.125"), D(0)])
        self.assertEqual(column(out, "missing"), [False, False, False, True])
        self.assertEqual(column(out, "cost"), [D("20.00"), D("37.50"), D("0.12"), None])
        self.assertEqual(column(out, "cost_up")[2], D("0.13"))
        self.assertEqual(column(out, "_status"), ["matched"] * 3 + ["unmatched"])

    def test_lookup_from_a_looked_up_row(self):
        refund = refunds
        line = refund.lookup(lines, on={"id": refund.line})
        price = line.lookup(prices, on={"sku": line.sku}, when=rsp.valid_on(line.sold, prices.start, prices.end))
        out = collect(one_output(refund, {"id": refund.id, "sku": line.sku, "price": price.price}),
                      lines=LINES, prices=PRICES, refunds=REFUNDS)["out"]
        self.assertEqual(column(out, "price"), [D("10.00"), D("10.00"), D("12.50")])

    def test_two_lookups_of_one_target(self):
        class Move(rsp.Record, identity="id"):
            id = rsp.text()
            origin = rsp.text()
            destination = rsp.text()

        class Place(rsp.Record, identity="code"):
            code = rsp.text()
            city = rsp.text()

        moves, places = rsp.source("moves", Move), rsp.source("places", Place)
        origin = moves.lookup(places, name="origin", on={"code": moves.origin})
        destination = moves.lookup(places, name="destination", on={"code": moves.destination})
        out = collect(one_output(moves, {"from": origin.city, "to": destination.city}),
                      moves="id,origin,destination\n1,x,y\n", places="code,city\nx,Perth\ny,Hobart\n")["out"]
        self.assertEqual([out[0]["from"], out[0]["to"]], ["Perth", "Hobart"])

    def test_lookup_in_two_ranges(self):
        class Band(rsp.Record, identity="id"):
            id = rsp.text()
            low = rsp.decimal()
            high = rsp.decimal(nullable=True)
            first = rsp.integer()
            last = rsp.integer()

        class Parcel(rsp.Record, identity="id"):
            id = rsp.text()
            weight = rsp.decimal()
            zone = rsp.integer()

        parcels, bands = rsp.source("parcels", Parcel), rsp.source("bands", Band)
        band = parcels.lookup(bands, on={}, when=[
            rsp.in_range(parcels.weight * D("0.5"), bands.low, bands.high),
            rsp.in_range(parcels.zone, bands.first, bands.last, "inclusive"),
        ])
        out = collect(one_output(parcels, {"band": band.id}), parcels="id,weight,zone\n1,10,2\n2,20,2\n3,2,9\n",
                      bands="id,low,high,first,last\na,0,10,1,2\nb,10,\\N,1,2\n")["out"]
        self.assertEqual(column(out, "band"), ["a", "b", None])

    def test_lookup_on_a_calculated_date_without_equality_keys(self):
        price = lines.lookup(prices, on={}, when=rsp.valid_on(lines.sold.add_days(1), prices.start, prices.end))
        out = collect(one_output(lines, {"price": price.price}),
                      lines="id,sku,quantity,sold\n1,A,2,2026-01-31\n",
                      prices="id,sku,price,start,end\n1,A,10,2026-01-01,2026-02-01\n2,A,20,2026-02-01,\\N\n")["out"]
        self.assertEqual(column(out, "price"), [D("20")])

    def test_details(self):
        refund = lines.details(refunds, on={"line": lines.id})
        out = collect(one_output(lines, {
            "refunds": rsp.count(refund),
            "damaged": rsp.count(refund, where=refund.reason == "d"),
            "reasons": rsp.count(refund.reason),
            "total": refund.amount.sum(),
            "late": refund.amount.sum(where=refund.reason == "l"),
            "least": refund.amount.min(),
            "most": refund.amount.max(),
            "net": lines.quantity - rsp.coalesce(refund.amount.sum(), 0),
            "doubled": (refund.amount * 2).sum(),
            "late_doubled": (refund.amount * 2).sum(where=refund.reason == "l"),
            "worst": rsp.case(refund.reason == "d", refund.amount, otherwise=D("0.00")).max(),
        }), lines=LINES, refunds=REFUNDS)["out"]
        self.assertEqual({k: v for k, v in out[0].items() if not k.startswith("_")}, {
            "refunds": 2, "damaged": 1, "reasons": 2, "total": D("3.50"), "late": D("2.00"),
            "least": D("1.50"), "most": D("2.00"), "net": D("-1.50"),
            "doubled": D("7.00"), "late_doubled": D("4.00"), "worst": D("1.50")})
        self.assertEqual(column(out, "refunds"), [2, 1, 0, 0])

    def test_one_row_per_detail(self):
        refund = lines.details(refunds, on={"line": lines.id})
        reason = refund.lookup(reasons, on={"code": refund.reason})
        out = collect(one_output(refund, {"id": refund.id, "why": reason.label, "amount": refund.amount}),
                      lines=LINES, refunds=REFUNDS, reasons=REASONS)["out"]
        self.assertEqual(column(out, "why"), ["damaged", "late", "damaged"])

    def test_detail_parent_is_independent_of_other_outputs(self):
        refund = lines.details(refunds, on={"line": lines.id})
        review = rsp.output("refund_review", one_row_per=refund,
                            columns={"id": refund.id, "amount": refund.amount})
        total = rsp.output("total", one_row_per=[], columns={
            "matched": review.amount.sum(where=rsp.status(review) == "matched")})
        by_reason = reasons.details(refunds, on={"reason": reasons.code})
        reason_total = rsp.output("by_reason", one_row_per=reasons,
                                  columns={"total": by_reason.amount.sum()})
        with tempfile.TemporaryDirectory() as folder:
            bindings = {}
            for name, csv in {"lines": LINES, "refunds": REFUNDS + "r4,9,d,10.00\n",
                              "reasons": REASONS}.items():
                path = Path(folder) / f"{name}.csv"
                path.write_text(csv)
                bindings[name] = rsp.csv(path)

            def run(outputs, names):
                with rsp.run(rsp.recipe("refunds", outputs), {n: bindings[n] for n in names}) as result:
                    return (list(result.rows("refund_review")), list(result.rows("total")),
                            [d for d in result.diagnostics if d["code"] == "ORPHAN_DETAIL"])

            rows, totals, warnings = run([review, total], ["lines", "refunds"])
            self.assertEqual(column(rows, "_status"), ["matched", "matched", "matched", "unmatched"])
            self.assertEqual(totals[0]["matched"], D("7.50"))
            self.assertEqual(len(warnings), 1)
            self.assertEqual(run([review, total, reason_total], bindings), (rows, totals, warnings))

    def test_eligible_and_filter(self):
        price = priced()
        out = collect(one_output(
            lines, {"id": lines.id, "price": price.price},
            eligible=lines.quantity < 5, filter=(price.price > 1) & (rsp.status() == "matched"),
        ), lines=LINES, prices=PRICES)["out"]
        self.assertEqual(column(out, "id"), ["1", "2"])

    def test_unique(self):
        checked = rsp.source("lines", Line, unique={"once_a_day": ["sku", "sold"]})
        out = collect(one_output(checked, {"id": checked.id}),
                      lines=LINES + "5,A,9,2026-01-10\n")["out"]
        self.assertEqual({row["id"] for row in out if row["_status"] == "duplicate"}, {"1", "5"})

    def test_summary(self):
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "price": price.price,
            "cost": lines.quantity * price.price,
        })
        resolved = rsp.status(review) == "matched"
        quantity = review.quantity.sum()
        by_sku = rsp.output("by_sku", one_row_per=review.sku, columns={
            "lines": rsp.count(review),
            "unresolved": rsp.count(review, where=~resolved),
            "quantity": quantity,
            "over": (review.cost - 20).max(where=resolved),
            "priced": rsp.count(review["price"]),
        }, filter=(quantity > 1) & (review.sku != "none"))
        out = collect(rsp.recipe("summary", [review, by_sku]), lines=LINES, prices=PRICES)["by_sku"]
        self.assertEqual([[row[k] for k in ("sku", "lines", "unresolved", "quantity", "over", "priced")]
                          for row in out],
                         [["A", 2, 0, D(5), D("17.50"), 2], ["Z", 1, 1, D(5), None, 0]])
        self.assertEqual(column(out, "_status"), ["matched", "unresolved"])

    def test_sum_a_charge_applied_once_per_line(self):
        rate = priced()
        charge = rate.price + lines.quantity * rate.price
        expected = rsp.case(charge < 40, D("40"), charge)
        review = rsp.output("review", one_row_per=lines, columns={"cost": expected})
        with self.assertRaisesRegex(TypeError, "per_line=True"):
            review.cost.sum()
        total = rsp.output("total", one_row_per=[], columns={"cost": review.cost.sum(per_line=True)})
        self.assertEqual(collect(rsp.recipe("charges", [review, total]), lines=LINES, prices=PRICES)["total"][0]["cost"], D("130.00"))

    def test_summary_calculates_with_totals(self):
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "cost": lines.quantity * price.price,
            "left": lines.quantity - lines.quantity * price.price})
        resolved = rsp.status(review) == "matched"
        by_sku = rsp.output("by_sku", one_row_per=review.sku, columns={
            # The line without a price counts in the total of quantity, and not in the total of left.
            "of_totals": review.quantity.sum() - review.cost.sum(),
            "of_lines": review.left.sum(),
            "resolved": rsp.case(rsp.status() == "matched", review.sku, "some lines did not"),
            "with_where": review.quantity.sum() - review.quantity.sum(where=resolved),
            "kind": "stock",
            "rounded": (review.cost.sum() * D("0.25")).round(1),
        }, filter=review.quantity.sum() + review.quantity.max() > 2)
        self.assertEqual([a["name"] for a in by_sku._declared["aggregates"]],
                         ["of_lines", "sum(quantity)", "sum(cost)", "sum(quantity where)", "max(quantity)"])
        mixed = LINES + "5,A,7,2025-01-10\n"  # before the first price
        out = collect(rsp.recipe("summary", [review, by_sku]), lines=mixed, prices=PRICES)["by_sku"]
        a, z = out
        self.assertEqual((a["of_totals"], a["of_lines"], a["with_where"], a["_status"]),
                         (D("-45.50"), D("-52.50"), D(7), "unresolved"))
        self.assertEqual((a["resolved"], a["kind"], a["rounded"]), ("some lines did not", "stock", D("14.4")))
        self.assertEqual((z["of_totals"], z["of_lines"], z["with_where"]), (None, None, None))
        self.assertNotIn("sum(cost)", a)

    def test_single(self):
        place = refunds.lookup(reasons, on={"code": refunds.reason})
        review = rsp.output("review", one_row_per=refunds, columns={
            "reason": refunds.reason, "label": place.label, "amount": refunds.amount})
        summary = rsp.output("summary", one_row_per=[review.reason], columns={
            "label": review.label.single(), "amount": review.amount.sum()})
        out = collect(rsp.recipe("labels", [summary]), refunds=REFUNDS, reasons=REASONS)["summary"]
        self.assertEqual([(row["label"], row["amount"]) for row in out],
                         [("damaged", D("5.50")), ("late", D("2.00"))])

    def test_summary_of_a_filtered_output_and_of_a_summary(self):
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "cost": lines.quantity * price.price},
            filter=lines.quantity * price.price > 1)
        by_sku = rsp.output("by_sku", one_row_per=review.sku, columns={
            "lines": rsp.count(review), "cost": review.cost.sum()})
        by_lines = rsp.output("by_lines", one_row_per=by_sku.lines, columns={
            "skus": rsp.count(by_sku), "cost": by_sku.cost.sum(),
            "each": rsp.count(by_sku, where=rsp.status(by_sku) == "matched")}, filter=by_sku.cost.sum() > 0)
        # Listed in any order, the recipe makes each output after the one it reads.
        recipe = rsp.recipe("stages", [by_lines, by_sku, review])
        self.assertEqual([o["id"] for o in recipe.to_dict()["outputs"]], ["review", "by_sku", "by_lines"])
        self.assertEqual([o["anchor"] for o in recipe.to_dict()["outputs"]], ["lines", "review", "by_sku"])
        out = collect(recipe, lines=LINES, prices=PRICES)
        self.assertEqual([(row["sku"], row["lines"], row["cost"]) for row in out["by_sku"]], [("A", 2, D("57.50"))])
        self.assertEqual(out["by_lines"], [
            {"lines": 2, "skus": 1, "cost": D("57.50"), "each": 1, "_status": "matched", "_reason": None}])
        # Line 4 has no price, so the filter leaves it out. The run still reports it.
        with tempfile.TemporaryDirectory() as folder:
            files = {"lines": LINES, "prices": PRICES}
            for name, text in files.items():
                Path(folder, f"{name}.csv").write_text(text, encoding="utf-8")
            with rsp.run(recipe, {name: rsp.csv(Path(folder, f"{name}.csv")) for name in files}) as result:
                self.assertEqual(result.status, "succeeded_with_unresolved")
                self.assertEqual(result.manifest["counts"]["review"]["excluded_unresolved_rows"], 1)

    def test_one_row_for_everything(self):
        price = priced()
        review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "cost": lines.quantity * price.price})
        total = rsp.output("total", one_row_per=[], columns={
            "lines": rsp.count(review), "quantity": review.quantity.sum(), "left": 100 - review.quantity.sum()})
        by_sku = rsp.output("by_sku", one_row_per=review.sku, columns={"most": review.quantity.max()})
        skus = rsp.output("skus", one_row_per=[], columns={"skus": rsp.count(by_sku), "most": by_sku.most.max()})
        out = collect(rsp.recipe("totals", [review, total, by_sku, skus]), lines=LINES, prices=PRICES)
        unmatched = "lines_prices unmatched: no candidate with an equal key"
        self.assertEqual(out["total"], [{"lines": 4, "quantity": D(11), "left": D(89), "_status": "unresolved",
                                         "_reason": f"1 of 4 rows: {unmatched}"}])
        self.assertEqual(out["skus"], [{"skus": 3, "most": D(5), "_status": "unresolved",
                                        "_reason": f"1 of 3 groups: {unmatched}"}])

    def test_summary_of_details(self):
        refund = lines.details(refunds, on={"line": lines.id})
        place = refund.lookup(reasons, on={"code": refund.reason})
        each = rsp.output("each", one_row_per=refund, columns={"why": place.label, "amount": refund.amount})
        by_reason = rsp.output("by_reason", one_row_per=each.why, columns={"amount": each.amount.sum()})
        out = collect(rsp.recipe("refunds", [each, by_reason]), lines=LINES, reasons=REASONS,
                      refunds=REFUNDS + "r4,9,l,1.00\n")["by_reason"]
        # The last refund is of a line that does not exist.
        self.assertEqual([(row["why"], row["amount"], row["_status"]) for row in out],
                         [("damaged", D("5.50"), "matched"), ("late", D("3.00"), "unresolved")])


class Populations(unittest.TestCase):
    """A row for every store in every month."""

    class Store(rsp.Record, identity="id"):
        id = rsp.text()
        region = rsp.text()
        size = rsp.integer(nullable=True)

    class StoreMonth(Store):
        month = rsp.month()

    class Sale(rsp.Record, identity="id"):
        id = rsp.text()
        store = rsp.text()
        sold = rsp.date()
        amount = rsp.decimal()

    class Goal(rsp.Record, identity=["region", "month"]):
        region = rsp.text()
        month = rsp.text()
        goal = rsp.decimal()

    FILES = {
        "stores": "id,region,size\ns1,N,1\ns2,N,2\ns3,S,1\n",
        "sales": "id,store,sold,amount\n1,s1,2026-01-31,5.00\n2,s1,2026-02-01,6.00\n3,s2,2026-01-02,7.00\n",
        "goals": "region,month,goal\nN,2026-01,10.00\nN,2026-02,20.00\nS,2026-01,9.00\nS,2026-02,9.00\n",
    }

    def setUp(self):
        self.stores = rsp.source("stores", self.Store)
        self.sales = rsp.source("sales", self.Sale)
        self.goals = rsp.source("goals", self.Goal)

    def test_months_from_a_source_bring_it_into_the_recipe(self):
        calendar = rsp.population("store_months", self.StoreMonth, each=self.stores, months=self.goals.month,
                                  where=self.stores.region == "N")
        sold = calendar.details(self.sales, on={"store": calendar.id},
                                when=rsp.in_month(self.sales.sold, calendar.month), complete=True)
        recipe = one_output(calendar, {
            "id": calendar.id, "month": calendar.month, "sales": sold.amount.sum(), "doubled": (sold.amount * 2).sum()})
        self.assertEqual({s["id"] for s in recipe.to_dict()["sources"]}, {"stores", "sales", "goals"})
        out = collect(recipe, **self.FILES)["out"]
        self.assertEqual([(row["id"], row["month"], row["sales"], row["doubled"]) for row in out], [
            ("s1", "2026-01", D("5.00"), D("10.00")), ("s1", "2026-02", D("6.00"), D("12.00")),
            ("s2", "2026-01", D("7.00"), D("14.00")), ("s2", "2026-02", D(0), D(0))])

    def test_shares_add_up_to_what_was_shared(self):
        calendar = rsp.population("store_months", self.StoreMonth, each=self.stores, months=self.goals.month)
        goal = calendar.lookup(self.goals, on={"region": calendar.region, "month": calendar.month})
        shares = rsp.output("shares", one_row_per=calendar, columns={
            "region": calendar.region, "month": calendar.month, "goal": goal.goal,
            "share": rsp.allocate(goal.goal, by=calendar.size, scale=2, residual="largest_remainder")})
        regions = rsp.output("regions", one_row_per=[shares.region, shares.month], columns={
            "goal": shares.goal.single(), "share": shares.share.sum(),
            "left": shares.goal.single() - shares.share.sum()})
        files = {name: self.FILES[name] for name in ("stores", "goals")}
        out = collect(rsp.recipe("shares", [shares, regions]), **files)["regions"]
        self.assertEqual([(row["region"], row["month"], row["goal"], row["left"]) for row in sorted(out, key=lambda r: r["region"])],
                         [("N", "2026-01", D(10), 0), ("N", "2026-02", D(20), 0),
                          ("S", "2026-01", D(9), 0), ("S", "2026-02", D(9), 0)])
        # The goal is one number however many stores repeat it, and however it is named.
        for value in (shares.goal, shares.goal + 0, regions.goal, regions.goal + 0, regions.left):
            with self.assertRaisesRegex(TypeError, "sum at its original grain"):
                value.sum()
        regions.share.sum()

    def test_allocate(self):
        calendar = rsp.population("store_months", self.StoreMonth, each=self.stores, months=["2026-01"])
        goal = calendar.lookup(self.goals, on={"region": calendar.region, "month": calendar.month})
        share = rsp.allocate(goal.goal, by=calendar.size, scale=2, residual="largest_remainder",
                             among=calendar.id != "s3", null_weight="zero", unallocated="report")
        out = collect(one_output(calendar, {"id": calendar.id, "share": share}, filter=share > 1),
                      **{k: self.FILES[k] for k in ("stores", "goals")})["out"]
        self.assertEqual([(row["id"], row["share"]) for row in out], [("s1", D("3.33")), ("s2", D("6.67"))])


class Layouts(unittest.TestCase):
    class Item(rsp.Record, identity=["order", "id"]):
        order = rsp.text()
        id = rsp.text()
        amount = rsp.decimal("cost")

    def test_paths(self):
        def paths(**layout):
            source = rsp.source("items", self.Item, **layout)
            projection = one_output(source, {"id": source.id}).to_dict()["sources"][0]["projection"]
            return projection.get("array"), {n: f["path"] for n, f in projection["fields"].items()}
        self.assertEqual(paths(), (None, {"order": "order", "id": "id", "amount": "cost"}))
        self.assertEqual(paths(array="/items", header={"order": "/number"}, fields={"amount": "/net/amount"}),
                         ("/items", {"order": "/number", "id": "/id", "amount": "/net/amount"}))

    def test_nested_arrays(self):
        items = rsp.source("items", self.Item, fields={"amount": "/cost"},
                           nested=[("/orders", {"order": "/number"}), ("/items", {})])
        out = collect(one_output(items, {"order": items.order, "amount": items.amount}), items=json.dumps(
            {"orders": [{"number": "o1", "items": [{"id": "1", "cost": "2.50"}, {"id": "2", "cost": "3"}]},
                        {"number": "o2", "items": [{"id": "1", "cost": "4"}]}]}))["out"]
        self.assertEqual([(row["order"], row["amount"]) for row in out],
                         [("o1", D("2.50")), ("o1", D(3)), ("o2", D(4))])

    def test_a_list_of_plain_values(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        class Whole(rsp.Record, identity="number"):
            number = rsp.text(path="")

        class Named(rsp.Record, identity="number"):
            number = rsp.text()
        for record, layout in ((Whole, {"array": ""}), (Named, {"array": "", "fields": {"number": ""}}),
                               (Named, {"nested": [("", {"number": ""})]})):
            with self.subTest(record=record.__name__, layout=layout):
                invoices = rsp.source("invoices", record, **layout)
                recipe = one_output(invoices, {"number": invoices.number})
                self.assertEqual(recipe.hash, WHOLE_ELEMENTS)
                out = collect(recipe, invoices='["INV-1", "INV-2"]')["out"]
                self.assertEqual([(row["number"], row["_status"]) for row in out],
                                 [("INV-1", "matched"), ("INV-2", "matched")])
        # An empty header pointer is kept too, and None still means the field's own name.
        placed = rsp.source("invoices", self.Item, array="/items", header={"order": ""}, fields={"id": None})
        fields = one_output(placed, {"id": placed.id}).to_dict()["sources"][0]["projection"]["fields"]
        self.assertEqual({name: field["path"] for name, field in fields.items()},
                         {"order": "", "id": "/id", "amount": "cost"})

    def test_one_field_in_two_records(self):
        money = rsp.decimal()

        class Charge(rsp.Record, identity="id"):
            id = rsp.text()
            amount = money

        class Credit(rsp.Record, identity="id"):
            id = rsp.text()
            amount = money
        charges, credits = rsp.source("charges", Charge), rsp.source("credits", Credit)
        credit = charges.lookup(credits, on={"id": charges.id})
        out = collect(one_output(charges, {"net": charges.amount - credit.amount}),
                      charges="id,amount\n1,5.00\n", credits="id,amount\n1,1.50\n")["out"]
        self.assertEqual(column(out, "net"), [D("3.50")])



class Stacks(unittest.TestCase):
    """Sources of different layouts made one table, then totalled as one, in one run."""

    CARRIER_A = json.dumps([
        {"carrier": "A", "invoice": "1", "period": "2026-11",
         "lines": [{"line": "1", "charge": "10.00"}, {"line": "2", "charge": "2.50"}]},
        {"carrier": "A", "invoice": "2", "period": "2026-12", "lines": [{"line": "1", "charge": "4.00"}]},
    ])
    # Invoice 1 line 1 has the same keys as carrier A's: both rows stay.
    CARRIER_B = "carrier,invoice,period,line,charge\nB,1,2026-11,1,7.00\nB,7,2026-12,1,3.25\n"

    def test_one_run_over_nested_json_and_flat_csv(self):
        # bindings/node/test/authoring.test.js makes the same recipe and expects the same hash.
        recipe = example("stacked_freight")
        out = collect(recipe, carrier_a=self.CARRIER_A, carrier_b=self.CARRIER_B)
        self.assertEqual([(r["carrier"], r["invoice"], r["line"], r["charge"]) for r in out["lines"]], [
            ("A", "1", "1", D("10.00")), ("A", "1", "2", D("2.50")), ("A", "2", "1", D("4.00")),
            ("B", "1", "1", D("7.00")), ("B", "7", "1", D("3.25"))])
        totals = sorted((r["carrier"], r["period"], r["charge"], r["lines"]) for r in out["by_carrier_period"])
        self.assertEqual(totals, [("A", "2026-11", D("12.50"), 2), ("A", "2026-12", D("4.00"), 1),
                                  ("B", "2026-11", D("7.00"), 1), ("B", "2026-12", D("3.25"), 1)])
        self.assertEqual(recipe.to_dict()["outputs"][2]["stack"], ["b_lines"])

    def test_a_fresh_delivery_runs_with_the_same_hash(self):
        recipe = example("stacked_freight")
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "freight.iresiphi"
            recipe.save(path)
            reopened = rsp.load(path)
        self.assertEqual(reopened.hash, recipe.hash)
        out = collect(reopened, carrier_a=self.CARRIER_A.replace("2026-1", "2027-0"),
                      carrier_b="carrier,invoice,period,line,charge\nB,9,2027-01,1,1.00\n")
        totals = sorted((r["carrier"], r["period"], r["charge"]) for r in out["by_carrier_period"])
        self.assertEqual(totals, [("A", "2027-01", D("12.50")), ("A", "2027-02", D("4.00")), ("B", "2027-01", D("1.00"))])

    def test_mistakes(self):
        items = rsp.source("items", Line)
        first = rsp.output("first", one_row_per=items, columns={"id": items.id, "sku": items.sku})
        other = rsp.output("other", one_row_per=items, columns={"id": items.id, "quantity": items.quantity})
        same = rsp.output("same", one_row_per=items, columns={"id": items.id, "sku": items.quantity})
        with self.assertRaisesRegex(TypeError, "a list of two or more outputs"):
            rsp.stack("all", [first])
        with self.assertRaisesRegex(TypeError, "a list of two or more outputs"):
            rsp.stack("all", first)
        with self.assertRaisesRegex(ValueError, "only one of them has quantity, sku"):
            rsp.stack("all", [first, other])
        with self.assertRaisesRegex(ValueError, "same is listed twice"):
            rsp.stack("all", [first, same, same])
        # Columns of other types are found by the engine, which checks the finished recipe.
        with self.assertRaisesRegex(rsp.IresiphiError, "stacked columns have one type"):
            rsp.recipe("all", [first, same, rsp.stack("all", [first, same])])
        stacked = rsp.stack("all", [first, rsp.output("second", one_row_per=items, columns={
            "id": items.id, "sku": items.sku})])
        with self.assertRaisesRegex(ValueError, "all summarises the rows of first, which the recipe does not make"):
            rsp.recipe("r", [stacked])


class ChainedLookups(unittest.TestCase):
    """Lookups whose keys each read two fields of the lookup before."""

    LENGTH = 14

    class Link(rsp.Record, identity="a"):
        a = rsp.text()
        b = rsp.text()

    def setUp(self):
        self.sources = [rsp.source(f"s{i}", self.Link) for i in range(2 * self.LENGTH + 1)]

    def chain(self, length):
        rows = self.sources[0]
        last = rows.lookup(self.sources[1], on={"a": rows.a}, name="r1")
        for i in range(2, length + 1):
            last = rows.lookup(self.sources[i], on={"a": last.a, "b": last.b}, name=f"r{i}")
        return last

    def calls(self, length, columns, limit=float("inf")):
        """Function calls that building a recipe of `length` lookups makes, at most `limit`.
        Unlike the time it takes, they do not depend on what else the machine does."""
        calls = 0

        def count(_frame, event, _arg):
            nonlocal calls
            calls += event in ("call", "c_call")
            if calls > limit:
                raise AssertionError(f"{length} lookups take more than {limit} calls")

        before = sys.getprofile()
        sys.setprofile(count)
        try:
            recipe = rsp.recipe("x", rsp.output("o", one_row_per=self.sources[0], columns=columns))
        finally:
            sys.setprofile(before)
        self.assertEqual(sorted(found["id"] for found in json.loads(recipe.to_json())["relationships"]),
                         sorted(f"r{i}" for i in range(1, length + 1)))
        return calls

    def builds_in_linear_time(self, columns):
        once = self.calls(self.LENGTH, columns(self.LENGTH))
        self.calls(2 * self.LENGTH, columns(2 * self.LENGTH), limit=5 * once // 2)

    def test_chained_lookups_build_in_linear_time(self):
        self.builds_in_linear_time(lambda length: {"v": self.chain(length).a})

    def test_equal_chains_built_separately_compare_in_linear_time(self):
        self.builds_in_linear_time(lambda length: {"v": self.chain(length).a, "w": self.chain(length).b})


class Mistakes(unittest.TestCase):
    """A mistake fails on the line that holds it, with a message that says what to do."""

    def setUp(self):
        self.price = priced()
        self.refund = lines.details(refunds, on={"line": lines.id})
        self.review = rsp.output("review", one_row_per=lines, columns={
            "sku": lines.sku, "quantity": lines.quantity, "price": self.price.price})

    def fails(self, error, message, mistake):
        with self.assertRaises(error) as caught:
            mistake()
        self.assertIn(message, str(caught.exception))

    def test_names(self):
        self.fails(AttributeError, "Line has no field 'quantty'; did you mean 'quantity'?", lambda: lines.quantty)
        self.fails(AttributeError, "output review has no column 'skuu'; did you mean 'sku'?",
                   lambda: self.review.skuu)
        self.fails(TypeError, "prices has no field 'skuu'; did you mean 'sku'?",
                   lambda: lines.lookup(prices, on={"skuu": lines.sku}))
        self.fails(TypeError, "Line has no field 'qty'", lambda: rsp.source("x", Line, fields={"qty": "/q"}))
        self.fails(TypeError, "X has no field 'idd'", lambda: type("X", (Line,), {}, identity="idd"))
        self.fails(TypeError, "rename the field", lambda: type("X", (rsp.Record,), {"lookup": rsp.text()}))
        self.fails(TypeError, "X needs an identity", lambda: rsp.source("x", type("X", (rsp.Record,), {})))

    def test_one_field_with_two_names(self):
        def chained():
            class Rate(rsp.Record, identity="item"):
                item = rsp.text()
                per_kg = minimum = rsp.decimal()
        self.fails(TypeError, "Rate.minimum is the same field as per_kg", chained)

        def shared():
            money = rsp.decimal()

            class Rate(rsp.Record, identity="item"):
                item = rsp.text()
                per_kg = money
                minimum = money
        self.fails(TypeError, "Rate.minimum is the same field as per_kg", shared)
        rate = type("Rate", (rsp.Record,), {"item": rsp.text(), "per_kg": rsp.decimal()}, identity="item")
        self.fails(TypeError, "Dearer.minimum is the same field as per_kg",
                   lambda: type("Dearer", (rate,), {"minimum": rate.per_kg}))

    def test_a_field_can_have_another_name_in_another_record(self):
        def fee_and_amount(field, other):
            charge = type("Charge", (rsp.Record,), {"id": rsp.text(), "amount": field}, identity="id")
            credit = type("Credit", (rsp.Record,), {"id": rsp.text(), "fee": other(field), "amount": rsp.decimal()},
                          identity="id")
            charges, credits = rsp.source("charges", charge), rsp.source("credits", credit)
            out = collect(one_output(charges, {
                "amount": charges.amount, "fee": charges.lookup(credits, on={"id": charges.id}).fee,
            }), charges="id,amount\n1,5.00\n", credits="id,fee,amount\n1,1.50,9.00\n")["out"]
            return column(out, "amount") + column(out, "fee")
        for other in (lambda field: field, copy.copy, copy.deepcopy, lambda field: pickle.loads(pickle.dumps(field))):
            self.assertEqual(fee_and_amount(rsp.decimal(), other), [D("5.00"), D("1.50")])

    def test_a_field_of_a_refused_record_can_be_used_again(self):
        class Strict(rsp.Record):
            id = rsp.text()

            def __init_subclass__(cls, accepted=False, **given):
                super().__init_subclass__(**given)
                if not accepted:
                    raise TypeError("not accepted")
        field = rsp.decimal()
        self.fails(TypeError, "not accepted", lambda: type("Refused", (Strict,), {"wrong": field}, identity="id"))
        self.fails(TypeError, "no field 'missing'", lambda: type("Refused", (rsp.Record,), {"wrong": field}, identity="missing"))
        accepted = type("Accepted", (Strict,), {"right": field}, identity="id", accepted=True)
        rows = rsp.source("rows", accepted)
        self.assertEqual(column(collect(one_output(rows, {"right": rows.right}), rows="id,right\n1,2.50\n")["out"], "right"),
                         [D("2.50")])

    def test_fields_that_change_places_or_compare_equal(self):
        class Equal(type(rsp.text())):
            def __eq__(self, other):
                return isinstance(other, Equal)

        class Row(rsp.Record, identity="id"):
            id = rsp.text()
            left = Equal("int64")
            right = Equal("int64")

        def read():
            rows = rsp.source("rows", Row)
            out = collect(one_output(rows, {"l": rows.left, "r": rows.right}), rows="id,left,right\nk,1,2\n")["out"]
            return column(out, "l") + column(out, "r")
        self.assertEqual(read(), [1, 2])
        Row.left, Row.right = Row.right, Row.left
        self.assertEqual(read(), [1, 2])
        for name in ("left", "right"):
            getattr(Row, name).__set_name__(Row, name)
        self.assertEqual(read(), [1, 2])

    def test_a_name_that_another_thread_changes_while_a_field_is_read(self):
        class Moving(type(rsp.text())):
            """Takes the name of another record after the first look at it."""
            looks = iter(())

            @property
            def name(self):
                return next(self.looks, "right")

            @name.setter
            def name(self, name):
                pass
        row = type("Row", (rsp.Record,), {"id": rsp.text(), "left": Moving("int64"), "right": rsp.integer()}, identity="id")
        rows = rsp.source("rows", row)
        row.left.looks = iter(["left"])
        self.assertEqual(str(rows.left), "rows.left")
        self.assertEqual(str(row.left.__get__(rows, None)), "rows.left")

    def test_a_field_from_a_plain_class(self):
        class Priced:
            amount = rsp.decimal()

        class Base(rsp.Record, identity="id"):
            id = rsp.text()
            amount = rsp.decimal()

        class Row(Priced, Base):
            pass
        rows = rsp.source("rows", Row)
        self.assertEqual(column(collect(one_output(rows, {"amount": rows.amount}), rows="id,amount\n1,2.50\n")["out"], "amount"),
                         [D("2.50")])

    def test_a_kind_of_field_keeps_what_it_adds(self):
        class Labelled(type(rsp.text())):
            labels = ()

            def __set_name__(self, owner, name):
                super().__set_name__(owner, name)
                self.labels = [*self.labels, name]
        declared = type("Item", (rsp.Record,), {"code": Labelled("string")}, identity="code").code
        for copied in (copy.copy(declared), copy.deepcopy(declared)):
            self.assertEqual((type(copied), copied.labels), (Labelled, ["code"]))

    def test_a_field_without_parentheses(self):
        for name in ("text", "decimal", "integer", "boolean", "date", "timestamp", "month", "period"):
            with self.subTest(name):
                self.fails(TypeError, f"X.rate is the function {name}; call it, as in rate = rsp.{name}()",
                           lambda: type("X", (rsp.Record,), {"rate": getattr(rsp, name)}))

    def test_windows(self):
        order = [{"field": "quantity"}]

        def window(**definition):
            return rsp.window("ranked", over=self.review, columns={"n": definition})
        self.fails(TypeError, "window ranked: column 'n' needs a function", lambda: window(order_by=order))
        self.fails(TypeError, "window ranked: column 'n' takes a dictionary",
                   lambda: rsp.window("ranked", over=self.review, columns={"n": "row_number"}))
        for function in ("lag", "lead", "running_sum", "running_min", "running_max"):
            self.fails(TypeError, f"window ranked: column 'n' needs a value, the column that {function} reads",
                       lambda: window(function=function, order_by=order))
        for extra in ({}, {"value": "quantity"}):
            self.fails(TypeError, "window ranked: column 'n' has no function 'row_numbr'; use one of row_number",
                       lambda: window(function="row_numbr", order_by=order, **extra))
        self.fails(TypeError, "window ranked: column 'n' takes the name of a column as its value",
                   lambda: window(function="lag", order_by=order, value=self.review.quantity))
        self.fails(KeyError, "window ranked: column 'n': output review has no column 'quantty'; did you mean 'quantity'?",
                   lambda: window(function="lag", order_by=order, value="quantty"))
        self.fails(TypeError, "window ranked: column 'n' has no function review.quantity; use one of",
                   lambda: window(function=self.review.quantity, order_by=order))
        for function in ("rank", "lag"):
            self.fails(TypeError, "window ranked: column 'n' needs an order",
                       lambda: window(function=function, **({} if function == "rank" else {"value": "quantity"})))
        self.fails(TypeError, "window ranked: column 'quantity' is already in review",
                   lambda: rsp.window("ranked", over=self.review, columns={"quantity": {"function": "rank", "order_by": order}}))
        empty = rsp.output("empty", one_row_per=lines, columns={})
        self.fails(TypeError, "window ranked: column 'n' takes the name of a column as its value",
                   lambda: rsp.window("ranked", over=empty, columns={"n": {"function": "lag", "value": 42, "order_by": order}}))
        for function in ("row_number", "rank", "dense_rank", "running_count"):
            ranked = window(function=function, order_by=order)
            recipe = rsp.recipe("ranked", [self.review, ranked])
            self.assertEqual(column(collect(recipe, lines=LINES, prices=PRICES)["ranked"], "n"), [2, 3, 1, 4])
            again = rsp.window("again", over=ranked, columns={"m": {"function": "row_number", "order_by": order}})
            for value in (ranked.n, ranked.n + 1, again.n, again.m):
                self.fails(TypeError, f"{value} comes from a window", value.max)
        # What the message says to do instead.
        total = rsp.output("total", one_row_per=[], columns={"quantity": ranked.quantity.sum(), "n": rsp.count(ranked)})
        out = collect(rsp.recipe("total", [self.review, ranked, total]), lines=LINES, prices=PRICES)["total"]
        self.assertEqual([(row["quantity"], row["n"]) for row in out], [(D(11), 4)])
        self.fails(TypeError, "comes from a lookup", ranked.price.sum)

    def test_expressions(self):
        self.fails(TypeError, "lines.quantity is decimal, but lines.sku is text",
                   lambda: lines.quantity * lines.sku)
        self.fails(TypeError, "lines.sku is text, not a number", lambda: lines.sku + 1)
        self.fails(TypeError, ".to_decimal()", lambda: lines.quantity * lines.id.to_integer())
        self.fails(TypeError, 'the float 1.1 is not exact; write Decimal("1.1")', lambda: lines.quantity * 1.1)
        self.fails(TypeError, "cannot stand in a recipe: naive datetime has no time zone",
                   lambda: lines.sold == datetime.datetime(2026, 1, 1))
        self.fails(TypeError, "put each comparison in parentheses, as in (a > 1) & (b > 1)",
                   lambda: lines.quantity > 1 & lines.quantity)
        self.fails(TypeError, "put each comparison in parentheses", lambda: lines.quantity > 1 | lines.quantity)
        self.fails(TypeError, "join conditions with & and |",
                   lambda: lines.quantity > 1 and lines.quantity < 5)
        self.fails(TypeError, "parentheses", lambda: (lines.quantity > 1) & lines.sku)
        self.fails(TypeError, "lines.sku.is_null()", lambda: lines.sku == None)  # noqa: E711
        self.fails(TypeError, "write lines.quantity.divide(2, scale=2)", lambda: lines.quantity / 2)
        self.fails(TypeError, 'write constant(Decimal("1")).divide(lines.quantity, scale=2)', lambda: 1 / lines.quantity)
        self.fails(TypeError, "'scale'", lambda: lines.quantity.divide(2))
        self.fails(TypeError, "lines.sku is text, not a number", lambda: lines.sku.divide(2, scale=2))
        self.fails(TypeError, "is not exact", lambda: lines.quantity.divide(0.5, scale=2))
        self.fails(TypeError, "convert the integer with .to_decimal()",
                   lambda: lines.quantity.divide(lines.id.to_integer(), scale=2))
        self.fails(ValueError, "from 0 to 38, not 39", lambda: lines.quantity.divide(2, scale=39))
        self.fails(ValueError, "from 0 to 38, not 2.5", lambda: lines.quantity.round(2.5))
        self.fails(ValueError, "no rounding 'half_up'", lambda: lines.quantity.divide(2, scale=2, rounding="half_up"))
        self.fails(ValueError, "on_zero is", lambda: lines.quantity.divide(2, scale=2, on_zero=0))
        self.fails(TypeError, "lines.sku is text, not a number", lambda: -lines.sku)
        self.fails(TypeError, "cannot write abs(lines.sku)", lambda: abs(lines.sku))
        self.fails(TypeError, "ask for one of several values with .is_in([...])", lambda: lines.sku in ["A", "B"])
        self.fails(TypeError, "write .is_in(['A'])", lambda: lines.sku.is_in("A"))
        self.fails(TypeError, "needs at least one value", lambda: lines.sku.is_in([]))
        self.fails(TypeError, "lines.sku is text, but 1 is integer", lambda: lines.sku.is_in(["A", 1]))
        self.fails(TypeError, "cannot write lines.quantity.trim(): lines.quantity is decimal, not text; convert it with .to_text()",
                   lambda: lines.quantity.trim())
        self.fails(TypeError, "start is a whole number of characters, not '1'", lambda: lines.sku.slice("1"))
        self.fails(TypeError, "end is a whole number of characters, not 1.5", lambda: lines.sku.slice(0, 1.5))
        self.fails(TypeError, "index is the whole number of a part", lambda: lines.sku.part("-", None))
        self.fails(TypeError, "separator is text written in the recipe", lambda: lines.sku.part(lines.id, 0))
        self.fails(ValueError, "old needs at least one character", lambda: lines.sku.replace("", "x"))
        self.fails(TypeError, "cannot write lines.sku.add_days(...): lines.sku is text, not a date; convert text with .to_date()",
                   lambda: lines.sku.add_days(1))
        self.fails(TypeError, "cannot write lines.sku.days_since(...): lines.sku is text, not a date",
                   lambda: lines.sku.days_since(lines.sold))
        self.fails(TypeError, "lines.sku is text", lambda: lines.sold.days_since(lines.sku))
        self.fails(TypeError, "days is a whole number or an integer value, not 1.5", lambda: lines.sold.add_days(1.5))
        self.fails(TypeError, "months is a whole number or an integer value, not True", lambda: lines.sold.add_months(True))
        self.fails(TypeError, "days is a whole number, and lines.quantity is decimal; convert it with .to_integer()",
                   lambda: lines.sold.add_days(lines.quantity))
        self.fails(TypeError, "use .add_days(), .add_months() or .days_since()", lambda: lines.sold - lines.sold)
        self.fails(ValueError, "fill is one character, not '00'", lambda: lines.sku.pad_start(4, "00"))
        self.fails(ValueError, "from 1 to 1000, not 0", lambda: lines.sku.pad_end(0, "0"))
        self.fails(TypeError, "lines.quantity is decimal; convert it with .to_text()",
                   lambda: rsp.join_text([lines.sku, lines.quantity]))
        self.fails(TypeError, "takes a list of values", lambda: rsp.join_text(lines.sku, "-"))
        self.fails(TypeError, "needs at least one value", lambda: rsp.join_text([]))
        self.fails(TypeError, "match them with .lookup()", lambda: rsp.join_text([lines.sku, prices.sku]))
        self.fails(TypeError, "only a decimal is rounded", lambda: lines.sku.round(2))
        self.fails(TypeError, "case() needs values of one type", lambda: rsp.case(lines.sku == "A", lines.sku, 1))

    def test_rows(self):
        other = rsp.source("others", Line)
        self.fails(TypeError, "the other of each others row; match them with .lookup(), and read others.quantity from the rows",
                   lambda: lines.quantity + other.quantity)
        self.fails(TypeError, "total refunds.amount first, such as refunds.amount.sum()",
                   lambda: lines.quantity + self.refund.amount)
        self.fails(TypeError, "total them with .sum()", lambda: one_output(lines, {"x": self.refund.amount}))
        self.fails(TypeError, "this output has one row per lines row",
                   lambda: one_output(lines, {"x": other.quantity}))
        self.fails(TypeError, "nothing to total", lambda: lines.quantity.sum())
        reason = self.refund.lookup(reasons, on={"code": self.refund.reason})
        self.fails(TypeError, "reads a lookup or another total; make an output with one_row_per the refunds source",
                   lambda: rsp.coalesce(reason.label, self.refund.reason).max())
        self.fails(TypeError, "reads a lookup or another total",
                   lambda: self.refund.amount.sum(where=reason.label == "late"))
        self.fails(TypeError, "where reads lines.sku", lambda: self.refund.amount.sum(where=lines.sku == "A"))
        self.fails(TypeError, "count() takes", lambda: rsp.count(lines))
        self.fails(TypeError, "pass the rows it was looked up from", lambda: one_output(self.price, {}))
        self.fails(TypeError, "make one row per refunds source row and .lookup() lines",
                   lambda: one_output(self.refund, {"sku": lines.sku}))
        self.fails(TypeError, "Line is their class", lambda: one_output(Line, {}))
        self.fails(TypeError, "review is an output. To summarise it, give one_row_per some of its columns, such as review.sku",
                   lambda: one_output(self.review, {}))
        self.fails(TypeError, 'columns takes a dictionary such as {"name": rows.field}, not [lines.sku]',
                   lambda: one_output(lines, [lines.sku]))
        self.fails(TypeError, "takes rows that source() returned, not 'lines'", lambda: one_output("lines", {}))
        self.fails(TypeError, "Price is their class", lambda: lines.lookup(Price, on={"sku": lines.sku}))
        self.fails(TypeError, "sku is read from the record class", lambda: one_output(lines, {"sku": Line.sku}))
        self.fails(TypeError, "eligible is decided before any lookup",
                   lambda: one_output(lines, {}, eligible=self.price.price > 1))

    def test_relationships(self):
        self.fails(TypeError, "lines.quantity is decimal",
                   lambda: lines.lookup(prices, on={"sku": lines.quantity}))
        self.fails(TypeError, "'A' is a constant", lambda: lines.lookup(prices, on={"sku": "A"}))
        self.fails(TypeError, "reads none", lambda: lines.lookup(prices, on={"sku": rsp.constant("A")}))
        self.fails(TypeError, "valid_on(): calculate the value from fields of lines",
                   lambda: lines.lookup(prices, on={"sku": lines.sku}, when=rsp.valid_on(
                       rsp.coalesce(self.price.start, lines.sold).add_days(1), prices.start, prices.end)))
        self.fails(TypeError, "on[prices.sku.trim()]: prices.sku is not a value of <Line rows of lines>",
                   lambda: lines.lookup(prices, on=[(prices.sku.trim(), prices.sku)]))
        self.fails(TypeError, "lines.sku.trim() is not a value of <Price rows of prices>",
                   lambda: lines.lookup(prices, on=[(lines.sku.trim(), lines.sku)]))
        self.fails(TypeError, "is not a value of <Price rows of lines_prices>",
                   lambda: self.price.lookup(reasons, on={"code": lines.sku.trim()}))
        self.fails(TypeError, "calculated from one row's fields, and refunds.amount.sum().to_text() reads more",
                   lambda: lines.lookup(prices, on={"sku": self.refund.amount.sum().to_text()}))
        self.fails(TypeError, "and lines.sku is not a pair", lambda: lines.lookup(prices, on=[lines.sku]))
        self.fails(TypeError, 'on takes a dictionary such as {"<field of prices>": lines.<field>}, not \'sku\'',
                   lambda: lines.lookup(prices, on="sku"))
        self.fails(TypeError, "fields are given by name, and lines.sku is not a name",
                   lambda: lines.lookup(prices, on={lines.sku: prices.sku}))
        self.fails(TypeError, "on must say which", lambda: lines.lookup(prices, on={}))
        self.fails(TypeError, "must be a field of prices itself", lambda: lines.lookup(
            prices, on={"sku": lines.sku}, when=rsp.valid_on(lines.sold, self.price.start, self.price.end)))
        self.fails(TypeError, "pass what source() returned", lambda: lines.lookup(self.price, on={"sku": lines.sku}))
        self.fails(TypeError, "complete applies to the rows of a population",
                   lambda: lines.details(refunds, on={"line": lines.id}, complete=True))
        undated = lines.lookup(prices, on={"sku": lines.sku})
        self.fails(ValueError, "two different relationships are called 'lines_prices'",
                   lambda: one_output(lines, {"dated": self.price.price, "undated": undated.price}))
        self.fails(ValueError, "two different sources are called 'lines'",
                   lambda: rsp.recipe("x", [self.review, rsp.output(
                       "y", one_row_per=rsp.source("lines", Line), columns={"a": "b"})]))

    def test_summaries(self):
        review, by_sku = self.review, rsp.output(
            "by_sku", one_row_per=self.review.sku, columns={"lines": rsp.count(self.review)})

        def summary(columns, rows=review, **options):
            return rsp.output("x", one_row_per=rows.sku, columns=columns, **options)
        self.fails(TypeError, "q: review.quantity has many values for each row; total it",
                   lambda: summary({"q": review.quantity}))
        self.fails(TypeError, "has many values", lambda: summary({"q": review.quantity.sum() - review.quantity}))
        self.fails(TypeError, "x totals nothing", lambda: summary({"q": "none"}))
        for total in (review.price.sum, (review.price + review.quantity).sum):
            self.fails(TypeError, "per_line=True", total)
        self.fails(TypeError, "read the one value they share with .single()", review.price.max)
        self.fails(TypeError, "status is read by where= and filter=", lambda: rsp.status(review).max())
        self.fails(TypeError, "columns of one earlier output",
                   lambda: rsp.output("x", one_row_per=rsp.status(review), columns={"n": rsp.count(review)}))
        self.fails(TypeError, "x totals nothing; give it a column such as count(by_sku)", lambda: summary({}, by_sku))
        self.fails(TypeError, "x totals nothing; give it a column such as count(lines)",
                   lambda: rsp.output("x", one_row_per=[], columns={"n": 1}))
        self.fails(TypeError, "has many values", lambda: rsp.output("x", one_row_per=[], columns={"n": review.sku}))
        self.fails(TypeError, "is not read from review", lambda: rsp.output(
            "x", one_row_per=[], columns={"n": rsp.count(review), "m": rsp.count(by_sku)}))
        self.fails(TypeError, "or columns of one earlier output",
                   lambda: rsp.output("x", one_row_per=[], columns={"sku": lines.sku}))
        again = summary({"skus": rsp.count(by_sku)}, by_sku)
        last = rsp.output("last", one_row_per=again.skus, columns={"n": rsp.count(again)})
        self.fails(ValueError, "last summarises the rows of x, which the recipe does not make; write "
                               "recipe('all', [review, by_sku, x, last])", lambda: rsp.recipe("all", [review, last]))
        other = rsp.output("by_sku", one_row_per=review.sku, columns={"n": rsp.count(review)})
        self.fails(ValueError, "x summarises another output called 'by_sku' than this recipe has",
                   lambda: rsp.recipe("all", [other, again]))
        self.fails(ValueError, "sku is already a column", lambda: summary({"sku": rsp.count(review)}))
        self.fails(TypeError, "has many values", lambda: summary({"n": rsp.count(review)}, filter=review.quantity > 1))
        self.fails(TypeError, "only filter can read it", lambda: one_output(lines, {"s": rsp.status()}))

    def test_populations(self):
        store, month = Populations.Store, Populations.StoreMonth
        stores, goals = rsp.source("stores", store), rsp.source("goals", Populations.Goal)
        self.fails(TypeError, "month = month()", lambda: rsp.population("p", store, each=stores, months=["2026-01"]))
        calendar = rsp.population("p", month, each=stores, months=["2026-01"])
        goal = calendar.lookup(goals, on={"region": calendar.region, "month": calendar.month})
        share = rsp.allocate(goal.goal, by=calendar.size, scale=2, residual="report")
        self.fails(TypeError, "an allocation is a column by itself",
                   lambda: one_output(calendar, {"x": rsp.coalesce(share, 0)}))
        self.fails(TypeError, "population(where=...)",
                   lambda: one_output(calendar, {"x": calendar.id}, eligible=calendar.region == "N"))
        self.fails(TypeError, "read through one lookup",
                   lambda: rsp.allocate(calendar.size, by=calendar.size, scale=2, residual="report"))


if __name__ == "__main__":
    unittest.main()
