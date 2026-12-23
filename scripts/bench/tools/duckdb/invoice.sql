-- Two suppliers' invoice lines checked against dated rates.
CREATE OR REPLACE TEMP VIEW invoice_lines AS
WITH a AS (
    SELECT supplier, date, currency, unnest(lines, recursive := true)
    FROM read_json(getvariable('raw') || '/a.json', maximum_object_size = 1073741824, columns = {
        supplier: 'VARCHAR', date: 'DATE', currency: 'VARCHAR',
        lines: 'STRUCT(invoice VARCHAR, id VARCHAR, item VARCHAR, quantity DECIMAL(18, 4), billed DECIMAL(18, 4))[]'})
), b AS (
    SELECT vendor, issued, currency, unnest(details, recursive := true)
    FROM read_json(getvariable('raw') || '/b.json', maximum_object_size = 1073741824, columns = {
        vendor: 'VARCHAR', issued: 'DATE', currency: 'VARCHAR',
        details: 'STRUCT(invoice VARCHAR, "position" VARCHAR, description VARCHAR, units DECIMAL(18, 4), charge DECIMAL(18, 4))[]'})
)
SELECT supplier, date, currency, invoice, id, item AS raw, quantity, billed FROM a
UNION ALL
SELECT vendor, issued, currency, invoice, "position", description, units, charge FROM b;

CREATE OR REPLACE TABLE review AS
WITH lines AS MATERIALIZED (
    SELECT * FROM invoice_lines
), mapping AS (
    SELECT * FROM read_csv(getvariable('raw') || '/mapping.csv', all_varchar = true)
), rates AS (
    SELECT * FROM read_csv(getvariable('raw') || '/rates.csv',
        types = {supplier: 'VARCHAR', item: 'VARCHAR', rate: 'DECIMAL(18, 4)', start: 'DATE', "end": 'DATE'})
), line_rates AS (  -- one row for each item and date, with a rate only when exactly one is valid
    SELECT l.supplier, l.raw, l.date, any_value(rate) AS rate
    FROM (SELECT DISTINCT supplier, raw, date FROM lines) AS l
    JOIN mapping USING (supplier, raw)
    JOIN rates ON rates.supplier = l.supplier AND rates.item = mapping.item
        AND l.date >= rates.start AND (l.date <= rates."end" OR rates."end" IS NULL)
    GROUP BY ALL
    HAVING count(*) = 1
), enrichment AS (
    SELECT supplier, id, amount::DECIMAL(18, 4) AS amount
    FROM read_xlsx(getvariable('raw') || '/enrichment.xlsx', sheet = 'Review', header = true, all_varchar = true)
), components AS (
    SELECT supplier, invoice, line, sum(amount) AS amount
    FROM read_csv(getvariable('raw') || '/components.csv', types = {invoice: 'VARCHAR', line: 'VARCHAR', amount: 'DECIMAL(18, 4)'})
    GROUP BY ALL
)
SELECT l.supplier, l.invoice, l.id, l.currency, l.billed, enrichment.amount AS enriched,
       components.amount AS components,
       round_even(l.quantity * line_rates.rate, 2) AS expected, l.billed - expected AS variance
FROM lines AS l
LEFT JOIN line_rates USING (supplier, raw, date)
LEFT JOIN enrichment ON enrichment.supplier = l.supplier AND enrichment.id = l.id
LEFT JOIN components ON components.supplier = l.supplier AND components.invoice = l.invoice AND components.line = l.id;

CREATE OR REPLACE VIEW a_review AS SELECT * FROM review WHERE supplier = 'A';
CREATE OR REPLACE VIEW b_review AS SELECT * FROM review WHERE supplier = 'B';
