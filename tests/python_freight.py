"""Freight rates reached through two named bridges, using the installed wheel."""
import tempfile
import unittest
from pathlib import Path

import iresiphi
from iresiphi import build as b


class FreightBridge(unittest.TestCase):
    def test_rate_uses_the_terminal_class_even_when_the_first_bridge_has_a_dotted_alias(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            data = {
                "lines": "id,city,direct.code\nL1,MEL,DECOY\nL2,SYD,DECOY\n",
                "cities": "id,city,sku,shadow\nC1,MEL,S1,DECOY\nC2,SYD,S2,DECOY\n",
                "products": "id,sku,class\nP1,S1,REAL\nP2,S2,REAL\nP3,S2,DECOY\n",
                "rates": "id,class,rate\nR1,REAL,50\nR2,DECOY,99\n",
            }
            sources, bindings = [], {}
            for name, contents in data.items():
                path = root / f"{name}.csv"
                path.write_text(contents)
                fields = {key: b.field(key, b.string_type())
                          for key in contents.splitlines()[0].split(",")}
                if name == "cities":
                    fields["z_product.class"] = b.field("shadow", b.string_type())
                sources.append(b.source(name, fields, ["id"]))
                bindings[name] = b.binding(path, "csv")
            def lookup(name, left, right, key, target):
                return b.relationship(name, left, right, [key], [target], "many_to_one")
            joins = [
                lookup("direct", "lines", "rates", "direct.code", "class"),
                lookup("rate", "lines", "rates", "city_map.z_product.class", "class"),
                lookup("z_product", "cities", "products", "sku", "sku"),
                lookup("city_map", "lines", "cities", "city", "city"),
            ]
            review = b.output("review", "lines", [
                b.column("id", b.ref("lines", "id")),
                b.column("original_charge", b.ref("rates", "rate", ["direct"])),
                b.column("charge", b.ref("rates", "rate", ["rate"])),
            ])
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("freight", sources, [review], joins)) as recipe:
                for budget in (0, 16 << 20):
                    policy.setdefault("limits", {})["target_bytes"] = budget
                    with self.subTest(target_bytes=budget), iresiphi.run(recipe, bindings, policy) as result:
                        rows = {row["id"]: row for row in result.batch("review")}
                        self.assertEqual(set(rows), {"L1", "L2"})
                        clean, disputed = rows["L1"], rows["L2"]
                        self.assertEqual((clean["_status"], clean["original_charge"], clean["charge"]),
                                         ("matched", "99", "50"))
                        self.assertEqual(disputed["_status"], "ambiguous")
                        self.assertIn("z_product", disputed["_reason"])
                        self.assertEqual(disputed["original_charge"], "99")
                        self.assertIsNone(disputed["charge"])
                        upstream = [e for e in result.evidence("candidate")
                                    if e["relationship"] == "z_product"]
                        self.assertEqual({e["candidate"]["location"] for e in upstream},
                                         {"record:3", "record:4"})
                        self.assertTrue(all(e["status"] == "ambiguous" for e in upstream))
                        for source in ("cities", "products", "rates"):
                            spill = result.manifest["sources"][source].get("spilled")
                            if budget == 0:
                                self.assertEqual(spill["store"], "temporary_file")
                            else:
                                self.assertIsNone(spill)
