"""Handle ownership, bounded batches, close semantics and error records."""
import datetime
import json
import os
import pickle
import subprocess
import sys
import tempfile
import threading
import unittest
from decimal import Decimal
from pathlib import Path

import iresiphi
from iresiphi import build as b

import python_support as support

try:
    import fcntl
except ImportError:
    fcntl = None

RECORD_FIELDS = {
    "code", "phase", "message", "context", "severity", "subject", "check",
    "affected_outputs", "affected_count", "count_status", "samples",
    "samples_truncated", "remediation", "loosens", "values", "report_id",
}


def lines_recipe(columns=None):
    columns = columns or [("id", b.ref("lines", "id")),
                          ("amount", b.ref("lines", "amount")),
                          ("day", b.lit(datetime.date(2026, 11, 12)))]
    return b.recipe("lines", [b.source("lines", {
        "id": b.field("/id", b.string_type()),
        "amount": b.field("/amount", b.decimal_type()),
    }, ["id"], array="/lines")], [b.output("lines_out", "lines", [b.column(n, e) for n, e in columns])])


def run_isolated(script, timeout=60):
    """Run `script` in a fresh interpreter and return the JSON counts it prints.

    A frozen process cannot fail its own test, so the script runs in a child that
    is killed after `timeout` seconds. The child switches threads as often as it
    can, and exits without waiting for threads that are stuck.
    """
    script = "\n".join([
        "import os, sys",
        "sys.setswitchinterval(1e-6)",
        script,
        "sys.stdout.flush()",
        "os._exit(0)",
    ])
    try:
        child = subprocess.run([sys.executable, "-c", script], timeout=timeout, capture_output=True)
    except subprocess.TimeoutExpired:
        raise AssertionError(f"the child process froze: no exit in {timeout} s") from None
    if child.returncode != 0:
        raise AssertionError(f"the child exited with {child.returncode}: {child.stderr.decode()}")
    return json.loads(child.stdout)


# Passes a dict or a list that contains itself. Prints the error record.
NESTED_SCRIPT = """
import json
import iresiphi

recipe = iresiphi.Recipe({declaration!r})
loop = {{}}
loop["\u00e9"] = loop
items = []
items.append(items)
try:
    {call}
except iresiphi.IresiphiError as error:
    print(json.dumps(error.record))
"""

# Two threads call each accessor of a closed handle. Counts the error codes seen.
CLOSED_HANDLES_SCRIPT = """
import collections, json, threading
import iresiphi

declaration, bindings, policy = json.loads({arguments!r})
recipe = iresiphi.Recipe(declaration)
target = recipe.copy()
result = iresiphi.run(recipe, bindings, policy)
catalog = iresiphi.Catalog({{"name": "shared", "sources": [declaration["sources"][0]]}})
for handle in (recipe, result, catalog):
    handle.close()

accessors = {{
    "recipe.hash": lambda: recipe.hash,
    "result.status": lambda: result.status,
    "result.manifest": lambda: result.manifest,
    "bundle_from": lambda: target.bundle_from(catalog, "lines"),
}}
counts = {{}}
for name, access in accessors.items():
    seen = [collections.Counter(), collections.Counter()]

    def work(codes):
        for _ in range(2000):
            try:
                access()
            except iresiphi.HandleClosedError as error:
                codes[error.code] += 1

    threads = [threading.Thread(target=work, args=(codes,), daemon=True) for codes in seen]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    counts[name] = seen[0] + seen[1]
print(json.dumps(counts))
"""

