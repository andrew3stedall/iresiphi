-- Player form from saved FPL responses: score lines, games, season totals and a rolling average.
CREATE OR REPLACE TABLE lines AS
WITH elements AS (
    SELECT unnest(elements, recursive := false) AS e
    FROM read_json(getvariable('raw') || '/*/live/*.json', columns = {
        elements: 'STRUCT(id BIGINT, explain STRUCT(fixture BIGINT, stats STRUCT(identifier VARCHAR, points BIGINT, "value" BIGINT)[])[])[]'})
), matches AS (
    SELECT e.id AS player_id, unnest(e.explain) AS m FROM elements
), scores AS (
    SELECT player_id, m.fixture AS fixture_id, unnest(m.stats) AS s FROM matches
), fixtures AS (
    SELECT id, event FROM read_json(getvariable('raw') || '/*/fixtures.json', columns = {id: 'BIGINT', event: 'BIGINT'})
), bootstrap AS (
    SELECT * FROM read_json(getvariable('raw') || '/*/bootstrap-static.json', columns = {
        elements: 'STRUCT(id BIGINT, web_name VARCHAR, team BIGINT)[]', teams: 'STRUCT(id BIGINT, name VARCHAR)[]'})
), players AS (
    SELECT unnest(elements, recursive := true) FROM bootstrap
), teams AS (
    SELECT unnest(teams, recursive := true) FROM bootstrap
)
SELECT player_id, web_name AS player, teams.name AS team, event AS gw,
       s.identifier AS reason, s."value" AS "value", s.points AS points
FROM scores
LEFT JOIN fixtures ON fixtures.id = fixture_id
LEFT JOIN players ON players.id = player_id
LEFT JOIN teams ON teams.id = players.team;

CREATE OR REPLACE TABLE games AS
SELECT player_id, player, team, gw,
       sum("value") FILTER (reason = 'minutes') AS minutes, sum(points) AS points
FROM lines
GROUP BY ALL
HAVING minutes > 0;

CREATE OR REPLACE TABLE totals AS
SELECT player_id, player, team, count(*) AS games, sum(points) AS points,
       round_even(sum(points) / count(*), 2)::DECIMAL(18, 2) AS average, max(points) AS best
FROM games
GROUP BY ALL;

CREATE OR REPLACE TABLE rolling AS
SELECT player_id, player, gw, points,
       CASE WHEN count(*) OVER last3 = 3 THEN round_even(sum(points) OVER last3 / 3, 2)::DECIMAL(18, 2) END AS rolling_3
FROM games
WINDOW last3 AS (PARTITION BY player_id ORDER BY gw ROWS BETWEEN 2 PRECEDING AND CURRENT ROW);
