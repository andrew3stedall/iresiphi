"""Compare the local customer/month fixture with transactions read from Snowflake."""

import argparse
import csv
import json
import subprocess
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
COLUMNS = ("receipt_id", "buyer_ref", "booked_at", "gross")
TRANSACTIONS = """
    SELECT column1 AS receipt_id, column2 AS buyer_ref,
           column3::DATE AS booked_at, column4::NUMBER(18, 0) AS gross
    FROM VALUES ('t1', 'A', '2026-01-05', 60),
                ('t2', 'A', '2026-01-05', 40),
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
    args = parser.parse_args()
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
    expected = [
        ("A", "2026-01", 100, 2),
        ("B", "2026-01", 200, 1),
        ("B", "2026-02", 120, 1),
        ("C", "2026-01", 50, 1),
    ]
    observed_groups = [
        (row["BUYER_REF"], row["MONTH"], Decimal(row["SALES"]), row["TRANSACTIONS"])
        for row in observed
    ]
    if observed_groups != expected:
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


if __name__ == "__main__":
    main()
