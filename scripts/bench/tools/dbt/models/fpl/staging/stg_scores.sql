WITH elements AS (
    SELECT unnest(elements, recursive := false) AS e
    FROM read_json('{{ env_var("RAW") }}/*/live/*.json', columns = {
        elements: 'STRUCT(id BIGINT, explain STRUCT(fixture BIGINT, stats STRUCT(identifier VARCHAR, points BIGINT, "value" BIGINT)[])[])[]'})
), matches AS (
    SELECT e.id AS player_id, unnest(e.explain) AS m FROM elements
), scores AS (
    SELECT player_id, m.fixture AS fixture_id, unnest(m.stats) AS s FROM matches
)
SELECT player_id, fixture_id, s.identifier AS reason, s."value" AS "value", s.points AS points
FROM scores
