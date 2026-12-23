-- One row for each item and date, with a rate only when exactly one is valid.
SELECT l.supplier, l.raw, l.date, any_value(rate) AS rate
FROM (SELECT DISTINCT supplier, raw, date FROM {{ ref('stg_invoice_lines') }}) AS l
JOIN {{ ref('stg_mapping') }} AS mapping USING (supplier, raw)
JOIN {{ ref('stg_rates') }} AS rates ON rates.supplier = l.supplier AND rates.item = mapping.item
    AND l.date >= rates.start AND (l.date <= rates."end" OR rates."end" IS NULL)
GROUP BY ALL
HAVING count(*) = 1
