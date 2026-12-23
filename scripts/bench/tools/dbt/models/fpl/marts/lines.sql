SELECT player_id, web_name AS player, teams.name AS team, event AS gw, reason, "value", points
FROM {{ ref('stg_scores') }}
LEFT JOIN {{ ref('stg_fixtures') }} AS fixtures ON fixtures.id = fixture_id
LEFT JOIN {{ ref('stg_players') }} AS players ON players.id = player_id
LEFT JOIN {{ ref('stg_teams') }} AS teams ON teams.id = players.team
