"""Words and tables of a PDF through the Python API, compared with what Rust and Node read.

`tests/pdf_parity.rs` makes the file and the results that are compared here."""
import json
import tempfile
import unittest
from datetime import date
from decimal import Decimal
from pathlib import Path

import iresiphi as rsp

FIXTURES = Path(__file__).resolve().parent / 'fixtures'
PDF = FIXTURES / 'pdf_words.pdf'
GOLDEN = json.loads((FIXTURES / 'pdf_words.parity.json').read_text(encoding='utf-8'))
INSPECTED = json.loads((FIXTURES / 'pdf_inspect.parity.json').read_text(encoding='utf-8'))
TABLES = FIXTURES / 'pdf_tables.pdf'
DRAWN = json.loads((FIXTURES / 'pdf_tables.parity.json').read_text(encoding='utf-8'))
TEXT_TABLES = FIXTURES / 'pdf_text_tables.pdf'
SPACED = json.loads((FIXTURES / 'pdf_text_tables.parity.json').read_text(encoding='utf-8'))
LONG_TABLES = FIXTURES / 'pdf_long_tables.pdf'
LONG = json.loads((FIXTURES / 'pdf_long_tables.parity.json').read_text(encoding='utf-8'))
DOCUMENTS = FIXTURES / 'pdf_documents.pdf'
LABELED = json.loads((FIXTURES / 'pdf_documents.parity.json').read_text(encoding='utf-8'))
INVOICES = json.loads((FIXTURES / 'pdf_invoices.parity.json').read_text(encoding='utf-8'))
KINDS = {'int64': int, 'decimal': Decimal, 'string': str, 'date': date.fromisoformat}


def words(**settings):
    return rsp.pdf(PDF, **{'mode': 'words', 'ocr': 'never', **settings})


def tables(**settings):
    return rsp.pdf(TABLES, **{
        'mode': 'table', 'ocr': 'never', 'header_rows': 2, 'repeated_columns': 'Order',
        'leave_out': {'Order': {'starts_with': 'Subtotal'}}, 'pages': (1, '2-'),
        'crop': (0, 0, Decimal('612.0'), 700), 'vertical_strategy': 'lines_strict',
        'snap_tolerance': Decimal('2.5'), 'number_format': {'thousands': ','}, **settings})


def run(binding, **policy):
    recipe = rsp.Recipe(GOLDEN['canonical_json'])
    policy = rsp.policy(evidence='full', **policy)
    return rsp.run(recipe, {'words': binding, 'others': words()}, policy)


def plain(row):
    """A row of the shared results as Python values."""
    def value(tagged):
        return KINDS[tagged['kind']](tagged['value']) if tagged['kind'] != 'null' else None
    return {name: value(tagged) for name, tagged in row.items()}


def placed(records, reference):
    return [{**{name: record[reference][name] for name in ('source', 'location', 'fingerprint')},
             'field_locations': record['field_locations']} for record in records]


