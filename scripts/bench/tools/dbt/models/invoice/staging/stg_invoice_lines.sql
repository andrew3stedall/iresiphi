{{ config(materialized='table') }}  -- two models read it, and a view would parse the JSON twice
WITH a AS (
    SELECT supplier, date, currency, unnest(lines, recursive := true)
    FROM read_json('{{ env_var("RAW") }}/a.json', maximum_object_size = 1073741824, columns = {
        supplier: 'VARCHAR', date: 'DATE', currency: 'VARCHAR',
        lines: 'STRUCT(invoice VARCHAR, id VARCHAR, item VARCHAR, quantity DECIMAL(18, 4), billed DECIMAL(18, 4))[]'})
), b AS (
    SELECT vendor, issued, currency, unnest(details, recursive := true)
    FROM read_json('{{ env_var("RAW") }}/b.json', maximum_object_size = 1073741824, columns = {
        vendor: 'VARCHAR', issued: 'DATE', currency: 'VARCHAR',
        details: 'STRUCT(invoice VARCHAR, "position" VARCHAR, description VARCHAR, units DECIMAL(18, 4), charge DECIMAL(18, 4))[]'})
)
SELECT supplier, date, currency, invoice, id, item AS raw, quantity, billed FROM a
UNION ALL
SELECT vendor, issued, currency, invoice, "position", description, units, charge FROM b
