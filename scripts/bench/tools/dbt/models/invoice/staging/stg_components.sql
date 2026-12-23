SELECT id, supplier, invoice, line, amount
FROM read_csv('{{ env_var("RAW") }}/components.csv', types = {invoice: 'VARCHAR', line: 'VARCHAR', amount: 'DECIMAL(18, 4)'})
