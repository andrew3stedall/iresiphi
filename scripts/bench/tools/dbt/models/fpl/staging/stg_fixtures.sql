SELECT id, event FROM read_json('{{ env_var("RAW") }}/*/fixtures.json', columns = {id: 'BIGINT', event: 'BIGINT'})