class Pdf(unittest.TestCase):
    def test_one_recipe_reconciles_csv_json_and_pdf(self):
        labels = {'invoice': {'text': 'Invoice number'}, 'date': {'text': 'Invoice date'}}
        due = {'text': 'Total due', 'box': (300, 420, -2, 14)}
        formats = {'date_format': 'DD/MM/YYYY', 'number_format': {'thousands': ','}}
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder).resolve()
            for name, text in INVOICES['files'].items():
                (folder / name).write_text(text, encoding='utf-8')
            pdf = folder / 'invoices.pdf'
            pdf.write_bytes((FIXTURES / 'pdf_invoices.pdf').read_bytes())
            headers = rsp.pdf(pdf, mode='document', ocr='never', starts_at='invoice',
                              labels={**labels, 'total': due}, **formats)

            def lines(labels):
                return rsp.pdf(
                    pdf, mode='table', ocr='never', labels=labels, starts_at='invoice',
                    continuation='repeated_header',
                    columns={'line': 'No.', 'item': 'Item code', 'quantity': 'Qty',
                             'amount': 'Line total'}, **formats)

            self.assertEqual({'headers': headers['settings'], 'lines': lines(labels)['settings']},
                             INVOICES['settings'])
            documents = rsp.json([folder / '1.json', folder / '2.json'])
            rates = rsp.csv(folder / 'rates.csv')
            each = {
                'pdf': (headers, lines(labels)), 'json': (documents, documents),
                'csv': (rsp.csv(folder / 'headers.csv'), rsp.csv(folder / 'lines.csv'))}
            recipe = rsp.Recipe(INVOICES['canonical_json'])
            self.assertEqual(recipe.hash, INVOICES['recipe_hash'])
            policy = rsp.policy(evidence='full')
            wanted = {name: [plain(row) for row in rows] for name, rows in INVOICES['rows'].items()}
            for name, (own, details) in each.items():
                bindings = {'headers': own, 'lines': details, 'rates': rates}
                with rsp.run(recipe, bindings, policy) as result:
                    self.assertEqual({name: list(result.rows(name)) for name in wanted}, wanted)
                    self.assertEqual(result.manifest['recipe_hash'], INVOICES['recipe_hash'])
                    if name != 'pdf':
                        continue
                    evidence = [{**{key: record[key] for key in ('output', 'status', 'field_locations')},
                                 'location': record['source']['location']}
                                for record in result.evidence()]
                    self.assertEqual(evidence, INVOICES['evidence'])
                    sources = result.manifest['sources']
                    self.assertEqual(sources['headers']['shared_read'], INVOICES['shared_read'])
                    self.assertEqual({key: sources['lines'][key] for key in INVOICES['lines']},
                                     INVOICES['lines'])
                rsp.run(recipe, bindings, policy, destination=folder / 'bundle').close()
                bundle = rsp.read_bundle(folder / 'bundle')
                kept = [json.loads(row['record_json']) for row in bundle['_evidence']]
                self.assertEqual([record['field_locations'] for record in kept],
                                 [record['field_locations'] for record in INVOICES['evidence']])
            adds = INVOICES['adds_up']
            with self.assertRaises(rsp.IresiphiError) as raised:
                rsp.run(rsp.Recipe(adds['canonical_json']),
                        {'headers': headers, 'lines': lines(adds['labels']), 'rates': rates}, policy)
            error = {name: getattr(raised.exception, name) for name in adds['error']}
            self.assertEqual(error, adds['error'])

    def test_the_helper_writes_the_binding(self):
        settings = {'mode': 'words', 'ocr': 'never', 'field_bboxes': True, 'units': 'points'}
        self.assertEqual(words(), {'path': str(PDF), 'adapter': 'pdf', 'settings': settings})
        self.assertEqual(words(field_bboxes=False)['settings'], {**settings, 'field_bboxes': False})
        self.assertEqual(words(units='normalized')['settings'], {**settings, 'units': 'normalized'})
        self.assertTrue(Path(rsp.pdf('a.pdf', mode='words', ocr='never')['path']).is_absolute())
        for left_out in ({'mode': 'words'}, {'ocr': 'never'}):
            with self.assertRaises(TypeError):
                rsp.pdf('a.pdf', **left_out)

    def test_a_list_of_files_is_one_source(self):
        class Word(rsp.Record, identity=['file', 'page', 'word_id']):
            file = rsp.integer()
            page = rsp.integer()
            word_id = rsp.integer()
            text = rsp.text()

        source = rsp.source('words', Word)
        columns = {'file': source.file, 'page': source.page, 'text': source.text}
        recipe = rsp.recipe('several', rsp.output('found', one_row_per=source, columns=columns))
        with tempfile.TemporaryDirectory() as folder:
            copy = Path(folder).resolve() / 'copy.pdf'
            copy.write_bytes(PDF.read_bytes())
            binding = rsp.pdf([PDF, copy], mode='words', ocr='never')
            self.assertEqual(binding['path'], [str(PDF), str(copy)])
            with rsp.run(recipe, {'words': binding}, rsp.policy(evidence='full')) as result:
                rows, evidence = list(result.rows('found')), list(result.evidence())
        half = len(rows) // 2
        self.assertEqual([row['file'] for row in rows], [1] * half + [2] * half)
        self.assertEqual([{**row, 'file': 1} for row in rows[half:]], rows[:half])
        self.assertEqual(evidence[half]['source']['location'], 'file:2 page:1 word:1')

    def test_words_parity(self):
        recipe = rsp.Recipe(GOLDEN['canonical_json'])
        self.assertEqual((recipe.hash, recipe.canonical_json()), (GOLDEN['recipe_hash'], GOLDEN['canonical_json']))
        with run(words()) as result:
            self.assertEqual(result.status, GOLDEN['status'])
            rows = list(result.rows('words_found'))
            self.assertEqual(rows, [plain(row) for row in GOLDEN['rows']])
            # `1.10 == 1.1`, but only one of them is what the page says.
            self.assertEqual([str(row['x1']) for row in rows],
                             [row['x1']['value'] for row in GOLDEN['rows']])
            self.assertEqual((type(rows[0]['page']), type(rows[0]['x0'])), (int, Decimal))
            self.assertEqual(result.manifest['output_schema']['words_found']['columns'], GOLDEN['schema'])
            self.assertEqual(result.manifest['sources']['words']['formats'], GOLDEN['formats'])
            self.assertEqual(placed(result.evidence(), 'source'), GOLDEN['primary'])
            self.assertEqual(placed(result.evidence('candidate'), 'candidate'), GOLDEN['candidate'])
            names = ('code', 'severity', 'subject', 'affected_count')
            self.assertEqual([{name: each[name] for name in names} for each in result.diagnostics],
                             GOLDEN['diagnostics'])

    def test_places_can_be_left_out(self):
        with run(words(field_bboxes=False)) as result:
            self.assertEqual(list(result.rows('words_found')), [plain(row) for row in GOLDEN['rows']])
            self.assertFalse(any('field_locations' in record for record in result.evidence()))

    def test_places_can_be_parts_of_the_page(self):
        golden = GOLDEN['normalized']
        with run(words(units='normalized')) as result:
            self.assertEqual(list(result.rows('words_found')), [plain(row) for row in golden['rows']])
            self.assertEqual(result.evidence()[0]['field_locations'], golden['field_locations'])
            self.assertEqual(result.manifest['sources']['words']['formats'], golden['formats'])

    def test_a_record_can_be_a_line_or_block(self):
        self.assertEqual(set(GOLDEN['modes']), {'lines', 'blocks'})
        for mode, golden in GOLDEN['modes'].items():
            recipe = rsp.Recipe(golden['canonical_json'])
            with rsp.run(recipe, {'words': words(mode=mode)}, rsp.policy(evidence='full')) as result:
                self.assertEqual(list(result.rows('texts')), [plain(row) for row in golden['rows']])
                self.assertEqual(placed(result.evidence(), 'source'), golden['primary'])

    def failure(self, binding, **policy):
        with self.assertRaises(rsp.IresiphiError) as raised:
            run(binding, **policy)
        return {name: raised.exception.record[name] for name in ('code', 'phase', 'message', 'remediation')}

    def test_errors_parity(self):
        without_ocr = words()
        del without_ocr['settings']['ocr']
        self.assertEqual(self.failure(without_ocr), GOLDEN['errors']['ocr_left_out'])
        self.assertEqual(self.failure(words(ocr='auto')), GOLDEN['errors']['ocr_auto'])
        with tempfile.TemporaryDirectory() as directory:
            file = Path(directory).resolve() / 'cut_off.pdf'
            file.write_bytes(PDF.read_bytes()[:GOLDEN['cut_off_at']])
            self.assertEqual(self.failure(rsp.pdf(file, mode='words', ocr='never')), GOLDEN['errors']['cut_off'])

    def test_inspect_says_what_rust_and_node_say(self):
        for asked in INSPECTED:
            files = [FIXTURES / name for name in asked['files']]
            policy = rsp.policy(diagnostic_values=asked['diagnostic_values'])
            contents = rsp.inspect(rsp.pdf(files, mode=asked['mode'], ocr='never'), key=asked['key'], policy=policy)
            self.assertEqual(contents, asked['contents'])

    def test_tables_parity(self):
        self.assertEqual(tables()['settings'], DRAWN['settings'])
        recipe, policy = rsp.Recipe(DRAWN['canonical_json']), rsp.policy(evidence='full')
        with rsp.run(recipe, {'rows': tables()}, policy) as result:
            self.assertEqual(list(result.rows('out')), [plain(row) for row in DRAWN['rows']])
            self.assertEqual(placed(result.evidence(), 'source'), DRAWN['primary'])
            source = result.manifest['sources']['rows']
            self.assertEqual({name: source[name] for name in DRAWN['source']}, DRAWN['source'])
        self.assertEqual(rsp.inspect(tables(), key=['page', 'table', 'row']), DRAWN['contents'])
        def failure(binding):
            with self.assertRaises(rsp.IresiphiError) as raised:
                rsp.run(recipe, {'rows': binding}, policy)
            return {name: raised.exception.record[name] for name in DRAWN['table_index_2']}
        self.assertEqual(failure(tables(table_index=2)), DRAWN['table_index_2'])
        self.assertEqual(failure(tables(snap_tolerance=2.5))['code'], 'NON_PORTABLE')
        words = rsp.pdf(TABLES, mode='words', ocr='never', table_index=2)
        self.assertEqual(failure(words)['code'], 'INVALID_BINDING')

    def test_a_table_without_lines_parity(self):
        def table(**settings):
            return rsp.pdf(TEXT_TABLES, **{
                'mode': 'table', 'ocr': 'never', 'vertical_strategy': 'text',
                'horizontal_strategy': 'text', 'wrapped_columns': 'Description',
                'repeated_columns': 'Order', 'leave_out': {'Description': ''},
                'number_format': {'thousands': ','}, **settings})

        self.assertEqual(table()['settings'], SPACED['settings'])
        guides = table(explicit_vertical_lines=(50, Decimal('99.5')), explicit_horizontal_lines=[1])
        self.assertEqual(guides['settings']['explicit_vertical_lines'], [50, '99.5'])
        self.assertEqual(guides['settings']['explicit_horizontal_lines'], [1])
        recipe, policy = rsp.Recipe(SPACED['canonical_json']), rsp.policy(evidence='full')
        with rsp.run(recipe, {'rows': table()}, policy) as result:
            self.assertEqual(list(result.rows('out')), [plain(row) for row in SPACED['rows']])
            self.assertEqual(placed(result.evidence(), 'source'), SPACED['primary'])
            source = result.manifest['sources']['rows']
            self.assertEqual({name: source[name] for name in SPACED['source']}, SPACED['source'])
        self.assertEqual(rsp.inspect(table()), SPACED['contents'])
        with self.assertRaises(rsp.IresiphiError) as raised:
            rsp.run(recipe, {'rows': table(wrapped_columns=None)}, policy)
        self.assertEqual({name: raised.exception.record[name] for name in SPACED['not_wrapped']}, SPACED['not_wrapped'])

    def test_a_table_over_several_pages_is_what_rust_and_node_read(self):
        def table(**settings):
            return rsp.pdf(LONG_TABLES, **{
                'mode': 'table', 'ocr': 'never', 'continuation': 'same_columns',
                'stop_at': {'Order': 'Total'}, 'leave_out': {'Order': {'starts_with': 'Carried'}},
                'repeated_columns': 'Order', 'wrapped_columns': 'Item',
                'number_format': {'thousands': ','}, **settings})

        self.assertEqual(table()['settings'], LONG['settings'])
        recipe, policy = rsp.Recipe(LONG['canonical_json']), rsp.policy(evidence='full')
        with rsp.run(recipe, {'rows': table()}, policy) as result:
            self.assertEqual(list(result.rows('out')), [plain(row) for row in LONG['rows']])
            self.assertEqual(placed(result.evidence(), 'source'), LONG['primary'])
            source = result.manifest['sources']['rows']
            self.assertEqual({name: source[name] for name in LONG['source']}, LONG['source'])
        self.assertEqual(rsp.inspect(table(), key=['page', 'table', 'row']), LONG['contents'])
        with self.assertRaises(rsp.IresiphiError) as raised:
            rsp.run(recipe, {'rows': table(continuation='repeated_header')}, policy)
        record = raised.exception.record
        self.assertEqual({name: record[name] for name in LONG['repeated_header']}, LONG['repeated_header'])

    def test_documents_with_labels_are_what_rust_and_node_read(self):
        def invoices(**settings):
            total = {'box': (300, Decimal('420.5'), -2, 14), 'value_regex': '[0-9,.]+'}
            return rsp.pdf(DOCUMENTS, **{
                'mode': 'document', 'ocr': 'never', 'starts_at': 'Invoice number',
                'labels': {'Bill to': {'direction': 'below', 'lines': 2, 'stop_at': '7'}, 'Total due': total},
                'outside_bbox': (40, 195, 360, 245), 'date_format': 'DD/MM/YYYY',
                'number_format': {'thousands': ','}, **settings})

        self.assertEqual(invoices()['settings'], LABELED['settings'])
        written = invoices(labels={'a': 'left', 'b': {'text': ('B', 'b')}})['settings']['labels']
        self.assertEqual(written, {'a': 'left', 'b': {'text': ['B', 'b']}})
        lines = rsp.pdf(DOCUMENTS, mode='table', ocr='never', number_format={'thousands': ','})
        recipe, policy = rsp.Recipe(LABELED['canonical_json']), rsp.policy(evidence='full')
        with rsp.run(recipe, {'invoices': invoices(), 'lines': lines}, policy) as result:
            self.assertEqual(list(result.rows('found')), [plain(row) for row in LABELED['rows']])
            self.assertEqual(placed(result.evidence('candidate'), 'candidate'), LABELED['candidate'])
            source = result.manifest['sources']['invoices']
            self.assertEqual({name: source[name] for name in LABELED['source']}, LABELED['source'])
        for name, shows in (('contents', False), ('contents_with_values', True)):
            contents = rsp.inspect(invoices(), key=['file', 'page'], policy=rsp.policy(diagnostic_values=shows))
            self.assertEqual(contents, LABELED[name])
        with self.assertRaises(rsp.IresiphiError) as raised:
            rsp.run(recipe, {'invoices': invoices(starts_at=None), 'lines': lines}, policy)
        record = raised.exception.record
        self.assertEqual({name: record[name] for name in LABELED['without_starts_at']}, LABELED['without_starts_at'])

    def test_a_limit_can_be_set(self):
        for limit in ('pdf_pages', 'pdf_stream_bytes', 'pdf_tokens'):
            failure = self.failure(words(), limits={limit: 1})
            self.assertEqual(failure['code'], 'RESOURCE_LIMIT')
            self.assertTrue(failure['message'].endswith(f'limits.{limit}'), failure['message'])
            self.assertEqual(run(words(), limits={limit: 100_000}).manifest['limits'][limit], 100_000)
        self.assertNotIn('pdf_pages', run(words()).manifest['limits'])

    def test_relative_bounds_and_layout_viewer(self):
        from iresiphi.pdf_layout import html

        binding = rsp.pdf(
            DOCUMENTS,
            mode='document',
            ocr='never',
            labels={
                'Buyer': {
                    'below': ('Bill to',),
                    'above': 'Total due',
                    'left_of': 'Invoice number',
                },
                'Fallback': {'area': (Decimal('40.00'), 90, 200, 160)},
            },
        )
        self.assertEqual(
            binding['settings']['labels']['Buyer'],
            {'below': ['Bill to'], 'above': 'Total due', 'left_of': 'Invoice number'},
        )
        self.assertEqual(
            binding['settings']['labels']['Fallback'],
            {'area': ['40.00', 90, 200, 160]},
        )

        # Inspecting a table with layout=True exposes table columns and renders viewer HTML.
        table_binding = rsp.pdf(TABLES, mode='table', ocr='never', header_rows=2)
        found = rsp.inspect(table_binding, layout=True, policy=rsp.policy(diagnostic_values=True))
        boxes = found['layout']['pages'][0]['boxes']
        columns = [b for b in boxes if b['kind'] == 'column']
        self.assertGreaterEqual(len(columns), 3)
        self.assertEqual(columns[0]['column'], 1)
        self.assertTrue(any(b['kind'] == 'cell' and 'text' in b for b in boxes))
        viewer_html = html(found)
        self.assertIn('Join into group', viewer_html)
        self.assertIn('Auto-suggest landmarks', viewer_html)
        self.assertIn('Table columns', viewer_html)


if __name__ == '__main__':
    unittest.main()
