SELECT player_id, player, gw, points,
       CASE WHEN count(*) OVER last3 = 3 THEN round_even(sum(points) OVER last3 / 3, 2)::DECIMAL(18, 2) END AS rolling_3
FROM {{ ref('games') }}
WINDOW last3 AS (PARTITION BY player_id ORDER BY gw ROWS BETWEEN 2 PRECEDING AND CURRENT ROW)
