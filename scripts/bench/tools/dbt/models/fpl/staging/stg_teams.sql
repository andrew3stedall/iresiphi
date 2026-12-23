SELECT unnest(teams, recursive := true)
FROM read_json('{{ env_var("RAW") }}/*/bootstrap-static.json', columns = {teams: 'STRUCT(id BIGINT, name VARCHAR)[]'})
