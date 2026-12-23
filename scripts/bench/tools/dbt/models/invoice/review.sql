WITH components AS (
    SELECT supplier, invoice, line, sum(amount) AS amount
    FROM {{ ref('stg_components') }}
    GROUP BY ALL
)
SELECT l.supplier, l.invoice, l.id, l.currency, l.billed, enrichment.amount AS enriched,
       components.amount AS components,
       round_even(l.quantity * line_rates.rate, 2) AS expected, l.billed - expected AS variance
FROM {{ ref('stg_invoice_lines') }} AS l
LEFT JOIN {{ ref('line_rates') }} AS line_rates USING (supplier, raw, date)
LEFT JOIN {{ ref('stg_enrichment') }} AS enrichment ON enrichment.supplier = l.supplier AND enrichment.id = l.id
LEFT JOIN components ON components.supplier = l.supplier AND components.invoice = l.invoice AND components.line = l.id
