"""SQLite reading, shared snapshots, and placement policy through the Python API."""
import contextlib
import datetime
import sqlite3
import tempfile
import unittest
from decimal import Decimal
from pathlib import Path

import iresiphi
from iresiphi import build as b

ORDERS = [(1, 'A', '2026-01-05', '60.00', 1),
          (2, 'A', '2026-01-20', '40.00', 0),
          (3, 'B', '2026-01-11', '200.00', 1),
          (4, 'C', '2026-02-08', '120.50', 1),
          (5, 'Z', '2026-02-09', '10.00', 1),
          (6, 'B', '2025-12-31', '75.25', 1)]


def declaration(eligibility=None):
    return b.recipe('open orders', [
        b.source('orders', {
            'order_no': b.field('order_no', b.int64_type()),
            'cust': b.field('cust', b.string_type(), nullable=True),
            'booked': b.field('booked', b.date_type(), nullable=True),
            'net': b.field('net', b.decimal_type()),
            'open': b.field('open', b.boolean_type()),
        }, ['order_no']),
        b.source('customers', {
            'CustNo': b.field('CustNo', b.string_type()),
            'SalesArea': b.field('SalesArea', b.string_type()),
        }, ['CustNo']),
    ], [b.output('open_orders', 'orders', [
        b.column('order_no', b.ref('orders', 'order_no')),
        b.column('currency', b.lit('AUD')),
        b.column('net', b.ref('orders', 'net')),
        b.column('area', b.ref('customers', 'SalesArea', ['order_customer'])),
    ], eligibility=eligibility if eligibility is not None else b.and_(
        b.ref('orders', 'open'),
        b.less_equal(b.lit(datetime.date(2026, 1, 1)), b.ref('orders', 'booked'))))],
        relationships=[b.relationship('order_customer', 'orders', 'customers',
                                      ['cust'], ['CustNo'], 'many_to_one')])


def write_fixture(root):
    # `with db` commits but leaves the file open, and Windows deletes no open file.
    with contextlib.closing(sqlite3.connect(root / 'sales.sqlite')) as db, db:
        db.execute('CREATE TABLE orders (order_no INTEGER, cust TEXT, booked TEXT, net TEXT, open INTEGER)')
        db.executemany('INSERT INTO orders VALUES (?, ?, ?, ?, ?)', ORDERS)
    (root / 'customers.csv').write_text('CustNo,SalesArea\nA,North\nB,North\nC,South\n', encoding='utf-8')
    return {'orders': b.binding(str(root / 'sales.sqlite'), 'sqlite', table='orders'),
            'customers': b.binding(str(root / 'customers.csv'), 'csv')}


class SQLiteReading(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.bindings = write_fixture(self.root)

    def policy(self, placement):
        return b.policy([str(self.root)], placement=placement, evidence="full")

    def test_sqlite_reads_locally_under_every_placement(self):
        with iresiphi.Recipe(declaration()) as recipe:
            original = recipe.hash, recipe.canonical_json()
            snapshots = []
            for placement in ['local', 'prefer_source', 'require_source']:
                policy = self.policy(placement)
                self.assertTrue(recipe.validate(self.bindings, policy, 'full')['valid'])
                explanation = recipe.explain(self.bindings, policy)['bound']
                self.assertTrue(explanation['feasible'])
                self.assertEqual(explanation['placement']['operations'][0]['placement'], 'local')
                with iresiphi.run(recipe, self.bindings, policy) as result:
                    rows = sorted(result.batch('open_orders'), key=lambda r: r['order_no'])
                    self.assertEqual([r['order_no'] for r in rows], [1, 3, 4, 5])
                    self.assertEqual([str(r['net']) for r in rows], ['60.00', '200.00', '120.50', '10.00'])
                    self.assertEqual([r['area'] for r in rows], ['North', 'North', 'South', None])
                    self.assertEqual(rows[-1]['_status'], 'unmatched')
                    self.assertEqual(result.status, 'succeeded_with_unresolved')
                    source = result.manifest['sources']['orders']
                    self.assertEqual(source['rows'], 6)
                    self.assertIsNone(source.get('scanned_rows'))
                    snapshots.append((rows, result.evidence(), result.evidence('candidate'),
                                      result.manifest['counts']['open_orders']))
                self.assertEqual((recipe.hash, recipe.canonical_json()), original)
            self.assertEqual(snapshots[0], snapshots[1])
            self.assertEqual(snapshots[0], snapshots[2])

    def test_shared_sqlite_snapshot_counts_bytes_once(self):
        with contextlib.closing(sqlite3.connect(self.root / 'sales.sqlite')) as db, db:
            db.execute("INSERT INTO orders VALUES(7,'D','2025-11-02','30.00',1)")
            db.execute('CREATE TABLE customers(CustNo TEXT, SalesArea TEXT, Since TEXT)')
            db.executemany('INSERT INTO customers VALUES(?,?,?)', [
                ('A', 'North', '2020-01-01'), ('B', 'North', None),
                ('C', 'South', '2021-06-30'), ('D', 'West', '2022-02-02'),
                ('E', 'East', '2023-03-03')])
        self.bindings['customers'] = b.binding(str(self.root / 'sales.sqlite'), 'sqlite', table='customers')
        doc = declaration()
        doc['sources'][1]['projection']['fields']['Since'] = b.field('Since', b.date_type(), nullable=True)
        with iresiphi.Recipe(doc) as recipe:
            policy = self.policy('local')
            policy['limits'] = {'input_bytes': (self.root / 'sales.sqlite').stat().st_size}
            self.assertTrue(recipe.validate(self.bindings, policy, 'full')['valid'])
            with iresiphi.run(recipe, self.bindings, policy) as result:
                sources = result.manifest['sources']
                self.assertEqual(sources['orders']['shared_read'], ['customers'])
                self.assertEqual(sources['customers']['shared_read'], ['orders'])
                self.assertEqual(sources['orders']['fingerprint'], sources['customers']['fingerprint'])
                self.assertEqual(sources['orders']['rows'], 7)
                self.assertEqual(sources['customers']['rows'], 5)

    def test_falsy_placement_is_preserved_and_rejected(self):
        for placement in ['', False, 0]:
            policy = self.policy(placement)
            self.assertEqual(policy['placement'], placement)
            with iresiphi.Recipe(declaration()) as recipe:
                with self.assertRaises((iresiphi.IresiphiError, ValueError, TypeError)):
                    recipe.validate(self.bindings, policy)
        self.assertNotIn('placement', b.policy([str(self.root)]))
        self.assertNotIn('transfers', b.policy([str(self.root)]))

    def test_postgres_decimal_falls_back_or_refuses_before_opening(self):
        predicate = b.less(b.lit(Decimal('50.00')), b.ref('orders', 'net'))
        bindings = {
            'orders': b.binding('postgresql://db.example.com:5432/analytics', 'postgres', table='orders'),
            'customers': self.bindings['customers'],
        }
        with iresiphi.Recipe(declaration(predicate)) as recipe:
            prefer = b.policy([str(self.root)], allowed_database_targets=['db.example.com:5432'],
                              placement='prefer_source')
            explanation = recipe.explain(bindings, prefer)['bound']
            self.assertTrue(explanation['feasible'])
            self.assertIn('decimal', explanation['placement']['operations'][0]['reason'])
            require = b.policy([str(self.root)], allowed_database_targets=['db.example.com:5432'],
                               placement='require_source')
            self.assertFalse(recipe.explain(bindings, require)['bound']['feasible'])


if __name__ == '__main__':
    unittest.main()
