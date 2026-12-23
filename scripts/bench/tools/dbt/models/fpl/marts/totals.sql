SELECT player_id, player, team, count(*) AS games, sum(points) AS points,
       round_even(sum(points) / count(*), 2)::DECIMAL(18, 2) AS average, max(points) AS best
FROM {{ ref('games') }}
GROUP BY ALL
