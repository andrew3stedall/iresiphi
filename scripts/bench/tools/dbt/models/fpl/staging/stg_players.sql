SELECT unnest(elements, recursive := true)
FROM read_json('{{ env_var("RAW") }}/*/bootstrap-static.json', columns = {elements: 'STRUCT(id BIGINT, web_name VARCHAR, team BIGINT)[]'})
