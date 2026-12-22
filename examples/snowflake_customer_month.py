"""Compare the local customer/month fixture with transactions read from Snowflake."""

import argparse
import csv
import json
import subprocess
from dataclasses import dataclass
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
COLUMNS = ("receipt_id", "buyer_ref", "booked_at", "gross")
OBSERVED_SALES = [
    ("A", "2026-01", 100, 2),
    ("B", "2026-01", 200, 1),
    ("B", "2026-02", 120, 1),
    ("C", "2026-01", 50, 1),
]
TRANSACTIONS = """
    SELECT column1 AS receipt_id, column2 AS buyer_ref,
           column3::DATE AS booked_at, column4::NUMBER(18, 0) AS gross
    FROM VALUES ('t1', 'A', '2026-01-05', 60),
                ('t2', 'A', '2026-01-20', 40),
                ('t3', 'B', '2026-01-11', 200),
                ('t4', 'C', '2026-01-17', 50),
                ('t5', 'B', '2026-02-08', 120)
"""


def query(connection, sql):
    result = subprocess.check_output(
        ["snow", "sql", "-c", connection, "-q", sql, "--format", "JSON"],
        text=True,
        timeout=120,
    )
    return json.loads(result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--connection", required=True, help="Named Snowflake CLI connection")
    parser.add_argument("--native-config", type=Path, help="Snowflake CLI TOML file for the Rust adapter")
    parser.add_argument("--compare-placement", action="store_true",
                        help="Compare local execution with Snowflake filtering and aggregation")
    parser.add_argument("--allow-aggregate-transfer", action="store_true",
                        help="Permit transferring grouped sales from Snowflake to the local executor")
    parser.add_argument("--compare-semantic-view", action="store_true",
                        help="Compare native semantic-view sales, the explicit population, and allocation")
    args = parser.parse_args()
    if args.compare_semantic_view:
        if args.native_config is None or args.compare_placement or args.allow_aggregate_transfer:
            parser.error("--compare-semantic-view requires --native-config and runs on its own")
        native_example(args.connection, args.native_config.resolve(strict=True),
                       comparison="semantic_view")
        return
    if args.allow_aggregate_transfer and not args.compare_placement:
        parser.error("--allow-aggregate-transfer requires --compare-placement")
    if args.compare_placement:
        if args.native_config is None:
            parser.error("--compare-placement requires --native-config")
        if not args.allow_aggregate_transfer:
            parser.error("the Snowflake plan requires --allow-aggregate-transfer")
        native_example(args.connection, args.native_config.resolve(strict=True), comparison="placement")
        return
    if args.native_config is not None:
        native_example(args.connection, args.native_config.resolve(strict=True))
        return
    # Format dates and exact numbers in Snowflake before the CLI serializes them.
    transactions = query(args.connection, f"""
        SELECT receipt_id AS "receipt_id", buyer_ref AS "buyer_ref",
               TO_CHAR(booked_at, 'YYYY-MM-DD') AS "booked_at",
               TO_VARCHAR(gross) AS "gross"
        FROM ({TRANSACTIONS})
        ORDER BY receipt_id
    """)
    observed = query(args.connection, f"""
        SELECT buyer_ref, TO_CHAR(DATE_TRUNC('MONTH', booked_at), 'YYYY-MM') AS MONTH,
               TO_VARCHAR(SUM(gross)) AS SALES, COUNT(*) AS TRANSACTIONS
        FROM ({TRANSACTIONS})
        GROUP BY 1, 2
        ORDER BY 1, 2
    """)
    observed_groups = [
        (row["BUYER_REF"], row["MONTH"], Decimal(row["SALES"]), row["TRANSACTIONS"])
        for row in observed
    ]
    if observed_groups != OBSERVED_SALES:
        raise SystemExit("Snowflake observed sales differ from the worked example")

    command = ["cargo", "run", "--quiet", "--example", "customer_month", "--"]
    with TemporaryDirectory(prefix="iresiphi-snowflake-") as directory:
        work = Path(directory)
        csv_path = work / "transactions.csv"
        with csv_path.open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=COLUMNS)
            writer.writeheader()
            writer.writerows(transactions)
        local = subprocess.check_output(command + [work / "local"], cwd=ROOT, text=True)
        remote = subprocess.check_output(command + [work / "snowflake", csv_path], cwd=ROOT, text=True)
        if local != remote:
            raise SystemExit("The customer/month result differs from the local fixture")
        print(remote, end="")
        print("Snowflake SQL also matched the four observed customer/month sales groups.")


