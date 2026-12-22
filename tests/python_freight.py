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

    def test_reconciliation_totals_all_decimal_columns_without_currency_or_roles(self):
        import csv
        import json
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "invoice.csv").write_text(
                "id,currency,order_ref,chargeable_kg,amount,code\n"
                "L1,USD,1001,10.500,52.50,R1\n"
                "L2,EUR,1002,4.500,30.00,R2\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "code,currency,rate\nR1,AUD,5.000000\n",
                encoding="utf-8",
            )
            sources = [
                b.source("invoice", {
                    "id": b.field("id", b.string_type()),
                    "currency": b.field("currency", b.string_type()),
                    "order_ref": b.field("order_ref", b.decimal_type()),
                    "chargeable_kg": b.field("chargeable_kg", b.decimal_type()),
                    "amount": b.field("amount", b.decimal_type()),
                    "code": b.field("code", b.string_type()),
                }, ["id"]),
                b.source("rates", {
                    "code": b.field("code", b.string_type()),
                    "currency": b.field("currency", b.string_type()),
                    "rate": b.field("rate", b.decimal_type()),
                }, ["code"]),
            ]
            joins = [b.relationship("invoice_rate", "invoice", "rates", ["code"], ["code"], "many_to_one")]
            expected = b.quantize(
                b.multiply(b.ref("invoice", "chargeable_kg"), b.ref("rates", "rate", ["invoice_rate"])),
                2,
            )
            review = b.output("review", "invoice", [
                b.column("id", b.ref("invoice", "id")),
                b.column("order_ref", b.ref("invoice", "order_ref")),
                b.column("chargeable_kg", b.ref("invoice", "chargeable_kg")),
                b.column("amount", b.ref("invoice", "amount")),
                b.column("expected", expected),
                b.column("variance", b.subtract(b.ref("invoice", "amount"), expected)),
            ])
            bindings = {
                "invoice": b.binding(root / "invoice.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
            }
            policy = b.policy([root], [root])
            bundle = root / "bundle"
            with iresiphi.Recipe(b.recipe("freight totals", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy, destination=bundle) as result:
                    self.assertEqual(result.status, "succeeded_with_unresolved")
                    self.assertNotIn("quantities", result.manifest["totals"])
                    cols = result.manifest["totals"]["by_output"]["review"]["columns"]
                    self.assertEqual(
                        sorted(cols),
                        ["amount", "chargeable_kg", "expected", "order_ref", "variance"],
                    )
                    self.assertEqual(cols["amount"]["population"], "82.50")
                    self.assertEqual(cols["chargeable_kg"]["population"], "15.000")
                    self.assertEqual(cols["chargeable_kg"]["comparable"], "10.500")
                    self.assertEqual(cols["chargeable_kg"]["unresolved"], "4.500")
                    self.assertEqual(cols["order_ref"]["population"], "2003")
                companion = json.loads((bundle / "schema.json").read_text(encoding="utf-8"))
                recon_file = companion["csv"]["files"]["_reconciliation"]
                with (bundle / recon_file).open(encoding="utf-8", newline="") as handle:
                    reader = csv.DictReader(handle)
                    self.assertNotIn("currency", reader.fieldnames)
                    rows = list(reader)
                kg_rows = [r for r in rows if r["column"] == "chargeable_kg"]
                self.assertEqual(len(kg_rows), 2)
                for row in kg_rows:
                    self.assertEqual(row["population_total"], "15.000")
            # Legacy `role` attribute is rejected from both build.field and recipe JSON.
            with self.assertRaises(TypeError):
                b.field("amount", b.decimal_type(), role="amount")
            legacy = b.recipe("legacy role", sources, [review], joins)
            legacy["sources"][0]["projection"]["fields"]["amount"]["role"] = "amount"
            with self.assertRaises(iresiphi.IresiphiError) as raised:
                iresiphi.Recipe(legacy)
            self.assertEqual(raised.exception.code, "INVALID_RECIPE")

    def test_range_keys_match_weight_breaks_and_quarantine_overlapping_bands(self):
        from decimal import Decimal
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "invoice.csv").write_text(
                "id,lane,chargeable_kg,fuel_price,billed,currency\n"
                "L_band1,SYD-MEL,45.000,1.85,126.00,AUD\n"
                "L_top,SYD-MEL,150.000,2.20,315.00,AUD\n"
                "L_overlap,OVL,50.000,1.85,100.00,AUD\n"
                "L_gap,SYD-MEL,-1.000,1.85,10.00,AUD\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "id,lane,min_kg,max_kg,rate,currency\n"
                "R1,SYD-MEL,0,45,3.5000,AUD\n"
                "R2,SYD-MEL,45,100,2.8000,AUD\n"
                "R3,SYD-MEL,100,\\N,2.1000,AUD\n"
                "R4,OVL,0,60,2.5000,AUD\n"
                "R5,OVL,40,100,2.2000,AUD\n",
                encoding="utf-8",
            )
            (root / "fuel.csv").write_text(
                "id,min_price,max_price,surcharge\n"
                "F1,1.50,2.00,0.10\n"
                "F2,2.00,\\N,0.15\n",
                encoding="utf-8",
            )
            sources = [
                b.source("invoice", {
                    "id": b.field("id", b.string_type()),
                    "lane": b.field("lane", b.string_type()),
                    "chargeable_kg": b.field("chargeable_kg", b.decimal_type()),
                    "fuel_price": b.field("fuel_price", b.decimal_type()),
                    "billed": b.field("billed", b.decimal_type()),
                    "currency": b.field("currency", b.string_type()),
                }, ["id"]),
                b.source("rates", {
                    "id": b.field("id", b.string_type()),
                    "lane": b.field("lane", b.string_type()),
                    "min_kg": b.field("min_kg", b.decimal_type()),
                    "max_kg": b.field("max_kg", b.decimal_type(), nullable=True),
                    "rate": b.field("rate", b.decimal_type()),
                    "currency": b.field("currency", b.string_type()),
                }, ["id"]),
                b.source("fuel", {
                    "id": b.field("id", b.string_type()),
                    "min_price": b.field("min_price", b.decimal_type()),
                    "max_price": b.field("max_price", b.decimal_type(), nullable=True),
                    "surcharge": b.field("surcharge", b.decimal_type()),
                }, ["id"]),
            ]
            joins = [
                b.relationship(
                    "weight_rate", "invoice", "rates", ["lane"], ["lane"], "many_to_one",
                    range_keys=[b.range_key("chargeable_kg", "min_kg", "max_kg")],
                ),
                b.relationship(
                    "fuel_band", "invoice", "fuel", [], [], "many_to_one",
                    range_keys=[b.range_key("fuel_price", "min_price", "max_price")],
                ),
            ]
            expected = b.quantize(
                b.multiply(b.ref("invoice", "chargeable_kg"), b.ref("rates", "rate", ["weight_rate"])),
                2,
            )
            review = b.output("review", "invoice", [
                b.column("id", b.ref("invoice", "id")),
                b.column("expected", expected),
                b.column("surcharge", b.ref("fuel", "surcharge", ["fuel_band"])),
            ])
            bindings = {
                "invoice": b.binding(root / "invoice.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
                "fuel": b.binding(root / "fuel.csv", "csv"),
            }
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("freight ranges", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    self.assertEqual(result.status, "succeeded_with_unresolved")
                    rows = {r["id"]: r for r in result.batch("review")}
                    self.assertEqual(rows["L_band1"]["_status"], "matched")
                    self.assertEqual(rows["L_band1"]["expected"], Decimal("126.00"))
                    self.assertEqual(rows["L_band1"]["surcharge"], Decimal("0.10"))
                    self.assertEqual(rows["L_top"]["_status"], "matched")
                    self.assertEqual(rows["L_top"]["expected"], Decimal("315.00"))
                    self.assertEqual(rows["L_top"]["surcharge"], Decimal("0.15"))
                    self.assertEqual(rows["L_overlap"]["_status"], "ambiguous")
                    self.assertIsNone(rows["L_overlap"]["expected"])
                    self.assertEqual(rows["L_gap"]["_status"], "unmatched")
                    self.assertIsNone(rows["L_gap"]["expected"])

    def test_unique_business_key_flags_duplicate_billed_shipments_with_sibling_evidence(self):
        from decimal import Decimal
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "invoice.csv").write_text(
                "line_id,shipment_id,charge_type,rate_code,billed,currency\n"
                "L1,SHP-100,FREIGHT,R1,120.00,AUD\n"
                "L2,SHP-100,FUEL,R2,18.00,AUD\n"
                "L3,SHP-200,FREIGHT,R1,120.00,AUD\n"
                "L4,SHP-200,FREIGHT,R1,120.00,AUD\n"
                "L5,\\N,ADMIN,R2,18.00,AUD\n"
                "L6,\\N,ADMIN,R2,18.00,AUD\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "code,rate,currency\n"
                "R1,120.00,AUD\n"
                "R2,18.00,AUD\n",
                encoding="utf-8",
            )
            sources = [
                b.source(
                    "invoice",
                    {
                        "line_id": b.field("line_id", b.string_type()),
                        "shipment_id": b.field("shipment_id", b.string_type(), nullable=True),
                        "charge_type": b.field("charge_type", b.string_type()),
                        "rate_code": b.field("rate_code", b.string_type()),
                        "billed": b.field("billed", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["line_id"],
                    unique=[b.unique_key("shipment_charge_once", ["shipment_id", "charge_type"])],
                ),
                b.source(
                    "rates",
                    {
                        "code": b.field("code", b.string_type()),
                        "rate": b.field("rate", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["code"],
                ),
            ]
            joins = [b.relationship("inv_rate", "invoice", "rates", ["rate_code"], ["code"], "many_to_one")]
            review = b.output(
                "review",
                "invoice",
                [
                    b.column("line_id", b.ref("invoice", "line_id")),
                    b.column("shipment_id", b.ref("invoice", "shipment_id")),
                    b.column("billed", b.ref("invoice", "billed")),
                    b.column("expected", b.ref("rates", "rate", ["inv_rate"])),
                ],
            )
            bindings = {
                "invoice": b.binding(root / "invoice.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
            }
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("freight duplicates", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    self.assertEqual(result.status, "succeeded_with_unresolved")
                    rows = {r["line_id"]: r for r in result.batch("review")}
                    self.assertEqual(rows["L1"]["_status"], "matched")
                    self.assertEqual(rows["L2"]["_status"], "matched")
                    self.assertEqual(rows["L5"]["_status"], "matched")
                    self.assertEqual(rows["L6"]["_status"], "matched")
                    for dup_id in ("L3", "L4"):
                        self.assertEqual(rows[dup_id]["_status"], "duplicate")
                        self.assertIn("shipment_charge_once duplicate", rows[dup_id]["_reason"])
                        self.assertEqual(rows[dup_id]["expected"], Decimal("120.00"))
                    ev = {e["source"]["location"]: e for e in result.evidence("primary")}
                    self.assertEqual(set(ev), {"record:4", "record:5"})
                    [group] = result.evidence("duplicate")
                    self.assertEqual(result.evidence_count("duplicate"), 1)
                    self.assertEqual(group["check"], "shipment_charge_once")
                    self.assertEqual([r["identity"] for r in group["records"]],
                                     [{"line_id": "L3"}, {"line_id": "L4"}])
                    for location in ("record:4", "record:5"):
                        self.assertEqual(ev[location]["duplicates"], [
                            {"check": "shipment_charge_once", "group": group["group"], "group_size": 2},
                        ])
                    billed = result.manifest["totals"]["by_output"]["review"]["columns"]["billed"]
                    self.assertEqual(billed["population"], "414.00")
                    self.assertEqual(billed["comparable"], "174.00")
                    self.assertEqual(billed["unresolved"], "240.00")
                    self.assertEqual(result.manifest["counts"]["review"]["duplicate_rows"], 2)
                    dup_diags = [d for d in result.diagnostics if d["code"] == "DUPLICATE_BUSINESS_KEY"]
                    self.assertEqual(len(dup_diags), 1)
                    self.assertEqual(dup_diags[0]["affected_count"], 2)

    def test_agreeing_duplicate_rate_candidates_resolve_while_disagreeing_stay_ambiguous(self):
        from decimal import Decimal
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "invoice.csv").write_text(
                "line_id,sku,billed,currency\n"
                "L_agree,SKU_A,55.00,AUD\n"
                "L_conflict,SKU_B,55.00,AUD\n"
                "L_single,SKU_C,40.00,AUD\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "row_id,sku,rate,currency,note\n"
                "R1,SKU_A,50.00,AUD,stmt-1\n"
                "R2,SKU_A,50.00,AUD,stmt-2\n"
                "R3,SKU_B,50.00,AUD,tariff-1\n"
                "R4,SKU_B,60.00,AUD,tariff-2\n"
                "R5,SKU_C,40.00,AUD,unique\n",
                encoding="utf-8",
            )
            sources = [
                b.source(
                    "invoice",
                    {
                        "line_id": b.field("line_id", b.string_type()),
                        "sku": b.field("sku", b.string_type()),
                        "billed": b.field("billed", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["line_id"],
                ),
                b.source(
                    "rates",
                    {
                        "row_id": b.field("row_id", b.string_type()),
                        "sku": b.field("sku", b.string_type()),
                        "rate": b.field("rate", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                        "note": b.field("note", b.string_type()),
                    },
                    ["row_id"],
                ),
            ]
            joins = [b.relationship("sku_rate", "invoice", "rates", ["sku"], ["sku"], "many_to_one")]
            review = b.output(
                "review",
                "invoice",
                [
                    b.column("line_id", b.ref("invoice", "line_id")),
                    b.column("billed", b.ref("invoice", "billed")),
                    b.column("expected", b.ref("rates", "rate", ["sku_rate"])),
                ],
            )
            bindings = {
                "invoice": b.binding(root / "invoice.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
            }
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("agreeing candidates", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    self.assertEqual(result.status, "succeeded_with_unresolved")
                    rows = {r["line_id"]: r for r in result.batch("review")}
                    self.assertEqual(rows["L_agree"]["_status"], "matched")
                    self.assertEqual(rows["L_agree"]["expected"], Decimal("50.00"))
                    self.assertIn("sku_rate matched: 2 agreeing candidates", rows["L_agree"]["_reason"])

                    self.assertEqual(rows["L_conflict"]["_status"], "ambiguous")
                    self.assertIsNone(rows["L_conflict"]["expected"])

                    self.assertEqual(rows["L_single"]["_status"], "matched")
                    self.assertEqual(rows["L_single"]["expected"], Decimal("40.00"))
                    self.assertIsNone(rows["L_single"]["_reason"])

                    cands = result.evidence("candidate")
                    agree_cands = [c for c in cands if c["anchor"]["location"] == "record:2"]
                    conflict_cands = [c for c in cands if c["anchor"]["location"] == "record:3"]
                    self.assertEqual(len(agree_cands), 2)
                    self.assertTrue(all(c["status"] == "matched" and c["agreed"] is True for c in agree_cands))
                    self.assertEqual(len(conflict_cands), 2)
                    self.assertTrue(all(c["status"] == "ambiguous" and c["selected"] is False for c in conflict_cands))

                    codes = {d["code"]: d for d in result.diagnostics}
                    self.assertIn("LOOKUP_DUPLICATE_CANDIDATES", codes)
                    self.assertEqual(codes["LOOKUP_DUPLICATE_CANDIDATES"]["affected_count"], 1)
                    self.assertIn("LOOKUP_AMBIGUOUS", codes)
                    self.assertEqual(codes["LOOKUP_AMBIGUOUS"]["affected_count"], 1)

    def test_quantize_ceiling_and_away_from_zero_compute_billable_weight_and_surcharges(self):
        from decimal import Decimal
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "parcels.csv").write_text(
                "parcel_id,zone,actual_lb,billed,currency\n"
                "P1,Z1,2.100,9.02,USD\n"
                "P2,Z1,2.000,6.01,USD\n"
                "P3,Z1,-2.100,-9.02,USD\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "zone,per_lb,currency\n"
                "Z1,3.0040,USD\n",
                encoding="utf-8",
            )
            sources = [
                b.source(
                    "parcels",
                    {
                        "parcel_id": b.field("parcel_id", b.string_type()),
                        "zone": b.field("zone", b.string_type()),
                        "actual_lb": b.field("actual_lb", b.decimal_type()),
                        "billed": b.field("billed", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["parcel_id"],
                ),
                b.source(
                    "rates",
                    {
                        "zone": b.field("zone", b.string_type()),
                        "per_lb": b.field("per_lb", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["zone"],
                ),
            ]
            joins = [b.relationship("zone_rate", "parcels", "rates", ["zone"], ["zone"], "many_to_one")]
            billable_ceil = b.quantize(b.ref("parcels", "actual_lb"), 0, "ceiling")
            billable_away = b.quantize(b.ref("parcels", "actual_lb"), 0, "away_from_zero")
            charge_ceil = b.quantize(
                b.multiply(billable_ceil, b.ref("rates", "per_lb", ["zone_rate"])),
                2,
                "ceiling",
            )
            charge_away = b.quantize(
                b.multiply(billable_away, b.ref("rates", "per_lb", ["zone_rate"])),
                2,
                "away_from_zero",
            )
            review = b.output(
                "review",
                "parcels",
                [
                    b.column("parcel_id", b.ref("parcels", "parcel_id")),
                    b.column("billable_ceil", billable_ceil),
                    b.column("billable_away", billable_away),
                    b.column("charge_ceil", charge_ceil),
                    b.column("charge_away", charge_away),
                ],
            )
            bindings = {
                "parcels": b.binding(root / "parcels.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
            }
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("billable weight", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    self.assertEqual(result.status, "succeeded")
                    rows = {r["parcel_id"]: r for r in result.batch("review")}
                    # 2.1 lb -> 3 lb; 3 * 3.0040 = 9.0120 -> 9.02 under both ceiling and away_from_zero
                    self.assertEqual(rows["P1"]["billable_ceil"], Decimal("3"))
                    self.assertEqual(rows["P1"]["billable_away"], Decimal("3"))
                    self.assertEqual(rows["P1"]["charge_ceil"], Decimal("9.02"))
                    self.assertEqual(rows["P1"]["charge_away"], Decimal("9.02"))
                    # 2.0 lb -> 2 lb; 2 * 3.0040 = 6.0080 -> 6.01
                    self.assertEqual(rows["P2"]["billable_ceil"], Decimal("2"))
                    self.assertEqual(rows["P2"]["billable_away"], Decimal("2"))
                    self.assertEqual(rows["P2"]["charge_ceil"], Decimal("6.01"))
                    self.assertEqual(rows["P2"]["charge_away"], Decimal("6.01"))
                    # -2.1 lb -> -2 (ceiling) vs -3 (away_from_zero);
                    # -2 * 3.0040 = -6.0080 -> -6.00 (ceiling); -3 * 3.0040 = -9.0120 -> -9.02 (away_from_zero)
                    self.assertEqual(rows["P3"]["billable_ceil"], Decimal("-2"))
                    self.assertEqual(rows["P3"]["billable_away"], Decimal("-3"))
                    self.assertEqual(rows["P3"]["charge_ceil"], Decimal("-6.00"))
                    self.assertEqual(rows["P3"]["charge_away"], Decimal("-9.02"))

            # Precision overflow past 38 significant digits fails the run with ARITHMETIC_OVERFLOW.
            (root / "overflow.csv").write_text(
                f"parcel_id,actual_lb\nO1,{'9' * 38}\n", encoding="utf-8"
            )
            narrow_sources = [
                b.source(
                    "parcels",
                    {
                        "parcel_id": b.field("parcel_id", b.string_type()),
                        "actual_lb": b.field("actual_lb", b.decimal_type()),
                    },
                    ["parcel_id"],
                )
            ]
            narrow_review = b.output(
                "review",
                "parcels",
                [
                    b.column("parcel_id", b.ref("parcels", "parcel_id")),
                    b.column("billable", b.quantize(b.ref("parcels", "actual_lb"), 1, "ceiling")),
                ],
            )
            with iresiphi.Recipe(b.recipe("billable overflow", narrow_sources, [narrow_review], [])) as recipe:
                with self.assertRaises(iresiphi.IresiphiError) as raised:
                    iresiphi.run(recipe, {"parcels": b.binding(root / "overflow.csv", "csv")}, policy)
                self.assertEqual(raised.exception.code, "ARITHMETIC_OVERFLOW")
                self.assertEqual(raised.exception.report.status, "failed")

    def test_case_and_coalesce_combine_any_decimal_scales_for_minimum_charge(self):
        from decimal import Decimal
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "shipments.csv").write_text(
                "id,lane,weight_kg,override,currency\n"
                "S1,SYD-MEL,10.0000,\\N,AUD\n"
                "S2,SYD-MEL,30.0000,80.00,AUD\n",
                encoding="utf-8",
            )
            (root / "rates.csv").write_text(
                "lane,rate,min_charge,currency\n"
                "SYD-MEL,2.5000,50.0000,AUD\n",
                encoding="utf-8",
            )
            sources = [
                b.source(
                    "shipments",
                    {
                        "id": b.field("id", b.string_type()),
                        "lane": b.field("lane", b.string_type()),
                        "weight_kg": b.field("weight_kg", b.decimal_type()),
                        "override": b.field("override", b.decimal_type(), nullable=True),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["id"],
                ),
                b.source(
                    "rates",
                    {
                        "lane": b.field("lane", b.string_type()),
                        "rate": b.field("rate", b.decimal_type()),
                        "min_charge": b.field("min_charge", b.decimal_type()),
                        "currency": b.field("currency", b.string_type()),
                    },
                    ["lane"],
                ),
            ]
            joins = [b.relationship("lane_rate", "shipments", "rates", ["lane"], ["lane"], "many_to_one")]
            product = b.multiply(b.ref("rates", "rate", ["lane_rate"]), b.ref("shipments", "weight_kg"))
            min_charge = b.ref("rates", "min_charge", ["lane_rate"])
            # Each branch keeps its own decimal scale without static widening.
            expected = b.case(b.less(product, min_charge), min_charge, product)
            effective = b.coalesce(b.ref("shipments", "override"), expected)
            review = b.output(
                "review",
                "shipments",
                [
                    b.column("id", b.ref("shipments", "id")),
                    b.column("expected", expected),
                    b.column("effective", effective),
                ],
            )
            bindings = {
                "shipments": b.binding(root / "shipments.csv", "csv"),
                "rates": b.binding(root / "rates.csv", "csv"),
            }
            policy = b.policy([root], [root])
            with iresiphi.Recipe(b.recipe("freight min charge", sources, [review], joins)) as recipe:
                with iresiphi.run(recipe, bindings, policy) as result:
                    self.assertEqual(result.status, "succeeded")
                    rows = {r["id"]: r for r in result.batch("review")}
                    self.assertEqual(rows["S1"]["expected"], Decimal("50.0000"))
                    self.assertEqual(str(rows["S1"]["expected"]), "50.0000")
                    self.assertEqual(rows["S1"]["effective"], Decimal("50.0000"))
                    self.assertEqual(rows["S2"]["expected"], Decimal("75.00000000"))
                    self.assertEqual(rows["S2"]["effective"], Decimal("80.00"))
                    self.assertEqual(str(rows["S2"]["effective"]), "80.00")
                    cols = result.manifest["totals"]["by_output"]["review"]["columns"]
                    self.assertEqual(cols["expected"]["population"], "125.00000000")
                    self.assertEqual(cols["effective"]["population"], "130.0000")

            # Cross-kind (decimal vs text) stays rejected with TYPE_MISMATCH.
            for expr in (
                b.case(b.lit(True), b.lit(Decimal("50.0000")), b.lit("50.0000")),
                b.coalesce(b.lit(Decimal("50.0000")), b.lit("50.0000")),
            ):
                bad = b.output("review", "shipments", [b.column("bad", expr)])
                with self.assertRaises(iresiphi.IresiphiError) as raised:
                    iresiphi.Recipe(b.recipe("cross kind", sources, [bad], joins))
                self.assertEqual(raised.exception.code, "TYPE_MISMATCH")

            # Wide integer and fractional decimal branches combine without static widening.
            for expr in (
                b.case(b.lit(True), b.lit(Decimal("9" * 35)), b.lit(Decimal("0.0001"))),
                b.coalesce(b.lit(Decimal("9" * 35)), b.lit(Decimal("0.0001"))),
            ):
                wide = b.output("review", "shipments", [b.column("wide", expr)])
                with iresiphi.Recipe(b.recipe("wide decimal branches", sources, [wide], joins)) as recipe:
                    with iresiphi.run(recipe, bindings, policy) as result:
                        self.assertEqual(result.status, "succeeded")
                        rows = list(result.batch("review"))
                        self.assertEqual(rows[0]["wide"], Decimal("9" * 35))
