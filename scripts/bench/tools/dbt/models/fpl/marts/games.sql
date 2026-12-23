SELECT player_id, player, team, gw,
       sum("value") FILTER (reason = 'minutes') AS minutes, sum(points) AS points
FROM {{ ref('lines') }}
GROUP BY ALL
HAVING minutes > 0