def native_example(connection, config, *, comparison=None):
    # The sessions used by the CLI and Rust adapter need a shared fixture.
    database = f"IRESIPHI_FIXTURE_{uuid4().hex.upper()}"
    try:
        query(connection, f"CREATE TRANSIENT DATABASE {database}")
        table = f'{database}.PUBLIC.TRANSACTIONS'
        query(connection, f"""
            CREATE TRANSIENT TABLE {table} AS
            SELECT receipt_id AS "receipt_id", buyer_ref AS "buyer_ref",
                   booked_at AS "booked_at", gross AS "gross"
            FROM ({TRANSACTIONS})
        """)
        if comparison == "placement":
            # The population retains Jan/Feb. Undated and out-of-period sales
            # must not enter any customer/month aggregate.
            query(connection, f"""
                INSERT INTO {table} VALUES
                    ('t6', 'A', '2026-03-01'::DATE, 700),
                    ('t7', 'B', NULL, 800)
            """)
        command = ["cargo", "run", "--quiet", "--features", "snowflake",
                   "--example", "customer_month", "--"]
        with TemporaryDirectory(prefix="iresiphi-snowflake-") as directory:
            work = Path(directory)
            binding = work / "transactions.json"
            binding.write_text(json.dumps({
                "path": str(config),
                "adapter": "snowflake",
                "settings": {"profile": connection, "database": database,
                             "schema": "PUBLIC", "table": "TRANSACTIONS"},
            }), encoding="utf-8")
            local = subprocess.check_output(command + [work / "local"], cwd=ROOT, text=True)
            remote = subprocess.check_output(
                command + [work / "snowflake", "--binding", binding], cwd=ROOT, text=True
            )
            if local != remote:
                raise SystemExit("The native Snowflake result differs from the local fixture")
            if comparison == "placement":
                compare_hybrid(connection, database, table, work, command, binding, remote)
            elif comparison == "semantic_view":
                compare_semantic_sales(connection, database, table, work / "snowflake")
            print(remote, end="")
    finally:
        query(connection, f"DROP DATABASE IF EXISTS {database}")


@dataclass(frozen=True)
class CustomerMonthPlacement:
    """The filter, grain, and transfer contract for this fixture."""

    first_month: str = "2026-01-01"
    after_last_month: str = "2026-03-01"

    def grouped_sql(self, table):
        return f"""
            SELECT "buyer_ref", DATE_TRUNC('MONTH', "booked_at") AS "booked_at",
                   SUM("gross") AS "gross", COUNT(*) AS "receipt_count"
            FROM {table}
            WHERE "booked_at" >= DATE '{self.first_month}'
              AND "booked_at" < DATE '{self.after_last_month}'
            GROUP BY 1, 2
        """

    def evidence(self, raw, grouped):
        return {
            "filter": {"location": "snowflake", "before": "sales_grouping",
                       "range": [self.first_month, self.after_last_month],
                       "null_date": "excluded"},
            "sales_grouping": {"location": "snowflake", "keys": ["buyer_ref", "month"]},
            "allocation": {"location": "local", "grain": ["customer", "month"]},
            "transfer": {"from": "snowflake", "to": "local", "rows": grouped["rows"],
                         "projected_bytes": grouped["bytes_read"],
                         "baseline_rows": raw["rows"],
                         "baseline_projected_bytes": raw["bytes_read"],
                         "fields": ["buyer_ref", "booked_at", "gross", "receipt_count"]},
        }


def compare_hybrid(connection, database, table, work, command, binding, baseline):
    plan = CustomerMonthPlacement()
    # A view leaves the grouping in Snowflake without staging any local inputs.
    query(connection, f"CREATE VIEW {database}.PUBLIC.MONTHLY_SALES AS {plan.grouped_sql(table)}")

    # Declare the transferred grain and sum its receipt counts. The population,
    # relationship and allocation are still evaluated by the local executor.
    recipe = json.loads((ROOT / "examples/customer_month.iresiphi").read_text(encoding="utf-8"))
    source = next(item for item in recipe["sources"] if item["id"] == "transactions")
    source["identity"] = source["grain"] = ["buyer_ref", "booked_at"]
    fields = source["projection"]["fields"]
    del fields["receipt_id"]
    fields["booked_at"]["nullable"] = False
    fields["receipt_count"] = {"path": "receipt_count", "data_type": {"kind": "int64"}}
    output = recipe["outputs"][0]
    count_column = next(column for column in output["columns"] if column["name"] == "transactions")
    count_column["expr"].update(function="sum", field="receipt_count")
    recipe_file = work / "grouped.iresiphi"
    recipe_file.write_text(json.dumps(recipe), encoding="utf-8")
    grouped_binding = json.loads(binding.read_text(encoding="utf-8"))
    grouped_binding["settings"]["table"] = "MONTHLY_SALES"
    binding.write_text(json.dumps(grouped_binding), encoding="utf-8")
    hybrid = subprocess.check_output(
        command + [work / "grouped", "--binding", binding, recipe_file], cwd=ROOT, text=True
    )
    # The grouped input contract has its own recipe hash.
    if baseline.splitlines()[1:] != hybrid.splitlines()[1:]:
        raise SystemExit("Snowflake filtering and grouping changed the customer/month result")
    raw = json.loads((work / "snowflake/transaction-read.json").read_text(encoding="utf-8"))
    grouped = json.loads((work / "grouped/transaction-read.json").read_text(encoding="utf-8"))
    if (raw["rows"], grouped["rows"]) != (7, 4):
        raise SystemExit("Expected seven raw receipts and four transferred sales groups")
    print(json.dumps(plan.evidence(raw, grouped), indent=2))


