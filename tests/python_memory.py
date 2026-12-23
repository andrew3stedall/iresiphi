"""JSON held in memory: the same results as from its file, and no less checking."""
import copy
import json
import tempfile
import unittest
from datetime import datetime
from decimal import Decimal
from pathlib import Path

import iresiphi as rsp


class Goal(rsp.Record, identity=["week", "player", "minute"]):
    week = rsp.integer()
    player = rsp.text()
    minute = rsp.integer()
    worth = rsp.decimal(nullable=True)


class Player(rsp.Record, identity="id"):
    id = rsp.text()
    name = rsp.text()


goals = rsp.source("goals", Goal, header={"week": "/week"}, nested=[
    ("/players", {"player": "/id"}), ("/goals", {"minute": "/minute", "worth": "/worth"})])
players = rsp.source("players", Player, array="")
found = goals.lookup(players, on={"id": goals.player})
nested = rsp.recipe("Goals", rsp.output("out", one_row_per=goals, columns={
    "week": goals.week, "name": found.name, "minute": goals.minute, "worth": goals.worth}))

WEEKS = [{"week": 1, "players": [{"id": "a", "goals": [{"minute": 3, "worth": 2}, {"minute": 9, "worth": None}]}]},
         {"week": 2, "players": [{"id": "é\"\\", "goals": [{"minute": 90, "worth": -1}]}, {"id": "a", "goals": []}]}]
PLAYERS = [{"id": "a", "name": "Ann"}, {"id": "b", "name": "Bo"}]


class Amount(rsp.Record, identity="id"):
    id = rsp.integer()
    amount = rsp.decimal()


amounts = rsp.source("amounts", Amount, array="")
flat = rsp.recipe("Amounts", rsp.output("out", one_row_per=amounts, columns={"id": amounts.id, "amount": amounts.amount}))


def encoded(value):
    return json.dumps(value).encode()