# Four threads share one iterator of `rows` lines. With `close`, a fifth thread closes
# the run while they iterate. Counts how often each record was received, each thread's
# out-of-order records and how each thread ended.
SHARED_ITERATOR_SCRIPT = """
import collections, json, threading, time
import iresiphi

declaration, bindings, policy = json.loads({arguments!r})
result = iresiphi.run(iresiphi.Recipe(declaration), bindings, policy)
position = {{row["id"]: n for n, row in enumerate(result.rows("lines_out"))}}
iterator = {iterator}
closing = {close}
started = threading.Barrier(5)
seen = [[] for _ in range(4)]
ends = [[] for _ in range(4)]

def work(rows, end):
    started.wait()
    # Three calls after the first end show that the end is permanent.
    while len(end) < 4:
        try:
            item = next(iterator)
        except StopIteration:
            end.append("StopIteration")
        except iresiphi.IresiphiError as error:
            end.append(error.code)
        except BaseException as error:
            end.append(repr(error))
        else:
            if end:
                end.append("a record after the end")
            rows.extend(item if isinstance(item, list) else [item])

threads = [threading.Thread(target=work, args=pair, daemon=True) for pair in zip(seen, ends)]
for thread in threads:
    thread.start()
started.wait()
if closing:
    time.sleep(0.001)
    result.close()
for thread in threads:
    thread.join()

ids = [[{key} for row in rows] for rows in seen]
counts = collections.Counter(id for rows in ids for id in rows)
print(json.dumps({{
    "distinct": len(counts),
    "repeated": sum(1 for count in counts.values() if count > 1),
    "unordered": sum(position[a] >= position[b] for rows in ids for a, b in zip(rows, rows[1:])),
    "ends": sorted(set(code for end in ends for code in end)),
}}))
"""