def sql_values(path, number):
    """The rows of a fixture CSV as SQL VALUES, with column ``number`` unquoted."""
    with path.open(encoding="utf-8", newline="") as stream:
        return ", ".join(
            "(" + ", ".join(value if name == number else f"'{value}'" for name, value in row.items()) + ")"
            for row in csv.DictReader(stream)
        )


def compare_semantic_sales(connection, database, transactions, run_directory):
    # The run wrote these inputs, so both sides use the same customers and targets.
    customer_values = sql_values(run_directory / "customers.csv", "Share")
    target_values = sql_values(run_directory / "targets.csv", "Goal")
    customers = f"{database}.PUBLIC.CUSTOMERS"
    view = f"{database}.PUBLIC.CUSTOMER_SALES"
    query(connection, f"""
        CREATE TRANSIENT TABLE {customers} AS
        SELECT column1 AS "CustNo", column2 AS "SalesArea", column3 AS "Share"
        FROM VALUES {customer_values}
    """)
    query(connection, f"""
        CREATE SEMANTIC VIEW {view}
          TABLES (
            c AS {customers} PRIMARY KEY ("CustNo"),
            t AS {transactions} PRIMARY KEY ("receipt_id")
          )
          RELATIONSHIPS (buyer AS t ("buyer_ref") REFERENCES c ("CustNo"))
          FACTS (t.amount AS "gross")
          DIMENSIONS (
            c.customer_id AS "CustNo",
            c.region AS "SalesArea",
            t.month AS DATE_TRUNC('MONTH', "booked_at")
          )
          METRICS (t.sales AS SUM(t.amount), t.transaction_count AS COUNT("receipt_id"))
    """)
    semantic_sales = f"""
        SELECT customer_id, month, sales, transaction_count
        FROM SEMANTIC_VIEW(
            {view}
            METRICS t.sales AS sales, t.transaction_count AS transaction_count
            DIMENSIONS c.customer_id AS customer_id, t.month AS month
        )
    """
    observed = query(connection, f"""
        SELECT customer_id, TO_CHAR(month, 'YYYY-MM') AS MONTH,
               TO_VARCHAR(sales) AS SALES, transaction_count
        FROM ({semantic_sales})
        ORDER BY customer_id, month
    """)
    groups = [
        (row["CUSTOMER_ID"], row["MONTH"], Decimal(row["SALES"]), row["TRANSACTION_COUNT"])
        for row in observed
    ]
    if groups != OBSERVED_SALES:
        raise SystemExit(f"Unexpected semantic-view sales groups: {groups}")

    # Add the business population and weights outside the sales semantic view.
    # Each share in this fixture divides exactly at two decimal places.
    expanded = query(connection, f"""
        WITH periods AS (
            SELECT column1 AS month FROM VALUES ('2026-01'), ('2026-02')
        ), targets AS (
            SELECT column1 AS region, column2 AS month, column3 AS goal
            FROM VALUES {target_values}
        ), population AS (
            SELECT "CustNo" AS customer_id, "SalesArea" AS region, month,
                   "Share" AS weight,
                   SUM("Share") OVER (PARTITION BY "SalesArea", month) AS total_weight
            FROM {customers} CROSS JOIN periods
        ), observed AS ({semantic_sales})
        SELECT p.customer_id, p.month, TO_VARCHAR(COALESCE(o.sales, 0)) AS sales,
               COALESCE(o.transaction_count, 0) AS transaction_count,
               TO_VARCHAR(t.goal) AS target_context,
               TO_VARCHAR((t.goal * p.weight / p.total_weight)::NUMBER(38, 2)) AS allocated_target
        FROM population p
        LEFT JOIN observed o ON p.customer_id = o.customer_id AND p.month = TO_CHAR(o.month, 'YYYY-MM')
        JOIN targets t ON p.region = t.region AND p.month = t.month
    """)
    rows = json.loads((run_directory / "customer-targets.json").read_text(encoding="utf-8"))
    local = sorted(
        (row["CustNo"]["value"], row["month"]["value"], Decimal(row["sales"]["value"]),
         int(row["transactions"]["value"]), Decimal(row["target_context"]["value"]),
         Decimal(row["allocated_target"]["value"]))
        for row in rows
    )
    snowflake = sorted(
        (row["CUSTOMER_ID"], row["MONTH"], Decimal(row["SALES"]),
         row["TRANSACTION_COUNT"], Decimal(row["TARGET_CONTEXT"]),
         Decimal(row["ALLOCATED_TARGET"]))
        for row in expanded
    )
    if snowflake != local:
        raise SystemExit("Snowflake population and allocation differ from Iresiphi")
    print(f"Native semantic view matched {len(groups)} observed sales groups.")
    print(f"Explicit Snowflake population and allocation matched {len(local)} Iresiphi rows.")


if __name__ == "__main__":
    main()