class Memory(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def write(self, name, data):
        path = self.root / name
        path.write_bytes(data)
        return path

    def rows(self, files, recipe=flat, policy=None):
        with rsp.run(recipe, files, policy) as result:
            return list(result.rows("out"))

    def refused(self, code, call, *args, **options):
        with self.assertRaises(rsp.IresiphiError) as raised:
            call(*args, **options)
        self.assertEqual(raised.exception.code, code, str(raised.exception))
        return raised.exception

    def test_a_file_bytes_and_a_parsed_value_give_the_same_result(self):
        weeks = [self.write(f"{i}.json", encoded(week)) for i, week in enumerate(WEEKS)]
        roster = self.write("players.json", encoded(PLAYERS))
        saved = nested.hash
        want = self.rows({"goals": rsp.json(weeks), "players": rsp.json(roster)}, nested)
        self.assertEqual([(row["week"], row["name"], row["minute"], row["worth"], row["_status"]) for row in want],
                         [(1, "Ann", 3, 2, "matched"), (1, "Ann", 9, None, "matched"), (2, None, 90, -1, "unmatched")])
        for files in (
            {"goals": rsp.json([path.read_bytes() for path in weeks]), "players": rsp.json(roster.read_bytes())},
            {"goals": rsp.json(WEEKS), "players": rsp.json([PLAYERS])},
            {"goals": rsp.json([weeks[0], WEEKS[1]]), "players": rsp.json([memoryview(encoded(PLAYERS))])},
        ):
            self.assertEqual(self.rows(files, nested), want)
        self.assertEqual(nested.hash, saved)
        one = self.rows({"goals": rsp.json(weeks[0]), "players": rsp.json(roster)}, nested)
        for week in (WEEKS[0], encoded(WEEKS[0]), bytearray(encoded(WEEKS[0]))):
            self.assertEqual(self.rows({"goals": rsp.json(week), "players": rsp.json(roster)}, nested), one)

    def test_evidence_names_a_document_by_its_place(self):
        files = {"goals": rsp.json(WEEKS), "players": rsp.json([PLAYERS])}
        with rsp.run(nested, files, {"evidence": "full"}) as result:
            evidence, manifest = json.dumps(list(result.evidence()), default=str), json.dumps(result.manifest, default=str)
        self.assertIn("file:2 /players/0/goals/0", evidence)
        self.assertNotIn("Ann", manifest)

    def test_a_parsed_list_is_wrapped_to_be_one_document(self):
        rows = [{"id": 1, "amount": 5}, {"id": 2, "amount": 7}]
        want = self.rows({"amounts": rsp.json(self.write("a.json", encoded(rows)))})
        self.assertEqual(self.rows({"amounts": rsp.json([rows])}), want)
        for unwrapped in (rows, rows[:1]):
            error = self.refused("INVALID_PROJECTION", rsp.run, flat, {"amounts": rsp.json(unwrapped)})
            self.assertIn("json([response])", error.remediation)
            self.assertEqual(error.subject, "source:amounts")
        self.assertIn("json([response])", self.refused("INVALID_BINDING", rsp.run, flat, {"amounts": rsp.json([])}).remediation)
        checked = flat.validate({"amounts": rsp.json(rows)}, data_checks="full")
        self.assertIn("json([response])", json.dumps(checked))
        # Bytes in a list are each a document on purpose.
        error = self.refused("INVALID_PROJECTION", rsp.run, flat, {"amounts": rsp.json([b"{}"])})
        self.assertNotIn("json([response])", str(error))

    def test_numbers(self):
        def read(amount):
            return str(self.rows({"amounts": rsp.json([[{"id": 1, "amount": amount}]])})[0]["amount"])
        for given, want in ((1.10, "1.1"), (0.1, "0.1"), (1e-7, "0.0000001"), (1e16, "10000000000000000.0"),
                            (-2.5, "-2.5"), (Decimal("1.10"), "1.10"), (Decimal("1E+3"), "1000"),
                            (Decimal("0.000000000100"), "0.000000000100"), (2**70, str(2**70))):
            self.assertEqual(Decimal(read(given)), Decimal(want), given)
            if isinstance(given, Decimal):
                self.assertEqual(Decimal(read(given)).as_tuple(), Decimal(want).as_tuple())
        exact = json.loads('[{"id": 1, "amount": 1.10}]', parse_float=Decimal)
        self.assertEqual(str(self.rows({"amounts": rsp.json([exact])})[0]["amount"]), "1.10")
        for given in (float("nan"), float("inf"), float("-inf"), Decimal("NaN"), Decimal("-Infinity")):
            error = self.refused("INVALID_BINDING", read, given)
            self.assertIn("NaN or infinite", error.message)
        # Too long to write out, and refused by the reader instead of filling memory.
        self.refused("INVALID_DECIMAL", read, Decimal("1E+999999"))

    def test_what_is_not_json_names_the_source_and_not_the_value(self):
        loop = []
        loop.append(loop)
        for given, code, word in (
            (b"", "INVALID_JSON", "EOF"), (b"{", "INVALID_JSON", "EOF"), (b"\xff", "INVALID_JSON", ""),
            ([[{"id": 1, "amount": datetime(2001, 2, 3)}]], "INVALID_BINDING", "datetime"),
            ({"at": {1: "secret"}}, "INVALID_BINDING", "key of type int"),
            ({"at": {"secret"}}, "INVALID_BINDING", "set"), ([loop], "INVALID_BINDING", "contains itself"),
            (datetime(2001, 2, 3), "INVALID_BINDING", "datetime"),
        ):
            with self.subTest(given=repr(given)[:40]):
                error = self.refused(code, rsp.run, flat, {"amounts": rsp.json(given)})
                self.assertEqual(error.subject, "source:amounts")
                self.assertIn(word, error.message)
                self.assertNotIn("secret", str(error))
                self.assertNotIn("2001", str(error))
        error = self.refused("INVALID_BINDING", rsp.run, flat, {"amounts": rsp.json([b"[]", {"at": datetime(2001, 2, 3)}])})
        self.assertIn("file 2 of 2", error.message)
        error = self.refused("INVALID_JSON", rsp.run, flat, {"amounts": rsp.json([b"[]", b"["])})
        self.assertIn("file 2 of 2", error.message)
        with self.assertRaises(TypeError):
            rsp.csv(b"id,amount\n")
        error = self.refused("INVALID_BINDING", rsp.run, flat, {"amounts": {**rsp.json(b"[]"), "adapter": "csv"}})
        self.assertIn("only json", error.message)

    def test_a_value_is_shown_only_on_request(self):
        files = {"amounts": rsp.json([[{"id": 1, "amount": "secret"}]])}
        self.assertNotIn("secret", str(self.refused("INVALID_DECIMAL", rsp.run, flat, files)))
        self.assertIn("secret", str(self.refused("INVALID_DECIMAL", rsp.run, flat, files, {"diagnostic_values": True})))

    def test_two_sources_read_the_same_bytes(self):
        body = encoded({"players": [{"id": "a", "goals": [{"minute": 1, "worth": 1}]}], "week": 1,
                        "names": [{"id": "a", "name": "Ann"}]})
        names = rsp.source("names", Player, array="/names")
        both = rsp.recipe("Both", rsp.output("out", one_row_per=goals, columns={
            "minute": goals.minute, "name": goals.lookup(names, on={"id": goals.player}).name}))
        self.assertEqual([row["name"] for row in self.rows({"goals": rsp.json(body), "names": rsp.json(body)}, both)], ["Ann"])
        self.assertEqual([row["name"] for row in
                          self.rows({"goals": rsp.json(json.loads(body)), "names": rsp.json(json.loads(body))}, both)], ["Ann"])
        # The document is read once, and counted once.
        with rsp.run(both, {"goals": rsp.json(body), "names": rsp.json(body)},
                     {"limits": {"input_bytes": len(body)}}) as result:
            self.assertEqual(result.row_count("out"), 1)

    def test_documents_that_hold_the_same_are_each_read(self):
        page = [{"id": 1, "amount": 1}]
        self.assertEqual(len(self.rows({"amounts": rsp.json([b"[]", page, b"[]", []])})), 1)
        empty = {"week": 1, "players": []}
        files = {"goals": rsp.json([empty, WEEKS[0], empty]), "players": rsp.json([PLAYERS])}
        self.assertEqual(len(self.rows(files, nested)), 2)

    def test_input_is_fixed_when_it_is_bound(self):
        rows = [{"id": 1, "amount": 5}]
        data = bytearray(encoded(rows))
        given = copy.deepcopy(rows)
        files = {"amounts": rsp.json([given])}, {"amounts": rsp.json(data)}
        given[0]["amount"] = 6
        given.append(None)
        data[:] = b"x" * len(data)
        for bound in files:
            self.assertEqual([row["amount"] for row in self.rows(bound)], [5])

    def test_limits_count_documents_as_files(self):
        body = encoded([{"id": 1, "amount": 5}])
        path = self.write("a.json", body)
        for limit in ("file_bytes", "input_bytes"):
            for given in (path, body):
                self.assertEqual(len(self.rows({"amounts": rsp.json(given)}, policy={"limits": {limit: len(body)}})), 1)
                self.refused("RESOURCE_LIMIT", rsp.run, flat, {"amounts": rsp.json(given)}, {"limits": {limit: len(body) - 1}})
        self.refused("RESOURCE_LIMIT", rsp.run, flat, {"amounts": rsp.json([body, b"[]"])}, {"limits": {"input_bytes": len(body) + 1}})
        report = flat.validate({"amounts": rsp.json(body)}, {"limits": {"file_bytes": 3}})
        self.assertFalse(report["valid"])

    def test_the_policy_still_decides_on_every_path(self):
        roster = self.write("players.json", encoded(PLAYERS))
        none = {"allowed_read_roots": [], "allowed_output_roots": []}
        self.assertEqual(len(self.rows({"goals": rsp.json(WEEKS), "players": rsp.json([PLAYERS])}, nested, none)), 3)
        mixed = {"goals": rsp.json(WEEKS), "players": rsp.json(roster)}
        self.refused("POLICY_DENIED", rsp.run, nested, mixed, none)
        other = self.root / "other"
        other.mkdir()
        elsewhere = {"allowed_read_roots": [str(other)], "allowed_output_roots": []}
        self.refused("POLICY_DENIED", rsp.run, nested, mixed, elsewhere)
        allowed = {"allowed_read_roots": [str(self.root)], "allowed_output_roots": []}
        self.assertEqual(len(self.rows(mixed, nested, allowed)), 3)
        self.assertEqual(len(self.rows(mixed, nested)), 3)

    def test_every_entry_point(self):
        files = {"goals": rsp.json(WEEKS), "players": rsp.json(encoded(PLAYERS))}
        for checks in ("none", "full"):
            self.assertTrue(nested.validate(files, data_checks=checks)["valid"])
        self.assertTrue(nested.explain(files)["bound"]["feasible"])
        self.assertIn("JSON in memory", nested.draw(files))
        with rsp.plan(nested, files).collect() as result:
            self.assertEqual(result.row_count("out"), 3)
            self.assertIn("JSON in memory", nested.draw(files, result))
        rsp.run(nested, files, destination=self.root / "out").close()
        self.assertEqual(len(rsp.read_bundle(self.root / "out")["out"]), 3)
        path = self.write("players.json", encoded(PLAYERS))
        want = rsp.inspect(rsp.json(path), key="id")
        self.assertEqual(rsp.inspect(rsp.json(encoded(PLAYERS)), key="id"), want)
        self.assertEqual(rsp.inspect(rsp.json([PLAYERS]), key="id"), want)
        error = self.refused("INVALID_BINDING", rsp.inspect, rsp.json({"at": datetime(2001, 2, 3)}))
        self.assertIsNone(error.subject)


if __name__ == "__main__":
    unittest.main()
