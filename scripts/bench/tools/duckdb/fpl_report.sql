-- fpl.sql with a status and reason on every row: how many records each lookup found.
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
    SELECT id, any_value(event) AS event, count(*) AS found
    FROM read_json(getvariable('raw') || '/*/fixtures.json', columns = {id: 'BIGINT', event: 'BIGINT'})
    GROUP BY id
), bootstrap AS (
    SELECT * FROM read_json(getvariable('raw') || '/*/bootstrap-static.json', columns = {
        elements: 'STRUCT(id BIGINT, web_name VARCHAR, team BIGINT)[]', teams: 'STRUCT(id BIGINT, name VARCHAR)[]'})
), players AS (
    SELECT id, any_value(web_name) AS web_name, any_value(team) AS team, count(*) AS found
    FROM (SELECT unnest(elements, recursive := true) FROM bootstrap) GROUP BY id
), teams AS (
    SELECT id, any_value(name) AS name, count(*) AS found
    FROM (SELECT unnest(teams, recursive := true) FROM bootstrap) GROUP BY id
), found AS (
    SELECT scores.*,
           CASE WHEN players.found = 1 THEN players.web_name END AS player,
           CASE WHEN players.found = 1 AND teams.found = 1 THEN teams.name END AS team,
           CASE WHEN fixtures.found = 1 THEN fixtures.event END AS gw,
           coalesce(fixtures.found, 0) AS fixtures_found, coalesce(players.found, 0) AS players_found,
           CASE WHEN players.found = 1 THEN coalesce(teams.found, 0) ELSE 0 END AS teams_found
    FROM scores
    LEFT JOIN fixtures ON fixtures.id = fixture_id
    LEFT JOIN players ON players.id = player_id
    LEFT JOIN teams ON teams.id = players.team
)
SELECT player_id, player, team, gw, s.identifier AS reason, s."value" AS "value", s.points AS points,
       CASE WHEN greatest(fixtures_found, players_found, teams_found) > 1 THEN 'ambiguous'
            WHEN least(fixtures_found, players_found, teams_found) = 0 THEN 'unmatched'
            ELSE 'matched' END AS _status,
       nullif(concat_ws('; ',
           CASE WHEN fixtures_found <> 1 THEN 'fixture found ' || fixtures_found END,
           CASE WHEN players_found <> 1 THEN 'player found ' || players_found END,
           CASE WHEN teams_found <> 1 THEN 'team found ' || teams_found END), '') AS _reason
FROM found;

CREATE OR REPLACE TABLE games AS
SELECT player_id, player, team, gw,
       sum("value") FILTER (reason = 'minutes') AS minutes, sum(points) AS points,
       CASE WHEN bool_and(_status = 'matched') THEN 'matched' ELSE 'incomplete' END AS _status
FROM lines
GROUP BY ALL
HAVING minutes > 0;

CREATE OR REPLACE TABLE totals AS
SELECT player_id, player, team, count(*) AS games, sum(points) AS points,
       round_even(sum(points) / count(*), 2)::DECIMAL(18, 2) AS average, max(points) AS best,
       CASE WHEN bool_and(_status = 'matched') THEN 'matched' ELSE 'incomplete' END AS _status
FROM games
GROUP BY ALL;

CREATE OR REPLACE TABLE rolling AS
SELECT player_id, player, gw, points,
       CASE WHEN count(*) OVER last3 = 3 THEN round_even(sum(points) OVER last3 / 3, 2)::DECIMAL(18, 2) END AS rolling_3,
       CASE WHEN count(*) OVER last3 = 3 AND bool_and(_status = 'matched') OVER last3 THEN 'matched' ELSE 'incomplete' END AS _status,
       CASE WHEN count(*) OVER last3 < 3 THEN 'only ' || count(*) OVER last3 || ' games' END AS _reason
FROM games
WINDOW last3 AS (PARTITION BY player_id ORDER BY gw ROWS BETWEEN 2 PRECEDING AND CURRENT ROW);
