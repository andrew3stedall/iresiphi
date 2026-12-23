-- invoice.sql with a status and reason on every line: how many records each lookup found.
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
), mapped AS (
    SELECT l.supplier, l.raw, l.date, count(mapping.item) AS mappings_found, any_value(mapping.item) AS item
    FROM (SELECT DISTINCT supplier, raw, date FROM lines) AS l
    LEFT JOIN mapping USING (supplier, raw)
    GROUP BY ALL
), line_rates AS (
    SELECT m.supplier, m.raw, m.date, mappings_found, count(rates.rate) AS rates_found,
           CASE WHEN count(rates.rate) = 1 THEN any_value(rates.rate) END AS rate
    FROM mapped AS m
    LEFT JOIN rates ON mappings_found = 1 AND rates.supplier = m.supplier AND rates.item = m.item
        AND m.date >= rates.start AND (m.date <= rates."end" OR rates."end" IS NULL)
    GROUP BY ALL
), enrichment AS (
    SELECT supplier, id, count(*) AS enrichments_found,
           CASE WHEN count(*) = 1 THEN any_value(amount::DECIMAL(18, 4)) END AS amount
    FROM read_xlsx(getvariable('raw') || '/enrichment.xlsx', sheet = 'Review', header = true, all_varchar = true)
    GROUP BY ALL
), components AS (
    SELECT supplier, invoice, line, sum(amount) AS amount
    FROM read_csv(getvariable('raw') || '/components.csv', types = {invoice: 'VARCHAR', line: 'VARCHAR', amount: 'DECIMAL(18, 4)'})
    GROUP BY ALL
)
SELECT l.supplier, l.invoice, l.id, l.currency, l.billed, enrichment.amount AS enriched,
       components.amount AS components,
       round_even(l.quantity * line_rates.rate, 2) AS expected, l.billed - expected AS variance,
       CASE WHEN greatest(mappings_found, rates_found, enrichments_found) > 1 THEN 'ambiguous'
            WHEN mappings_found = 1 AND rates_found = 1 AND enrichments_found = 1 THEN 'matched'
            ELSE 'unmatched' END AS _status,
       nullif(concat_ws('; ',
           CASE WHEN mappings_found <> 1 THEN 'mapping found ' || mappings_found END,
           CASE WHEN rates_found <> 1 THEN 'rates found ' || rates_found END,
           CASE WHEN coalesce(enrichments_found, 0) <> 1 THEN 'enrichment found ' || coalesce(enrichments_found, 0) END), '') AS _reason
FROM lines AS l
LEFT JOIN line_rates USING (supplier, raw, date)
LEFT JOIN enrichment ON enrichment.supplier = l.supplier AND enrichment.id = l.id
LEFT JOIN components ON components.supplier = l.supplier AND components.invoice = l.invoice AND components.line = l.id;

CREATE OR REPLACE VIEW a_review AS SELECT * FROM review WHERE supplier = 'A';
CREATE OR REPLACE VIEW b_review AS SELECT * FROM review WHERE supplier = 'B';
