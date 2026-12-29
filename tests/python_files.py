"""Naming a run's files, what a run may then read and write, and reading its rows."""
import contextlib
import difflib
import hashlib
import importlib
import importlib.util
import io
import json
import os
import re
import sqlite3
import tempfile
import unittest
from datetime import date
from decimal import Decimal
from pathlib import Path

import iresiphi as rsp

import python_support as support


class Item(rsp.Record, identity="id"):
    id = rsp.text()
    amount = rsp.decimal(nullable=True)


items = rsp.source("items", Item)
recipe = rsp.recipe("Items", rsp.output("out", one_row_per=items, columns={"id": items.id, "amount": items.amount}))
CSV = "id,amount\n1,1.50\n2,\\N\n"


def installed(*libraries):
    """Whether every one is there. One that is there and does not import fails its test."""
    return all(importlib.util.find_spec(library) for library in libraries)


class Files(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.items = self.write("items.csv", CSV)
        self.files = {"items": rsp.csv(self.items)}

    def write(self, name, text):
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        return path

    def amounts(self, file, policy=None):
        with rsp.run(recipe, {"items": file}, policy) as result:
            return [row["amount"] for row in result.rows("out")]

    def refused(self, code, call, *args, **options):
        with self.assertRaises(rsp.IresiphiError) as raised:
            call(*args, **options)
        self.assertEqual(raised.exception.code, code, str(raised.exception))
        self.assertNotIn(str(self.root), str(raised.exception))
        return str(raised.exception)

    def test_json_presence_across_records(self):
        listed = rsp.source("items", Item, array="")
        base = rsp.recipe("items", rsp.output("out", one_row_per=listed, columns={"amount": listed.amount}))
        for adapter, places in ((rsp.json, (True, False)), (rsp.ndjson, (False,))):
            for memory in places:
                def file(rows):
                    text = json.dumps(rows) if adapter is rsp.json else "\n".join(map(json.dumps, rows))
                    return text.encode() if memory else self.write("items.json", text)

                def check(rows, expected, path="/amount", **options):
                    doc = json.loads(base.to_json())
                    doc["sources"][0]["projection"]["fields"]["amount"]["path"] = path
                    r = rsp.Recipe.from_json(json.dumps(doc))
                    files = {"items": adapter(file(rows), **options)}
                    if isinstance(expected, str):
                        destination = self.root / "refused"
                        self.refused(expected, rsp.run, r, files, destination=destination)
                        self.assertFalse(destination.exists())
                        self.assertFalse(r.validate(files, data_checks="full")["valid"])
                    else:
                        with rsp.run(r, files) as run:
                            self.assertEqual([row["amount"] for row in run.rows("out")], expected)

                missing = [{"id": "1"}]
                check([], [])
                check(missing, "INVALID_PROJECTION")
                # The second input alone supplies the field. The first is complete
                # before the next one starts and must not trigger an early refusal.
                first = file(missing)
                if not memory:
                    first = first.replace(self.root / "first.json")
                last = file([{"id": "2", "amount": 3}])
                with rsp.run(base, {"items": adapter([first, last])}) as result:
                    self.assertEqual([row["amount"] for row in result.rows("out")], [None, Decimal(3)])
                check([{"id": "1"}, {"id": None}], "NULL_REQUIRED")
                check([{"id": "1", "amount": None}], [None])
                check(missing + [{"id": "2", "amount": 3}], [None, Decimal(3)])
                check([{"id": "1", "p": None}], [None], "/p/amount")
                check([{"id": "1", "p": {}}], "INVALID_PROJECTION", "/p/amount")
                check(missing, "INVALID_PROJECTION", "/p/amount")
                check([{}], "NULL_REQUIRED")
                check(missing, [None], allow_absent_fields="amount")
                for names in ("unknown", "id", ["amount", "amount"]):
                    check(missing, "INVALID_BINDING", allow_absent_fields=names)

    def test_only_records_supply_inherited_and_header_fields(self):
        listed = rsp.source("items", Item, array="")
        base = rsp.recipe("items", rsp.output("out", one_row_per=listed, columns={"amount": listed.amount}))
        for header in (True, False):
            doc = json.loads(base.to_json())
            projection = doc["sources"][0]["projection"]
            if header:
                projection["array"] = "/children"
                projection["fields"]["amount"]["header"] = True
            else:
                projection["each"] = [{"path": "/children", "inherit": ["amount"]}]
            r = rsp.Recipe.from_json(json.dumps(doc))
            empty = {"amount": 5, "children": []}
            parent = {"children": [{"id": "1"}]}
            for disk in (True, False):
                def inputs(*parents):
                    documents = parents if header else [parents]
                    return rsp.json([self.write(f"{n}.json", json.dumps(value)) if disk
                                     else json.dumps(value).encode() for n, value in enumerate(documents)])

                self.refused("INVALID_PROJECTION", rsp.run, r, {"items": inputs(empty, parent)})
                supplied = {**parent, "amount": None, "children": [{"id": "2"}]}
                with rsp.run(r, {"items": inputs(empty, parent, supplied)}) as run:
                    self.assertEqual([row["amount"] for row in run.rows("out")], [None, None])

    def test_sources_sharing_json_check_fields_separately(self):
        first = rsp.source("first", Item, array="")
        second = rsp.source("second", Item, array="")
        r = rsp.recipe("both", [rsp.output("a", one_row_per=first, columns={"value": first.amount}),
                                rsp.output("b", one_row_per=second, columns={"value": second.amount})])
        doc = json.loads(r.to_json())
        doc["sources"][1]["projection"]["fields"]["amount"]["path"] = "/other"
        shared = rsp.json(b'[{"id":"1","amount":1}]')
        message = self.refused("INVALID_PROJECTION", rsp.run, rsp.Recipe.from_json(json.dumps(doc)),
                               {"first": shared, "second": shared})
        self.assertIn("/other", message)
        self.assertIn("second", message)

    def test_date_range_in_sources(self):
        class Event(rsp.Record, identity="id"):
            id = rsp.text()
            day = rsp.date()

        events = rsp.source("events", Event, array="")
        lines = rsp.source("events", Event)
        for adapter in (rsp.json, rsp.ndjson, rsp.csv, rsp.sqlite, rsp.xlsx):
            source = events if adapter == rsp.json else lines
            r = rsp.recipe("dates", rsp.output("days", one_row_per=source, columns={"day": source.day}))
            for text, expected in (("0001-01-01", date.min), ("9999-12-31", date.max),
                                   ("2000-02-29", date(2000, 2, 29)), ("1900-02-29", None),
                                   ("0000-01-01", None), ("10000-01-01", None)):
                for custom in (False, True):
                    day = "/".join(reversed(text.split("-"))) if custom else text
                    options = {"date_format": "DD/MM/YYYY"} if custom else {}
                    row = {"id": "a", "day": day}
                    data = json.dumps([row] if adapter == rsp.json else row)
                    if adapter == rsp.csv:
                        data = f"id,day\na,{day}\n"
                    if adapter is rsp.sqlite:
                        if custom:
                            continue  # SQLite has no date format option.
                        database = self.root / "events.db"
                        with contextlib.closing(sqlite3.connect(database)) as connection:
                            connection.execute("DROP TABLE IF EXISTS events")
                            connection.execute("CREATE TABLE events (id TEXT, day TEXT)")
                            connection.execute("INSERT INTO events VALUES (?, ?)", ("a", day))
                            connection.commit()
                        files = {"events": rsp.sqlite(database, table="events")}
                    elif adapter is rsp.xlsx:
                        support.workbook(self.root / "events.xlsx", [("id", "day"), ("a", day)])
                        files = {"events": rsp.xlsx(self.root / "events.xlsx", sheet="Review", **options)}
                    else:
                        files = {"events": adapter(self.write("events", data), **options)}
                    if expected:
                        with rsp.run(r, files) as result:
                            self.assertEqual(next(result.rows("days"))["day"], expected)
                        continue
                    for show in (False, True):
                        policy = rsp.policy(diagnostic_values=show)
                        report = r.validate(files, policy, data_checks="full")
                        errors = [c["diagnostic"]["code"] for c in report["checks"] if c["diagnostic"]]
                        self.assertIn("INVALID_VALUE", errors)
                        destination = self.root / "failed"
                        self.refused("INVALID_VALUE", rsp.run, r, files, policy, destination=destination)
                        self.assertFalse(destination.exists())

    def test_summary_order_survives_each_bundle_format(self):
        lines = rsp.output("lines", one_row_per=items, columns={"z": items.id, "a": items.amount})
        total = lines.a.sum()
        summary = rsp.output("summary", one_row_per=lines.z, columns={
            "double": total + total, "number": rsp.count(lines), "tot": total})
        r = rsp.recipe("ordered", [lines, summary])
        expected = ["z", "double", "number", "tot", "_status", "_reason"]
        with rsp.run(r, self.files) as result:
            rows = list(result.rows("summary"))
            self.assertEqual(list(rows[0]), expected)
            self.assertEqual(rows[0]["double"], Decimal("3.00"))
        for fmt in ("csv", "arrow", "parquet"):
            folder = self.root / fmt
            with rsp.run(r, self.files, destination=folder, bundle_format=fmt):
                pass
            got = rsp.read_bundle(folder)["summary"]
            self.assertEqual(list(got[0]), expected)
            self.assertEqual(got, rows)
        written = json.loads(r.to_json())
        self.assertEqual(written["outputs"][-1]["column_order"], ["double", "number", "tot"])
        written["outputs"][-1]["aggregates"][0]["hidden"] = True
        hidden = written["outputs"][-1]["aggregates"][0]["name"]
        self.assertIn(hidden, written["outputs"][-1]["column_order"])
        self.refused("INVALID_OUTPUT", rsp.Recipe.from_json, json.dumps(written))
        for order in (["number"], ["double", "number", "number"], ["double", "number", "other"]):
            doc = json.loads(r.to_json())
            doc["outputs"][-1]["column_order"] = order
            self.refused("INVALID_OUTPUT", rsp.Recipe.from_json, json.dumps(doc))

    def test_a_recipe_without_a_column_order_keeps_its_own(self):
        lines = rsp.output("lines", one_row_per=items, columns={"z": items.id, "a": items.amount})
        total = lines.a.sum()
        summary = rsp.output("summary", one_row_per=[lines.z, lines.a], columns={
            "tot": total, "number": rsp.count(lines), "double": total + total})
        r = rsp.recipe("ordered", [lines, summary])
        document = json.loads(r.to_json())
        self.assertNotIn("column_order", document["outputs"][-1])
        with rsp.Recipe.from_json(json.dumps(document)) as opened:
            self.assertEqual(opened.hash, r.hash)
        folder = self.root / "kept"
        with rsp.run(r, self.files, destination=folder):
            pass
        stored = json.loads((folder / "schema.json").read_text())
        columns = [column["name"] for column in stored["tables"]["summary"]["columns"]]
        self.assertEqual(columns, ["z", "a", "tot", "number", "double", "_status", "_reason"])
        self.assertEqual(list(rsp.read_bundle(folder)["summary"][0]), columns)

    def test_blank_lines_and_boolean_spelling(self):
        class Flag(rsp.Record, identity="id"):
            id = rsp.text()
            active = rsp.boolean()

        flags = rsp.source("flags", Flag)
        r = rsp.recipe("flags", rsp.output("out", one_row_per=flags, columns={"active": flags.active}))
        for end in ("", "\n"):
            path = self.write("flags.csv", "id,active\na,true\nb,false" + end)
            with rsp.run(r, {"flags": rsp.csv(path)}) as run:
                self.assertEqual([row["active"] for row in run.rows("out")], [True, False])
            for bad in ("a,True", "b,FALSE", "\na,true"):
                self.write("flags.csv", "id,active\n" + bad + end)
                with self.assertRaises(rsp.IresiphiError):
                    rsp.run(r, {"flags": rsp.csv(path)})
            line = '{"id":"1","amount":null}'
            self.assertEqual(self.amounts(rsp.ndjson(self.write("rows", line + "\n\n" + end))), [None])
            for bad in ("\n" + line, line + "\n\n" + line):
                self.refused("INVALID_JSON", self.amounts, rsp.ndjson(self.write("rows", bad + end)))

    def test_each_file_type(self):
        self.assertEqual(self.amounts(rsp.csv(self.items)), [Decimal("1.50"), None])
        self.assertEqual(self.amounts(rsp.csv(self.write("a.txt", "id;amount\n'1';1.50\n2;-\n"),
                                              delimiter=";", quote="'", null_tokens="-")), [Decimal("1.50"), None])
        self.assertEqual(self.amounts(rsp.csv(self.write("blank.csv", "id,amount\n1,1.50\n2,\n"))), [Decimal("1.50"), None])
        listed = rsp.source("items", Item, array="")
        with rsp.run(rsp.recipe("x", rsp.output("out", one_row_per=listed, columns={"amount": listed.amount})),
                     {"items": rsp.json(self.write("a.json", '[{"id":"1","amount":"1.50"}]'))}) as result:
            self.assertEqual([row["amount"] for row in result.rows("out")], [Decimal("1.50")])
        self.assertIn('array=""', self.refused("INVALID_PROJECTION", self.amounts, rsp.json(self.root / "a.json")))
        lines = self.write("a.ndjson", '{"id":"1","amount":1.50}\n{"id":"2","amount":null}\n')
        self.assertEqual(self.amounts(rsp.ndjson(lines)), [Decimal("1.50"), None])
        with rsp.run(rsp.recipe("x", rsp.output("out", one_row_per=listed, columns={"amount": listed.amount})),
                     {"items": rsp.ndjson(lines)}) as result:
            self.assertEqual([row["amount"] for row in result.rows("out")], [Decimal("1.50"), None])
        self.assertIn("read it as ndjson", self.refused(
            "INVALID_JSON", rsp.run, rsp.recipe("x", rsp.output("out", one_row_per=listed, columns={"id": listed.id})),
            {"items": rsp.json(lines)}))
        self.assertIn("line 2 is blank", self.refused(
            "INVALID_JSON", self.amounts, rsp.ndjson(self.write("b.ndjson", '{"id":"1"}\n\n{"id":"2"}'))))
        database = self.root / "a.sqlite"
        with contextlib.closing(sqlite3.connect(database)) as connection:
            connection.execute("create table stock (id text, amount text)")
            connection.execute("insert into stock values ('1', '1.50')")
            connection.commit()
        self.assertEqual(self.amounts(rsp.sqlite(database, table="stock")), [Decimal("1.50")])

    def test_columnar_sources_produce_the_csv_result(self):
        if not installed("pyarrow"):
            self.skipTest("columnar dataframe coverage requires PyArrow")
        import pyarrow as pa
        import pyarrow.parquet as pq

        def rows(binding, policy=None):
            with rsp.run(recipe, {"items": binding}, policy) as result:
                return list(result.rows("out"))

        table = pa.table({"amount": pa.array([Decimal("1.50"), None]), "id": ["1", "2"]})
        expected = rows(rsp.csv(self.items))
        path = self.root / "stock.parquet"
        pq.write_table(table, path, row_group_size=1)
        self.assertEqual(rows(rsp.parquet(path)), expected)
        stream = self.root / "stock.arrows"
        with pa.OSFile(str(stream), "wb") as sink, pa.ipc.new_stream(sink, table.schema) as writer:
            writer.write_table(table, max_chunksize=1)
        self.assertEqual(rows(rsp.arrow(stream)), expected)

        with rsp.arrow_table(table, directory=self.root) as binding:
            self.assertEqual(rows(binding, rsp.policy(read_roots=[self.root])), expected)
            snapshot = Path(binding["path"])
        self.assertFalse(snapshot.exists())

    # One test for each library, so that a missing one is reported as a skip.
    def test_a_pandas_frame_produces_the_csv_result(self):
        self.check_frame("pandas", lambda pandas, table: table.to_pandas())

    def test_a_polars_frame_produces_the_csv_result(self):
        self.check_frame("polars", lambda polars, table: polars.from_arrow(table))

    def check_frame(self, module, frame):
        if not installed("pyarrow", module):
            self.skipTest(f"{module} frame coverage requires PyArrow and {module}")
        import pyarrow as pa
        library = importlib.import_module(module)
        table = pa.table({"amount": pa.array([Decimal("1.50"), None]), "id": ["1", "2"]})
        with (rsp.arrow_table(frame(library, table)) as binding,
              rsp.run(recipe, {"items": binding}) as result,
              rsp.run(recipe, self.files) as expected):
            self.assertEqual(list(result.rows("out")), list(expected.rows("out")))

    def test_postgres_rows_match_the_same_csv_recipe(self):
        socket = os.environ.get("IRESIPHI_TEST_POSTGRES_SOCKET")
        if socket is None:
            self.skipTest("set IRESIPHI_TEST_POSTGRES_SOCKET to the fixture server socket")

        class BookedItem(rsp.Record, identity="id"):
            id = rsp.integer()
            amount = rsp.decimal(nullable=True)
            booked = rsp.date()
            active = rsp.boolean()

        booked = rsp.source("items", BookedItem)
        review = rsp.recipe("Booked items", rsp.output(
            "out", one_row_per=booked, columns={"id": booked.id, "amount": booked.amount,
                                              "booked": booked.booked, "active": booked.active}))
        csv = self.write("booked.csv", "id,amount,booked,active\n2,1.50,2026-12-17,true\n10,\\N,2026-12-18,false\n")
        binding = rsp.postgres(socket, database="iresiphi_test", user="iresiphi_reader", table="items")

        def rows(file, policy=None):
            with rsp.run(review, {"items": file}, policy) as result:
                return list(result.rows("out"))

        expected = rows(rsp.csv(csv))
        self.assertTrue(review.validate({"items": binding})["valid"])
        self.assertEqual(rows(binding), expected)
        self.assertEqual(rows(binding, rsp.policy(read_roots=[socket])), expected)
        self.refused("POLICY_DENIED", rows, binding, rsp.policy(read_roots=[self.root]))
        self.refused("RESOURCE_LIMIT", rows, binding, rsp.policy(limits={"field_bytes": 2}))
        self.assertEqual(rows(binding)[0]["amount"].as_tuple(), Decimal("1.50").as_tuple())

        class Role(rsp.Record, identity="limit"):
            limit = rsp.integer("rolconnlimit")

        role = rsp.source("roles", Role)
        denied = rsp.recipe("Roles", rsp.output("out", one_row_per=role, columns={"limit": role.limit}))
        private = rsp.postgres(socket, database="iresiphi_test", user="iresiphi_reader",
                               schema="pg_catalog", table="pg_authid")
        self.assertFalse(denied.validate({"roles": private})["valid"])

        try:
            import pyarrow as pa
            import pyarrow.parquet as pq
        except ImportError:
            return
        table = pa.table({"id": [2, 10], "amount": [Decimal("1.50"), None],
                          "booked": [date(2026, 12, 17), date(2026, 12, 18)],
                          "active": [True, False]})
        path = self.root / "booked.parquet"
        pq.write_table(table, path)
        self.assertEqual(rows(rsp.parquet(path)), expected)
        with rsp.arrow_table(table) as file:
            self.assertEqual(rows(file), expected)

    def test_dates_and_numbers_written_another_way(self):
        class Sale(rsp.Record, identity="id"):
            id = rsp.text()
            sold = rsp.date()
            amount = rsp.decimal()

        def read(file, **source):
            sales = rsp.source("sales", Sale, **source)
            out = rsp.output("out", one_row_per=sales, columns={"sold": sales.sold, "amount": sales.amount})
            with rsp.run(rsp.recipe("Sales", out), {"sales": file}) as result:
                return [tuple(row[name] for name in ("sold", "amount")) for row in result.rows("out")]

        formats = {"date_format": "DD/MM/YYYY",
                   "number_format": {"thousands": ",", "symbol": "$", "negative": "brackets"}}
        row = '{"id":"1","sold":"31/12/2026","amount":"($1,234.50)"}'
        expected = [(date(2026, 12, 31), Decimal("-1234.50"))]
        text = self.write("sales.csv", 'id,sold,amount\n1,31/12/2026,"($1,234.50)"\n')
        self.assertEqual(read(rsp.csv(text, **formats)), expected)
        self.assertEqual(read(rsp.json(self.write("sales.json", f"[{row}]"), **formats), array=""), expected)
        self.assertEqual(read(rsp.ndjson(self.write("sales.ndjson", row), **formats)), expected)
        by_field = {"date_format": {"sold": "DD/MM/YYYY"}, "number_format": {"amount": formats["number_format"]}}
        self.assertEqual(read(rsp.csv(text, **by_field)), expected)
        self.assertEqual(rsp.xlsx("a.xlsx", sheet="S", **formats)["settings"], {"sheet": "S", "header_row": 1, **formats})
        self.assertIn("number_format", self.refused("INVALID_DECIMAL", read, rsp.csv(text)))
        self.assertIn("date_format", self.refused(
            "INVALID_VALUE", read, rsp.csv(text, number_format=formats["number_format"])))
        self.assertIn("date written MM/DD/YYYY", self.refused(
            "INVALID_VALUE", read, rsp.csv(text, **{**formats, "date_format": "MM/DD/YYYY"})))
        self.assertIn("stands for nothing", self.refused("INVALID_BINDING", read, rsp.csv(text, date_format="%d/%m/%Y")))

    def test_a_file_that_is_not_only_records(self):
        path = self.root / "sales.csv"
        path.write_bytes("Sales\nid,amount\né,1.50\nTotal,1.50\n\nPrinted on Monday\n".encode("cp1252"))
        layout = {"header_row": 2, "encoding": "windows-1252",
                  "leave_out": {"id": {"equals": ("Total", ""), "starts_with": "Printed"}}}
        with rsp.run(recipe, {"items": rsp.csv(path, **layout)}) as result:
            self.assertEqual([(row["id"], row["amount"]) for row in result.rows("out")], [("é", Decimal("1.50"))])
            read = result.manifest["sources"]["items"]
            self.assertEqual((read["rows"], read["left_out"], read["formats"]["header_row"]), (1, 3, 2))
        self.assertEqual(rsp.csv(path, leave_out={"id": ["a"]})["settings"], {"leave_out": {"id": ["a"]}})
        self.assertEqual(rsp.xlsx("a.xlsx", sheet="S", leave_out={"id": "Total"})["settings"],
                         {"sheet": "S", "header_row": 1, "leave_out": {"id": "Total"}})
        self.assertIn("header_row", self.refused("INVALID_PROJECTION", self.amounts, rsp.csv(path)))
        self.assertIn("encoding", self.refused("INVALID_CSV", self.amounts, rsp.csv(path, header_row=2)))
        self.assertIn("leave_out", self.refused(
            "INVALID_CSV", self.amounts, rsp.csv(path, header_row=2, encoding="windows-1252")))

    def test_several_files_are_one_source(self):
        more = self.write("more.csv", "amount,id\n3.50,3\n")
        both = rsp.csv([self.items, str(more)])
        with rsp.run(recipe, {"items": both}, {"evidence": "full"}) as result:
            self.assertEqual([(row["id"], row["amount"]) for row in result.rows("out")],
                             [("1", Decimal("1.50")), ("2", None), ("3", Decimal("3.50"))])
            self.assertEqual([file["rows"] for file in result.manifest["sources"]["items"]["files"]], [2, 1])
        self.assertTrue(recipe.validate({"items": both})["valid"])
        self.assertEqual(recipe.explain({"items": both})["bound"]["reads"][0]["files"], 2)
        self.assertEqual(self.amounts(rsp.csv(sorted(self.root.glob("*.csv")))), self.amounts(both))
        self.assertEqual(self.amounts(rsp.csv((more,))), [Decimal("3.50")])
        self.assertEqual(rsp.json(["a.json", Path("b.json")])["path"], [os.path.abspath("a.json"), os.path.abspath("b.json")])
        bad = self.write("bad.csv", "id,amount\n4,x\n")
        self.assertIn("file 2, record 2, field amount", self.refused(
            "INVALID_DECIMAL", self.amounts, rsp.csv([self.items, bad])))
        self.assertIn("file 2 is file 1 again", self.refused(
            "INVALID_BINDING", self.amounts, rsp.csv([self.items, self.items])))
        self.assertIn("list of files is empty", self.refused("INVALID_BINDING", self.amounts, rsp.csv([])))

    def test_an_xlsx_sheet(self):
        class Enrichment(rsp.Record, identity="id"):
            id = rsp.text()
            amount = rsp.decimal()

        _, bindings, _ = support.generated(self.root / "generated", 3)
        rows = rsp.source("enrichment", Enrichment)
        sheet = rsp.recipe("x", rsp.output("out", one_row_per=rows, columns={"amount": rows.amount}))
        file = rsp.xlsx(bindings["enrichment"]["path"], sheet="Review")
        with rsp.run(sheet, {"enrichment": file}) as result:
            self.assertEqual(result.row_count("out"), len(list(result.rows("out"))))
            self.assertTrue(all(isinstance(row["amount"], Decimal) for row in result.rows("out")))
        self.assertEqual(rsp.xlsx("a.xlsx", sheet="S", excel_dates="day",
                                  decimal_quantization={"x": {"scale": 2, "rounding": "half_even"}})["settings"],
                         {"sheet": "S", "header_row": 1, "excel_dates": ["day"],
                          "decimal_quantization": {"x": {"scale": 2, "rounding": "half_even"}}})

    def test_a_relative_path_is_taken_from_where_it_was_named(self):
        with contextlib.chdir(self.root):
            file = rsp.csv("items.csv")
        self.assertEqual(self.amounts(file), [Decimal("1.50"), None])

    def test_every_entry_point_needs_no_policy(self):
        self.assertTrue(recipe.validate(self.files, data_checks="full")["valid"])
        self.assertTrue(rsp.validate(recipe, self.files)["valid"])
        self.assertEqual(recipe.explain(self.files), recipe.explain(self.files, rsp.policy([self.root])))
        self.assertTrue(recipe.explain(self.files)["bound"]["feasible"])
        with rsp.ExecutionContext().run(recipe, self.files) as result:
            self.assertEqual(result.row_count("out"), 2)
        pipeline = rsp.plan(recipe, self.files)
        with pipeline.collect() as result:
            self.assertEqual(result.row_count("out"), 2)
        with pipeline.run(self.root / "bundle"):
            self.assertEqual(len(rsp.read_bundle(self.root / "bundle")["out"]), 2)
        self.refused("INVALID_ARGUMENT", recipe.validate, None, rsp.policy())

    def test_data_checks_takes_none_or_full(self):
        for files, policy in ((self.files, rsp.policy([self.root])), (self.files, None), (None, None)):
            with self.assertRaises(rsp.IresiphiError) as raised:
                recipe.validate(files, policy, data_checks="sample")
            self.assertEqual((raised.exception.code, raised.exception.phase), ("UNSUPPORTED_OPERATION", "validation"))
            self.assertIn("data_checks accepts none or full; there is no sampled mode", str(raised.exception))
        self.assertIn("data checks require bindings", self.refused("MISSING_BINDING", recipe.validate, data_checks="full"))

    def test_without_roots_a_run_uses_what_it_names_and_nothing_else(self):
        policy = rsp.policy(limits={"batch_rows": 1})
        with rsp.run(recipe, self.files, policy, destination=self.root / "bundle") as result:
            self.assertEqual(result.status, "succeeded")
            self.assertEqual(result.manifest["policy"]["limits"]["batch_rows"], 1)
        # bindings/node/test/files.test.js expects the same text.
        self.assertEqual(self.refused("SOURCE_ACCESS", rsp.run, recipe, {"items": rsp.csv(self.root / "none.csv")}),
                         "SOURCE_ACCESS [source] source:items: the bound file does not exist\nHow to fix: Bind every source to a readable, stable local file and run again.")
        self.refused("MISSING_BINDING", rsp.run, recipe, {})
        self.assertIn("did you mean items?", self.refused("UNKNOWN_SOURCE", rsp.run, recipe, {"itmes": self.files["items"]}))
        self.assertFalse(recipe.validate({**self.files, "itmes": self.files["items"]})["valid"])
        self.assertIn("csv(path)", self.refused("INVALID_BINDING", rsp.run, recipe, {"items": str(self.items)}))
        unknown = {"items": {**self.files["items"], "adapter": "xml"}}
        for call in (recipe.validate, recipe.explain, lambda files: rsp.run(recipe, files)):
            self.assertIn('there is no adapter "xml"', self.refused("UNSUPPORTED_ADAPTER", call, unknown))

    def test_a_value_that_does_not_fit_is_located_and_shown_only_on_request(self):
        bad = rsp.csv(self.write("bad.csv", "id,amount\n1,1.50\n2,ten\n"))
        # bindings/node/test/files.test.js expects the same text.
        where = "INVALID_DECIMAL [source] source:items: record 3, field amount: expected a decimal number such as 12.50\n"
        fix = "How to fix: Correct the value in the file, or declare the field with the type that the file holds."
        self.assertEqual(self.refused("INVALID_DECIMAL", rsp.run, recipe, {"items": bad}), where + fix)
        self.assertEqual(self.refused("INVALID_DECIMAL", rsp.run, recipe, {"items": bad}, rsp.policy(diagnostic_values=True)),
                         where + 'Found: {"amount":"ten"}\n' + fix)

    def test_bundle_format_belongs_to_the_run(self):
        missing = {"items": rsp.csv(self.root / "missing.csv")}
        for value in (None, "csv", "parquet"):
            self.refused("INVALID_POLICY", rsp.run, recipe, missing, {"output_format": value})

    def test_any_access_list_disables_implicit_access(self):
        self.assertEqual(self.amounts(self.files["items"], {}), [Decimal("1.50"), None])
        for policy in (rsp.policy([]), rsp.policy(self.root, []), rsp.policy(allowed_read_uris=[]),
                       rsp.policy(allowed_output_uris=[]), rsp.policy(allowed_database_targets=[]),
                       rsp.policy(allowed_read_uris=["s3://example/in/"])):
            self.refused("POLICY_DENIED", rsp.run, recipe, self.files, policy,
                         destination=self.root / "denied")
            self.assertFalse((self.root / "denied").exists())

    def test_a_policy_with_roots_decides_alone(self):
        inside = self.root / "allowed"
        inside.mkdir()
        self.refused("POLICY_DENIED", rsp.run, recipe, self.files, rsp.policy(inside))
        self.refused("POLICY_DENIED", rsp.run, recipe, self.files, rsp.policy(self.root, inside),
                     destination=self.root / "bundle")
        self.assertFalse((self.root / "bundle").exists())
        self.assertEqual(self.amounts(rsp.csv(self.items), rsp.policy(self.items)), [Decimal("1.50"), None])
        with self.assertRaisesRegex(ValueError, "output_roots needs read_roots"):
            rsp.policy(output_roots=self.root)

    def test_rows_are_the_batches_in_order(self):
        self.write("items.csv", "id,amount\n" + "".join(f"{i:05d},{i}.10\n" for i in range(9000)))
        with rsp.run(recipe, self.files) as result:
            rows = list(result.rows("out"))
            self.assertEqual(rows, [row for batch in result.batches("out") for row in batch])
            self.assertEqual([len(batch) for batch in result.batches("out")], [8192, 808])
            self.assertEqual((rows[0]["id"], rows[8192]["id"], rows[-1]["amount"]),
                             ("00000", "08192", Decimal("8999.10")))
            iterator = result.rows("out")
            self.assertIs(iter(iterator), iterator)
            first = next(iterator)
            with self.assertRaises(rsp.IresiphiError):
                result.rows("none")
        self.assertEqual(first["id"], "00000")
        with self.assertRaises(rsp.HandleClosedError):
            list(iterator)
        with self.assertRaises(rsp.HandleClosedError):
            result.rows("out")

    def test_rows_that_a_result_does_not_hold(self):
        # bindings/node/test/files.test.js expects the same text.
        with rsp.run(recipe, self.files, destination=self.root / "bundle") as result:
            self.assertEqual(self.refused("OUTPUT_WRITTEN", result.rows, "out"),
                             "OUTPUT_WRITTEN [result] output:out: the rows of out are in the run's destination and not in its result\n"
                             "How to fix: Read them from that directory, with read_bundle in Python or readBundle in TypeScript. "
                             "To have them in the result, run without a destination.")
            self.refused("OUTPUT_WRITTEN", result.row_count, "out")
            self.assertIn("the run has no output ot; did you mean out?", self.refused("UNKNOWN_OUTPUT", result.rows, "ot"))
        with self.assertRaises(rsp.IresiphiError) as failed:
            rsp.run(recipe, {"items": rsp.csv(self.root / "none.csv")})
        self.assertIn("the run did not finish, so it has no rows of out",
                      self.refused("UNKNOWN_OUTPUT", failed.exception.report.rows, "out"))

    def test_evidence_that_a_result_does_not_hold(self):
        # bindings/node/test/files.test.js expects the same text.
        full = rsp.policy(self.root, self.root, evidence="full")
        with rsp.run(recipe, self.files, full) as kept:
            count = kept.evidence_count()
            self.assertEqual((count > 0, len(kept.evidence())), (True, count))
            self.assertEqual((kept.evidence("candidate"), kept.evidence_count("candidate")), ([], 0))
            self.assertIn("'lines' is not primary".replace("'", '"'), self.refused("INVALID_ARGUMENT", kept.evidence, "lines"))
        with rsp.run(recipe, self.files, full, destination=self.root / "bundle") as written:
            self.assertEqual(self.refused("OUTPUT_WRITTEN", written.evidence),
                             "OUTPUT_WRITTEN [result] output:_evidence: the primary evidence is in the run's destination and not in its result\n"
                             "How to fix: Read the table _evidence from that directory, with read_bundle in Python or readBundle in TypeScript. "
                             "To have the evidence in the result, run without a destination.")
            self.refused("OUTPUT_WRITTEN", written.evidence_batches, "detail")
            # Refused even though there is none, so that a first run shows it.
            self.refused("OUTPUT_WRITTEN", written.evidence, "candidate")
            self.assertEqual((written.evidence_count(), written.evidence_count("candidate")), (count, 0))
            self.assertEqual(len(rsp.read_bundle(self.root / "bundle")["_evidence"]), count)
            # The recipe allocates nothing, so there is no such table to point to.
            self.assertEqual((written.evidence("allocation"), written.evidence_count("allocation")), ([], 0))

    def test_inspect_says_how_to_read_a_file(self):
        path = self.write("sales.csv", "id,amount\nA1,\"$1,234.50\"\nA2,($10.00)\nTotal,\n")
        found = rsp.inspect(rsp.csv(path), key="id")
        self.assertEqual((found["adapter"], found["files"]), ("csv", 1))
        table, = found["tables"]
        self.assertEqual((table["rows"], table["key"]["unique"]), (3, True))
        amount = table["columns"][1]["reads_as"][0]
        self.assertEqual((table["columns"][1]["name"], amount["type"]), ("amount", "decimal"))
        note, = table["notes"]
        self.assertEqual((note["code"], note["places"]), ("POSSIBLE_TOTAL", ["record:4"]))
        # What it says is what a run takes.
        file = rsp.csv(path, number_format=amount["number_format"], leave_out={"id": "Total"})
        self.assertEqual(self.amounts(file), [Decimal("1234.50"), Decimal("-10.00")])

        self.assertNotIn("samples", table["columns"][0])
        shown = rsp.inspect(rsp.csv(path), policy=rsp.policy(diagnostic_values=True))
        self.assertEqual(shown["tables"][0]["columns"][0]["samples"], ["A1", "A2", "Total"])
        self.assertIn("did you mean amount?", self.refused("UNKNOWN_COLUMN", rsp.inspect, rsp.csv(path), key=["amuont"]))
        self.refused("SOURCE_ACCESS", rsp.inspect, rsp.csv(self.root / "none.csv"))
        elsewhere = self.root / "elsewhere"
        elsewhere.mkdir()
        self.refused("POLICY_DENIED", rsp.inspect, rsp.csv(path), policy=rsp.policy(read_roots=str(elsewhere)))

    def test_inspect_lists_the_tables_that_a_run_needs_by_name(self):
        path = self.root / "items.sqlite"
        with contextlib.closing(sqlite3.connect(path)) as database:
            database.executescript("CREATE TABLE a (id TEXT, amount TEXT); CREATE TABLE b (n INTEGER); INSERT INTO a VALUES ('1', '1.50')")
        tables = rsp.inspect(rsp.sqlite(path))["tables"]
        self.assertEqual([table["table"] for table in tables], ["a", "b"])
        self.assertIn("inspect it without one", self.refused("INVALID_BINDING", self.amounts, rsp.sqlite(path)))
        self.assertEqual(self.amounts(rsp.sqlite(path, table="a")), [Decimal("1.50")])

    def test_a_database_that_is_being_written_is_refused(self):
        path = self.root / "items.sqlite"
        file = rsp.sqlite(path, table="stock")
        with contextlib.closing(sqlite3.connect(path, isolation_level=None)) as database:
            database.execute("CREATE TABLE stock (id TEXT, amount TEXT, note TEXT)")
            database.execute("BEGIN")
            database.executemany("INSERT INTO stock VALUES (?, '1.50', ?)", ((str(n), "x" * 100) for n in range(5000)))
            database.execute("COMMIT")
            # With few pages in memory, SQLite writes some to the file before the commit.
            database.execute("PRAGMA cache_size = 5")
            before = path.read_bytes()
            database.execute("BEGIN")
            database.execute("UPDATE stock SET amount = '9.99'")
            self.assertNotEqual(path.read_bytes(), before)
            for read in (self.amounts, rsp.inspect):
                self.assertIn("unfinished write", self.refused("INVALID_SQLITE", read, file))
            database.execute("ROLLBACK")
            self.assertEqual(set(self.amounts(file)), {Decimal("1.50")})

    def test_save_makes_a_new_file(self):
        path = self.root / "items.iresiphi"
        recipe.save(path)
        self.assertEqual(rsp.load(path).hash, recipe.hash)
        self.assertNotIn(str(self.root), path.read_text(encoding="utf-8"))
        path.write_text("mine", encoding="utf-8")
        for save in (recipe.save, lambda path: rsp.save(recipe, path)):
            with self.assertRaises(FileExistsError):
                save(path)
        self.assertEqual(path.read_text(encoding="utf-8"), "mine")

    def test_saved_recipes_are_readable_deterministic_and_keep_identity(self):
        first = self.root / "first.iresiphi"
        second = self.root / "second.iresiphi"
        reopened_path = self.root / "reopened.iresiphi"
        recipe.save(first)
        rsp.save(recipe, second)
        saved_bytes = first.read_bytes()
        self.assertEqual(second.read_bytes(), saved_bytes)
        text = saved_bytes.decode("utf-8")
        self.assertTrue(text.endswith("}\n"))
        self.assertIn('\n  "format_version": "0.1",\n', text)
        self.assertEqual(json.loads(text), json.loads(recipe.to_json()))
        canonical = recipe.canonical_json()
        self.assertNotIn("\n", canonical)
        self.assertEqual(hashlib.sha256(canonical.encode("utf-8")).hexdigest(), recipe.hash)

        reopened = rsp.load(first)
        self.assertEqual(reopened.hash, recipe.hash)
        self.assertEqual(reopened.canonical_json(), canonical)
        reopened.save(reopened_path)
        self.assertEqual(reopened_path.read_bytes(), saved_bytes)

        # A compact file written before readable saves still loads with the same hash.
        compact = self.root / "compact.iresiphi"
        compact.write_text(recipe.to_json(), encoding="utf-8")
        self.assertNotIn("\n", compact.read_text(encoding="utf-8"))
        from_compact = rsp.load(compact)
        self.assertEqual(from_compact.hash, recipe.hash)
        self.assertEqual(from_compact.canonical_json(), canonical)

        # Editing a shared rule changes only its own line in the saved file.
        class Rate(rsp.Record, identity="code"):
            code = rsp.text()
            rate = rsp.decimal()

        class Line(rsp.Record, identity="id"):
            id = rsp.text()
            code = rsp.text()
            qty = rsp.decimal()

        lines = rsp.source("lines", Line)
        rates = rsp.source("rates", Rate)

        def build(strict):
            rate = lines.lookup(rates, on={"code": lines.code}, strict=strict)
            detail = rsp.output("detail", one_row_per=lines, columns={"id": lines.id, "charge": lines.qty * rate.rate})
            summary = rsp.output("summary", one_row_per=detail.id, columns={"charge": detail.charge.sum()})
            return rsp.recipe("Shared", [detail, summary])

        before_path = self.root / "before.iresiphi"
        after_path = self.root / "after.iresiphi"
        build(False).save(before_path)
        build(True).save(after_path)
        diff = difflib.unified_diff(
            before_path.read_text(encoding="utf-8").splitlines(),
            after_path.read_text(encoding="utf-8").splitlines(),
            lineterm="",
            n=0,
        )
        changed = [line for line in diff if line.startswith(("+", "-")) and not line.startswith(("+++", "---"))]
        self.assertEqual(changed, ['-      "strict": false', '+      "strict": true'])


if __name__ == "__main__":
    unittest.main()
