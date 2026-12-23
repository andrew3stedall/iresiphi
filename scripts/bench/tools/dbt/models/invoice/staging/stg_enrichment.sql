SELECT supplier, id, amount::DECIMAL(18, 4) AS amount
FROM read_xlsx('{{ env_var("RAW") }}/enrichment.xlsx', sheet = 'Review', header = true, all_varchar = true)
