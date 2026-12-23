SELECT * FROM read_csv('{{ env_var("RAW") }}/mapping.csv', all_varchar = true)
