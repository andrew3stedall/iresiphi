import {Recipe, run, inspect, load, csv, json, pdf, sqlite, xlsx, IresiphiError, Scalar, plan, type Policy} from '..';
async function example(document: string) {
  const recipe = new Recipe(document);
  const hash: string = recipe.hash;
  const signal = new AbortController().signal;
  const result = await run(recipe, {orders: {path: '/data/sales.sqlite', adapter: 'sqlite', settings: {table: 'orders'}}}, {allowed_read_roots: ['/data'], allowed_output_roots: [], placement: 'prefer_source'}, {signal});
  const pipeline = plan(recipe, {}, {allowed_read_roots: [], allowed_output_roots: []});
  pipeline.explain();
  const deferredResult = await pipeline.collect({signal});
  deferredResult.close();
  const value: Scalar = result.batch('review')[0].amount;
  const count: bigint = result.rowCount('review');
  const status: string = result.status;
  for (const batch of result.batches('review', 10)) console.log(batch, value, count, status, hash);
  result.close(); recipe.close();
}
async function files(recipe: Recipe) {
  const named = {orders: csv('orders.csv', {nullTokens: ['']}), review: xlsx('a.xlsx', {sheet: 'Review'}), second: xlsx('a.xlsx', {sheet: 2}), block: xlsx('a.xlsx', {range: 'Orders'})};
  await run(recipe, named);
  await run(recipe, named, {destination: 'out', policy: {limits: {batch_rows: 10}}});
  for (const row of (await plan(load('a.iresiphi'), named).collect()).rows('review')) { const value: Scalar = row.amount; void value; }
  recipe.save('a.iresiphi');
  // @ts-expect-error a run needs the name of the sheet
  await run(recipe, {review: xlsx('a.xlsx', {headerRow: 2})});
  // @ts-expect-error a run needs the name of the table
  await run(recipe, {orders: sqlite('a.sqlite')});
  const found = await inspect(xlsx('a.xlsx'), {key: 'id', policy: {diagnostic_values: true}});
  for (const column of found.tables[0].columns) {
    const [first] = column.reads_as;
    csv('sales.csv', {dateFormat: first.date_format, numberFormat: first.number_format});
    xlsx('a.xlsx', {sheet: found.tables[0].sheet ?? '', decimalQuantization: first.decimal_quantization && {[column.name]: first.decimal_quantization}});
    const blank: bigint = column.blank; void blank;
  }
  csv('sales.csv', {dateFormat: 'DD/MM/YYYY', numberFormat: {thousands: ',', symbol: '$'}});
  csv('sales.csv', {dateFormat: {sold: 'DD/MM/YYYY'}, numberFormat: {amount: {decimal: ','}}});
  csv('sales.csv', {headerRow: 3, encoding: 'utf-16', leaveOut: {Invoice: ['Total', ''], Shop: {starts_with: 'Printed'}}});
  csv(['january.csv', 'february.csv'], {headerRow: 3});
  interface Order {id: number}
  const parsed: Order[] = [{id: 1}];
  await run(recipe, {orders: json(new Uint8Array()), review: json([parsed, Buffer.from('{}'), 'a.json'], {dateFormat: 'DD/MM/YYYY'})});
  await run(recipe, {orders: json(await (await fetch('https://example.com')).json())});
  // @ts-expect-error only JSON is read from memory
  csv(new Uint8Array());
  // @ts-expect-error a database is one file
  sqlite(['a.sqlite', 'b.sqlite'], {table: 'orders'});
  const read = await run(recipe, {words: pdf('a.pdf', {mode: 'words', ocr: 'never', fieldBboxes: false})});
  const place = read.evidence('candidate')[0].field_locations?.text?.[0];
  if (place) { const page: bigint = place.page; const [left, , , bottom]: string[] = place.bbox; void [page, left, bottom, place.confidence?.length]; }
  // @ts-expect-error text in scans is not recognized yet, so this has to be said
  pdf('a.pdf', {mode: 'words'});
  // @ts-expect-error text in scans is not recognized yet
  pdf('a.pdf', {mode: 'words', ocr: 'auto'});
  pdf('a.pdf', {mode: 'lines', ocr: 'never'});
  pdf('a.pdf', {mode: 'blocks', ocr: 'never'});
  // @ts-expect-error a page is no record
  pdf('a.pdf', {mode: 'pages', ocr: 'never'});
  // @ts-expect-error what is a record has to be said
  pdf('a.pdf', {ocr: 'never'});
  const pages = (await inspect(pdf('a.pdf', {mode: 'words', ocr: 'never', units: 'normalized'}))).pages;
  const scans: bigint | undefined = pages?.content.only_images;
  const turned: boolean | undefined = pages?.groups.some(group => group.rotation === 90n && group.content === 'neither');
  void [scans, turned];
  // @ts-expect-error places are in points or parts of the page
  pdf('a.pdf', {mode: 'words', ocr: 'never', units: 'pixels'});
  // @ts-expect-error there is no such setting
  pdf('a.pdf', {mode: 'words', ocr: 'never', pages: 1});
  pdf(['a.pdf'], {mode: 'words', ocr: 'never'});
  const table = pdf('a.pdf', {mode: 'table', ocr: 'never', columns: ['Item', null], repeatedColumns: ['Item'], pages: [1, '3-'], crop: [0, 0, '99.5', 100], numberFormat: {thousands: ','}});
  const drawn: bigint | undefined = (await inspect(table)).tables[0]?.drawn?.[0]?.page;
  void drawn;
  pdf('a.pdf', {mode: 'table', ocr: 'never', verticalStrategy: 'explicit', explicitVerticalLines: [50, '99.5'], horizontalStrategy: 'text', wrappedColumns: ['Item']});
  pdf('a.pdf', {mode: 'table', ocr: 'never', continuation: 'same_columns', stopAt: {Item: {starts_with: 'Total'}}});
  pdf('a.pdf', {mode: 'table', ocr: 'never', labels: {invoice: {text: 'Invoice number'}, date: 'right'}, startsAt: 'invoice', columns: {item: 'Item code'}});
  // @ts-expect-error
  pdf('a.pdf', {mode: 'table', ocr: 'never', columns: {item: null}});
  const invoices = pdf('a.pdf', {mode: 'document', ocr: 'never', startsAt: 'Invoice', labels: {'Bill to': 'below', Total: {box: [0, 300, '-2.5', 14], valueRegex: '[0-9.]+', stopAt: 'AUD'}, Order: {text: ['Order', 'PO']}}, dateFormat: 'DD/MM/YYYY'});
  const label: bigint | undefined = (await inspect(invoices)).labels?.[0]?.found;
  void label;
  // @ts-expect-error a value is not somewhere else
  pdf('a.pdf', {mode: 'document', ocr: 'never', labels: {Total: 'up'}});
  // @ts-expect-error a label is written one way or the other
  pdf('a.pdf', {mode: 'document', ocr: 'never', labels: {Total: {text: 'Total', regex: 'Total'}}});
  // @ts-expect-error only a document starts at a label
  pdf('a.pdf', {mode: 'words', ocr: 'never', startsAt: 'Invoice'});
  // @ts-expect-error tables are not joined by such a rule
  pdf('a.pdf', {mode: 'table', ocr: 'never', continuation: 'always'});
  // @ts-expect-error there is no such strategy
  pdf('a.pdf', {mode: 'table', ocr: 'never', verticalStrategy: 'words'});
  // @ts-expect-error only tables have a row of names
  pdf('a.pdf', {mode: 'words', ocr: 'never', headerRow: 2});
  // @ts-expect-error a box has four edges
  pdf('a.pdf', {mode: 'table', ocr: 'never', crop: [0, 0, 100]});
  // @ts-expect-error rows are not left out by how a text ends
  csv('sales.csv', {leaveOut: {Invoice: {ends_with: 'x'}}});
  // @ts-expect-error a number format has no such rule
  csv('sales.csv', {numberFormat: {thousand: ','}});
  // @ts-expect-error a file is named by its type
  await run(recipe, {orders: 'orders.csv'});
  // @ts-expect-error roots come together
  const policy: Policy = {allowed_read_roots: ['/data']};
  void policy;
}
void files;
function error(e: IresiphiError) { console.log(e.code, e.phase, e.record, e.report?.status); }
void example; void error;
// Domain integer transport must never be typed as a JavaScript number.
// @ts-expect-error numbers are excluded from scalar results
const rounded: Scalar = 9223372036854775807;
void rounded;

// A consumer can read the diagnostic without casts, including each further fault.
function diagnosticFields(error: import('..').IresiphiError) {
  const {code, phase, severity, context, subject, check, remediation, loosens,
    affected_outputs, affected_count, count_status, samples, samples_truncated, values} = error;
  const record: import('..').Diagnostic = {code, phase, severity, context, subject, check, remediation,
    message: error.record.message, loosens, affected_outputs, affected_count, count_status, samples,
    samples_truncated, values, others: error.record.others};
  const stored: import('..').StoredAs = 'timestamp';
  const reading: import('..').Reading['type'] = stored;
  return [record, reading, error.report, error.report_id, error.record.report_id, error.others];
}