class Handles(unittest.TestCase):
    ROWS = 250

    @classmethod
    def setUpClass(cls):
        cls.directory = tempfile.TemporaryDirectory()
        cls.root = Path(cls.directory.name)
        records = ",".join(f'{{"id":"{i:05d}","amount":"{i}.{i % 100:02d}"}}' for i in range(cls.ROWS))
        (cls.root / "lines.json").write_text(f'{{"lines":[{records}]}}', encoding="utf-8")
        cls.bindings = {"lines": b.binding(cls.root / "lines.json", "json")}

    @classmethod
    def tearDownClass(cls):
        cls.directory.cleanup()

    def policy(self, **limits):
        return b.policy([self.root], [self.root], limits=limits or None, evidence="full")

    def run_lines(self, **limits):
        return iresiphi.run(iresiphi.Recipe(lines_recipe()), self.bindings, self.policy(**limits))

    @unittest.skipIf(fcntl is None, "the Unix directory-lock fixture is not portable")
    def test_cleanup_removes_only_inactive_run_owned_staging_within_policy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            policy = b.policy([root], [root])
            abandoned = root / (".iresiphi-" + "a" * 32)
            active = root / (".iresiphi-" + "b" * 32)
            precious = root / (".iresiphi-" + "c" * 32)
            for stage in [abandoned, active, precious]:
                stage.mkdir(mode=0o700)
            (abandoned / "table-0.csv").write_text("id\n1\n")
            (precious / "caller-data.txt").write_text("keep")
            descriptor = os.open(active, os.O_RDONLY | os.O_DIRECTORY)
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                report = iresiphi.cleanup_staging(root, policy)
                self.assertEqual(report["removed"], [str(abandoned)])
                self.assertFalse(abandoned.exists())
                self.assertTrue(active.is_dir())
                self.assertEqual((precious / "caller-data.txt").read_text(), "keep")
                self.assertIn(str(active), [item["path"] for item in report["skipped"]])
            finally:
                os.close(descriptor)
            with tempfile.TemporaryDirectory() as outside:
                with self.assertRaises(iresiphi.IresiphiError) as raised:
                    iresiphi.cleanup_staging(Path(outside), policy)
                self.assertEqual(raised.exception.code, "POLICY_DENIED")

    # -- bounded batches ----------------------------------------------------------

    def test_iteration_copies_bounded_batches(self):
        with self.run_lines(batch_rows=100) as result:
            self.assertEqual(result.batch_row_limit, 100)
            sizes = [len(batch) for batch in result.batches("lines_out")]
            self.assertEqual(sizes, [100, 100, 50])
            sizes = [len(batch) for batch in result.batches("lines_out", rows=64)]
            self.assertEqual(sizes, [64, 64, 64, 58])
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                result.batch("lines_out", rows=101)
            self.assertEqual(raised.exception.code, "RESOURCE_LIMIT")
            self.assertIn("limits.batch_rows", raised.exception.loosens)
            rows = [row for batch in result.batches("lines_out") for row in batch]
            self.assertEqual(len(rows), self.ROWS)
            self.assertEqual(sorted(r["id"] for r in rows), [f"{i:05d}" for i in range(self.ROWS)])
            by_id = {r["id"]: r for r in rows}
            self.assertEqual(by_id["00123"]["amount"], Decimal("123.23"))
            self.assertEqual(str(by_id["00007"]["amount"]), "7.07")
            self.assertEqual(by_id["00007"]["day"], datetime.date(2026, 11, 12))
            self.assertEqual(list(by_id["00007"]), ["id", "amount", "day", "_status", "_reason"])

    def test_batch_row_cap_is_8192_whatever_the_policy(self):
        with self.run_lines(batch_rows=100_000) as result:
            self.assertEqual(result.batch_row_limit, iresiphi.MAX_BATCH_ROWS)
            self.assertEqual(iresiphi.MAX_BATCH_ROWS, 8192)
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                result.batch("lines_out", rows=8193)
            self.assertEqual(raised.exception.code, "RESOURCE_LIMIT")
            self.assertEqual(len(result.batch("lines_out", rows=8192)), self.ROWS)

    def test_byte_budget_splits_batches_and_rejects_oversized_records(self):
        # The policy's per-batch decoded-byte budget also bounds Python copies:
        # a batch stops before it would exceed the budget. A wide output column
        # makes each copied row (~1.1 KB) larger than its decoded source record.
        wide = lines_recipe([("id", b.ref("lines", "id")), ("note", b.lit("x" * 1000))])
        policy = self.policy(batch_rows=5, batch_bytes=3000)
        with iresiphi.run(iresiphi.Recipe(wide), self.bindings, policy) as result:
            sizes = [len(batch) for batch in result.batches("lines_out")]
            self.assertEqual(sum(sizes), self.ROWS)
            self.assertEqual(set(sizes), {2})
        # A single record larger than the budget is rejected, never truncated.
        policy = self.policy(batch_rows=1, batch_bytes=800)
        with iresiphi.run(iresiphi.Recipe(wide), self.bindings, policy) as result:
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                result.batch("lines_out")
            self.assertEqual(raised.exception.code, "RESOURCE_LIMIT")

    def test_offsets_and_unknown_tables(self):
        with self.run_lines() as result:
            self.assertEqual(result.row_count("lines_out"), self.ROWS)
            self.assertEqual(result.batch("lines_out", offset=self.ROWS), [])
            self.assertEqual(len(result.batch("lines_out", offset=self.ROWS - 3)), 3)
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                result.batch("nope")
            self.assertEqual(raised.exception.code, "UNKNOWN_OUTPUT")
            self.assertIn("the run has no output nope; it has lines_out", str(raised.exception))
            with self.assertRaisesRegex(iresiphi.IresiphiError, "did you mean lines_out[?]"):
                result.rows("line_out")
            evidence = [r for batch in result.evidence_batches("primary", rows=100) for r in batch]
            self.assertEqual(len(evidence), result.evidence_count("primary"))

    # -- close semantics --------------------------------------------------------------

    def test_context_manager_repeated_close_access_after_close_and_retained_values(self):
        with self.run_lines() as result:
            rows = result.batch("lines_out", rows=5)
            manifest = result.manifest
            diagnostics = result.diagnostics
            schema = result.schema("lines_out")
            iterator = result.batches("lines_out", rows=10)
            first = next(iterator)
            run_id = result.run_id
        self.assertTrue(result.closed)
        result.close()
        result.close()
        accessors = {
            "status": lambda: result.status,
            "run_id": lambda: result.run_id,
            "manifest": lambda: result.manifest,
            "diagnostics": lambda: result.diagnostics,
            "outputs": lambda: result.outputs,
            "schema": lambda: result.schema("lines_out"),
            "row_count": lambda: result.row_count("lines_out"),
            "batch": lambda: result.batch("lines_out"),
            "batches": lambda: result.batches("lines_out"),
            "evidence": lambda: result.evidence(),
            "evidence_count": lambda: result.evidence_count(),
            "iterator": lambda: next(iterator),
        }
        for name, access in accessors.items():
            with self.assertRaises(iresiphi.HandleClosedError, msg=name) as raised:
                access()
            self.assertEqual(raised.exception.code, "HANDLE_CLOSED", name)
            self.assertIsInstance(raised.exception, iresiphi.IresiphiError)
        # Values returned before close own their data.
        self.assertEqual(len(rows), 5)
        self.assertIsInstance(rows[0]["amount"], Decimal)
        self.assertEqual(len(first), 10)
        self.assertEqual(manifest["run_id"], run_id)
        self.assertEqual(diagnostics, [])
        self.assertEqual({k: schema[1][k] for k in ("name", "type")}, {"name": "amount", "type": {"kind": "decimal"}})
        self.assertEqual(schema[1]["ownership"], "owned")
        self.assertEqual(repr(result), "<iresiphi.RunResult closed>")

    def test_recipe_and_catalog_close(self):
        recipe = iresiphi.Recipe(lines_recipe())
        text = recipe.to_json()
        digest = recipe.hash
        with recipe:
            self.assertFalse(recipe.closed)
        recipe.close()
        recipe.close()
        for name, access in {
            "to_json": recipe.to_json, "canonical_json": recipe.canonical_json,
            "hash": lambda: recipe.hash, "validate": recipe.validate, "explain": recipe.explain,
            "copy": recipe.copy, "to_dict": recipe.to_dict,
            "run": lambda: iresiphi.run(recipe, self.bindings, self.policy()),
        }.items():
            with self.assertRaises(iresiphi.HandleClosedError, msg=name):
                access()
        self.assertEqual(iresiphi.Recipe.from_json(text).hash, digest)
        catalog = iresiphi.Catalog({"name": "shared", "sources": [lines_recipe()["sources"][0]]})
        target = iresiphi.Recipe(lines_recipe())
        catalog.close()
        catalog.close()
        with self.assertRaises(iresiphi.HandleClosedError):
            target.bundle_from(catalog, "lines")

    def test_closed_handles_from_two_threads_do_not_freeze(self):
        root = str(self.root)
        arguments = json.dumps([
            lines_recipe(),
            {"lines": b.binding(str(self.root / "lines.json"), "json")},
            b.policy([root], [root]),
        ])
        counts = run_isolated(CLOSED_HANDLES_SCRIPT.format(arguments=arguments))
        self.assertEqual(counts, {
            "recipe.hash": {"HANDLE_CLOSED": 4000},
            "result.status": {"HANDLE_CLOSED": 4000},
            "result.manifest": {"HANDLE_CLOSED": 4000},
            "bundle_from": {"HANDLE_CLOSED": 4000},
        })

    def share_iterator(self, iterator, rows, close=False, key='row["id"]'):
        """Run `SHARED_ITERATOR_SCRIPT` over a file of `rows` lines."""
        path = self.root / f"shared-{rows}.json"
        if not path.exists():
            records = ",".join(f'{{"id":"{i:06d}","amount":"{i}.25"}}' for i in range(rows))
            path.write_text(f'{{"lines":[{records}]}}', encoding="utf-8")
        root = str(self.root)
        arguments = json.dumps([
            lines_recipe(),
            {"lines": b.binding(str(path), "json")},
            b.policy([root], [root], evidence="full" if "evidence" in iterator else "problems"),
        ])
        return run_isolated(SHARED_ITERATOR_SCRIPT.format(
            arguments=arguments, iterator=iterator, close=close, key=key))

    def test_shared_iterators_return_each_row_once(self):
        for iterator, key in {
            'result.rows("lines_out")': 'row["id"]',
            'result.batches("lines_out", rows=7)': 'row["id"]',
            "result.evidence_batches(rows=7)": 'row["original"]["id"]',
        }.items():
            with self.subTest(iterator):
                self.assertEqual(self.share_iterator(iterator, 20_000, key=key), {
                    "distinct": 20_000, "repeated": 0, "unordered": 0, "ends": ["StopIteration"],
                })

    def test_an_oversized_record_stops_every_thread_that_shares_the_iterator(self):
        # Ten copies of the note make record 20 too large only as an output row.
        notes = ["x" * 400 if i == 20 else "x" for i in range(40)]
        records = [{"id": f"{i:02d}", "note": note} for i, note in enumerate(notes)]
        (self.root / "oversized.json").write_text(json.dumps({"lines": records}), encoding="utf-8")
        note = b.ref("lines", "note")
        recipe = iresiphi.Recipe(b.recipe(
            "oversized",
            [b.source("lines", {name: b.field(f"/{name}", b.string_type()) for name in ("id", "note")},
                      ["id"], array="/lines")],
            [b.output("lines_out", "lines", [
                b.column("id", b.ref("lines", "id")),
                *(b.column(f"note{n}", note) for n in range(10)),
            ])]))
        bindings = {"lines": b.binding(self.root / "oversized.json", "json")}
        with iresiphi.run(recipe, bindings, self.policy(batch_rows=1, batch_bytes=3000)) as result:
            for iterator in (result.rows("lines_out"), result.batches("lines_out", rows=1)):
                seen, codes = [], [[], []]

                def work(errors):
                    while len(errors) < 3:
                        try:
                            item = next(iterator)
                            seen.extend(item if isinstance(item, list) else [item])
                        except iresiphi.IresiphiError as error:
                            errors.append(error.code)

                threads = [threading.Thread(target=work, args=(errors,)) for errors in codes]
                for thread in threads:
                    thread.start()
                for thread in threads:
                    thread.join()
                self.assertEqual(codes, [["RESOURCE_LIMIT"] * 3] * 2)
                self.assertEqual(sorted(row["id"] for row in seen), [f"{i:02d}" for i in range(20)])

    def test_closing_a_run_while_threads_iterate(self):
        for iterator in ('result.rows("lines_out")', 'result.batches("lines_out", rows=1)'):
            with self.subTest(iterator):
                outcome = self.share_iterator(iterator, 200_000, close=True)
                self.assertLess(outcome.pop("distinct"), 200_000)
                self.assertEqual(outcome, {"repeated": 0, "unordered": 0, "ends": ["HANDLE_CLOSED"]})

    def test_catalog_bundling(self):
        declaration = lines_recipe()
        shared = dict(declaration["sources"][0], id="shared_lines")
        with iresiphi.Catalog({"name": "team", "revision": "7", "sources": [shared]}) as catalog:
            recipe = iresiphi.Recipe(declaration)
            recipe.bundle_from(catalog, "shared_lines")
            bundled = recipe.to_dict()["bundled_definitions"]["shared_lines"]
            self.assertIn("team", bundled["provenance"])
            reopened = iresiphi.Recipe.from_json(recipe.to_json())
            self.assertEqual(reopened.hash, recipe.hash)
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                recipe.bundle_from(catalog, "missing")
            self.assertEqual(raised.exception.code, "MISSING_REFERENCE")

    # -- ownership ------------------------------------------------------------------

    def test_recipe_owns_a_copy_of_its_declaration(self):
        declaration = lines_recipe()
        recipe = iresiphi.Recipe(declaration)
        digest = recipe.hash
        declaration["outputs"][0]["columns"].clear()
        declaration["name"] = "mutated"
        self.assertEqual(recipe.hash, digest)
        copy = recipe.copy()
        recipe.close()
        self.assertEqual(copy.hash, digest)

    def test_closing_inputs_during_a_run_does_not_affect_it(self):
        recipe = iresiphi.Recipe(lines_recipe())
        bindings = {"lines": dict(self.bindings["lines"])}
        outcome = {}

        def work():
            try:
                outcome["result"] = iresiphi.run(recipe, bindings, self.policy())
            except BaseException as error:  # pragma: no cover - reported below
                outcome["error"] = error

        worker = threading.Thread(target=work)
        worker.start()
        recipe.close()
        bindings.clear()
        worker.join()
        if "error" in outcome:
            # The run may not have copied the recipe before close; then it must
            # fail cleanly with HANDLE_CLOSED, never crash or read freed state.
            self.assertEqual(outcome["error"].code, "HANDLE_CLOSED")
        else:
            with outcome["result"] as result:
                self.assertEqual(result.row_count("lines_out"), self.ROWS)

    # -- portability and error records ------------------------------------------------

    def test_host_only_values_are_rejected_as_non_portable(self):
        declaration = lines_recipe()
        cases = {
            "callable": lambda d: d["outputs"][0]["columns"][0].update(expr=lambda row: row),
            "float": lambda d: d["outputs"][0]["columns"][0].update(
                expr={"op": "literal", "value": {"kind": "decimal", "value": 1.5}}),
            "bare decimal": lambda d: d["outputs"][0]["columns"][0].update(expr=Decimal("1.5")),
            "object": lambda d: d.update(annotations={"x": object()}),
        }
        for name, mutate in cases.items():
            candidate = lines_recipe()
            mutate(candidate)
            with self.assertRaises(iresiphi.IresiphiError, msg=name) as raised:
                iresiphi.Recipe(candidate)
            self.assertEqual(raised.exception.code, "NON_PORTABLE", name)
            self.assertEqual(raised.exception.phase, "portability", name)
        for value in [1.5, float("nan"), print, datetime.datetime(2026, 1, 1)]:
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                b.lit(value)
            self.assertEqual(raised.exception.code, "NON_PORTABLE")
        for op in ["python", "callback", "udf"]:
            candidate = lines_recipe([("x", {"op": op, "function": "f"})])
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                iresiphi.Recipe(candidate)
            self.assertEqual(raised.exception.code, "UNSUPPORTED_OPERATION", op)
        bindings = {"lines": {"path": self.root / "lines.json", "adapter": "json",
                              "settings": {"hook": lambda: None}}}
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.run(iresiphi.Recipe(declaration), bindings, self.policy())
        self.assertEqual(raised.exception.code, "NON_PORTABLE")

    def test_a_value_that_contains_itself_is_rejected_as_non_portable(self):
        # In a child process, because running out of stack would end this one too.
        for call in ["iresiphi.inspect({value})", "iresiphi.run(recipe, {value})",
                     "iresiphi.inspect({{'path': 'a.csv', 'adapter': 'csv'}}, policy={value})",
                     "iresiphi.run(recipe, {{}}, {value})", "iresiphi.Recipe({value})"]:
            for value in ["loop", "items"]:
                with self.subTest(call=call, value=value):
                    record = run_isolated(NESTED_SCRIPT.format(
                        declaration=lines_recipe(), call=call.format(value=value)))
                    self.assertEqual((record["code"], record["phase"]), ("NON_PORTABLE", "portability"))
                    self.assertIn("contains itself", record["message"])
                    # The place grows with every level, so only its start is given.
                    self.assertLess(len(record["subject"]), 200)

    def test_a_value_that_contains_itself_is_rejected_on_a_small_stack(self):
        record = run_isolated('''
import json, os, threading
import iresiphi

def convert():
    items = []
    items.append((items,))
    for take in [iresiphi.Recipe, iresiphi.Catalog]:
        try:
            take(items)
        except iresiphi.IresiphiError as error:
            found.append(error.record)

found = []
# ARM Linux allows no thread a stack as small as 64 KiB.
# Windows has no sysconf.
least = os.sysconf("SC_THREAD_STACK_MIN") if hasattr(os, "sysconf") else 65536
threading.stack_size(max(65536, least))
thread = threading.Thread(target=convert)
thread.start()
thread.join()
print(json.dumps(found))
''')
        self.assertEqual([found["code"] for found in record], ["NON_PORTABLE"] * 2)

    def test_nested_values_are_accepted_as_deep_as_a_document(self):
        shared = ["x"]
        candidate = lines_recipe()
        # The recipe and its annotations are two levels, and `shared` is one.
        for depth, accepted in [(127, True), (128, False)]:
            nested = shared
            for _ in range(depth - 3):
                nested = [nested]
            candidate["annotations"] = {"nested": nested, "twice": [shared, shared]}
            with self.subTest(depth=depth):
                if accepted:
                    with iresiphi.Recipe(candidate) as recipe:
                        self.assertEqual(recipe.to_dict()["annotations"], candidate["annotations"])
                else:
                    with self.assertRaises(iresiphi.IresiphiError) as raised:
                        iresiphi.Recipe(candidate)
                    self.assertEqual(raised.exception.code, "NON_PORTABLE")
                    self.assertTrue(raised.exception.record["subject"].startswith("/annotations/nested/0/0"))

    def test_the_place_of_a_value_that_is_not_portable_is_given_in_full(self):
        candidate = lines_recipe()
        candidate["annotations"] = {"a" * 60: ["x", {"b" * 60: (1, 1.5)}]}
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe(candidate)
        self.assertEqual(raised.exception.record["subject"], f"/annotations/{'a' * 60}/1/{'b' * 60}/1")

    def test_one_path_is_one_root_not_its_characters(self):
        (self.root / "allowed").mkdir(exist_ok=True)
        for one in (str(self.root / "allowed"), self.root / "allowed"):
            policy = b.policy(one, one)
            self.assertEqual(policy["allowed_read_roots"], [one])
            self.assertEqual(policy["allowed_output_roots"], [one])
            # lines.json is beside the allowed directory, not in it.
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                iresiphi.run(iresiphi.Recipe(lines_recipe()), self.bindings, policy)
            self.assertEqual(raised.exception.code, "POLICY_DENIED")

    def test_one_name_or_declaration_is_a_list_of_one(self):
        field = b.field("/id", b.string_type())
        self.assertEqual(b.source("s", {"id": field}, "id"), b.source("s", {"id": field}, ["id"]))
        self.assertEqual(b.ref("s", "id", path="lookup"), b.ref("s", "id", path=["lookup"]))
        self.assertEqual(b.relationship("r", "a", "b", "id", "key", "many_to_one"),
                         b.relationship("r", "a", "b", ["id"], ["key"], "many_to_one"))
        column = b.column("id", b.ref("s", "id"))
        self.assertEqual(b.output("o", "s", column), b.output("o", "s", (c for c in [column])))

    def test_errors_name_the_declaration_and_the_fix(self):
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe(lines_recipe([("twice", b.multiply(b.ref("lines", "amount"), 2))]))
        text = str(raised.exception)
        self.assertIn('outputs["lines_out"].columns["twice"].expr.right', text)
        self.assertIn("build.lit", text)
        self.assertNotIn("line 1 column", text)
        missing = {"lines": b.binding(self.root / "absent.json", "json")}
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.run(iresiphi.Recipe(lines_recipe()), missing, self.policy())
        text = str(raised.exception)
        self.assertTrue(text.startswith("SOURCE_ACCESS [source] source:lines: the bound file does not exist"), text)
        self.assertNotIn(str(self.root), text)

    def test_one_error_lists_every_independent_mistake(self):
        columns = [(f"c{n}", b.ref("lines", f"f{n}")) for n in range(25)]
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe(lines_recipe(columns))
        error = raised.exception
        self.assertEqual(error.message, "field lines.f0")
        self.assertEqual([other["message"] for other in error.others],
                         [f"field lines.f{n}" for n in range(1, 25)])
        self.assertIsNone(error.loosens)
        lines = str(error).split("\n")
        self.assertEqual(lines[1:4], [
            f"How to fix: {error.remediation}",
            "24 more faults:",
            "- MISSING_REFERENCE output:lines_out/column:c1: field lines.f1",
        ])
        # The advice is the same for all, so it is given once.
        self.assertEqual(lines[-1], "and 4 more in error.others")
        self.assertEqual(len(lines), 24)
        self.assertEqual(pickle.loads(pickle.dumps(error)).others, error.others)

    def test_errors_carry_the_full_diagnostic_record(self):
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe.from_json('{"format_version":"0.1","format_version":"0.1"}')
        self.assertEqual(raised.exception.code, "DUPLICATE_KEY")
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe(dict(lines_recipe(), format_version="9.9"))
        self.assertEqual(raised.exception.code, "UNSUPPORTED_VERSION")
        (self.root / "elsewhere").mkdir(exist_ok=True)
        policy = b.policy([self.root / "elsewhere"], [])
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.run(iresiphi.Recipe(lines_recipe()), self.bindings, policy)
        error = raised.exception
        self.assertEqual(error.code, "POLICY_DENIED")
        self.assertTrue(RECORD_FIELDS <= set(error.record), set(error.record) ^ RECORD_FIELDS)
        self.assertEqual(error.record["code"], error.code)
        self.assertEqual(error.report_id, error.report.run_id)
        self.assertEqual(error.record["report_id"], error.report_id)
        self.assertEqual(error.report.status, "failed")
        self.assertFalse(error.report.manifest["complete"])
        self.assertEqual(error.report.diagnostics[0]["code"], "POLICY_DENIED")
        self.assertIsNotNone(error.remediation)
        self.assertEqual(str(error), f"POLICY_DENIED [{error.phase}] source:lines: {error.message}\n"
                                     f"How to fix: {error.remediation}\n"
                                     f"Or loosen the check: {error.loosens}")
        self.assertEqual(error.others, [])
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.run(iresiphi.Recipe(lines_recipe()), {"lines": {"path": "x"}}, self.policy())
        self.assertEqual(raised.exception.code, "INVALID_BINDING")
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.run(iresiphi.Recipe(lines_recipe()), self.bindings, {"allowed_read_roots": "x"})
        self.assertEqual(raised.exception.code, "INVALID_POLICY")
        with self.assertRaises(iresiphi.IresiphiError) as raised:
            iresiphi.Recipe(lines_recipe()).validate(None, self.policy())
        self.assertEqual(raised.exception.code, "INVALID_ARGUMENT")


if __name__ == "__main__":
    unittest.main()
