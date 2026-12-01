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
                "lines": "id,city\nL1,MEL\n",
                "cities": "id,city,sku,shadow\nC1,MEL,S1,DECOY\n",
                "products": "id,sku,class\nP1,S1,REAL\n",
                "rates": "id,class,rate\nR1,REAL,50\nR2,DECOY,99\n",
            }
            sources, bindings = [], {}
            for name, contents in data.items():
                path = root / f"{name}.csv"
                path.write_text(contents)
                fields = {key: b.field(key, b.string_type())
                          for key in contents.splitlines()[0].split(",")}
                if name == "cities":
                    fields["product.class"] = b.field("shadow", b.string_type())
                sources.append(b.source(name, fields, ["id"]))
                bindings[name] = b.binding(path, "csv")
            def lookup(name, left, right, key, target):
                return b.relationship(name, left, right, [key], [target], "many_to_one")
            joins = [
                lookup("rate", "lines", "rates", "city_map.product.class", "class"),
                lookup("product", "cities", "products", "sku", "sku"),
                lookup("city_map", "lines", "cities", "city", "city"),
            ]
            review = b.output("review", "lines", [
                b.column("id", b.ref("lines", "id")),
                b.column("charge", b.ref("rates", "rate", ["rate"])),
            ])
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("freight", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    row = result.batch("review")[0]
                    self.assertEqual((row["_status"], row["charge"]), ("matched", "50"))
