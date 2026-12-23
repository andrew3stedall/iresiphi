SELECT * FROM read_csv('{{ env_var("RAW") }}/rates.csv',
    types = {supplier: 'VARCHAR', item: 'VARCHAR', rate: 'DECIMAL(18, 4)', start: 'DATE', "end": 'DATE'})
