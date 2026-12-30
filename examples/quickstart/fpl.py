# /// script
# requires-python = ">=3.12,<3.16"
# dependencies = ["iresiphi"]
# ///
"""Season totals and a 3-game rolling average of FPL points, straight from the API."""
import json
import sys
from urllib.request import urlopen

import iresiphi as rsp


# 1. Describe the raw JSON
class Score(rsp.Record, identity=["player_id", "fixture_id", "reason"]):
    player_id = rsp.integer()
    fixture_id = rsp.integer()
    reason = rsp.text()      # "minutes", "goals_scored", "bonus", ...
    value = rsp.integer()    # such as 90 minutes or 2 goals
    points = rsp.integer()   # the points earned for it


class Fixture(rsp.Record, identity="id"):
    id = rsp.integer()
    event = rsp.integer(nullable=True)   # the gameweek


class Player(rsp.Record, identity="id"):
    id = rsp.integer()
    web_name = rsp.text()
    team = rsp.integer()


class Team(rsp.Record, identity="id"):
    id = rsp.integer()
    name = rsp.text()


scores = rsp.source("scores", Score, nested=[
    ("/elements", {"player_id": "/id"}),
    ("/explain", {"fixture_id": "/fixture"}),
    ("/stats", {"reason": "/identifier", "value": "/value", "points": "/points"}),
])
fixtures = rsp.source("fixtures", Fixture, array="")
players = rsp.source("players", Player, array="/elements")
teams = rsp.source("teams", Team, array="/teams")

# 2. Join them
fixture = scores.lookup(fixtures, on={"id": scores.fixture_id})
player = scores.lookup(players, on={"id": scores.player_id})
team = player.lookup(teams, on={"id": player.team})
lines = rsp.output("lines", one_row_per=scores, columns={
    "player_id": scores.player_id, "player": player.web_name, "team": team.name, "gw": fixture.event,
    "reason": scores.reason, "value": scores.value, "points": scores.points,
})

# 3. Aggregate: points lines -> games -> player totals
minutes = lines.value.sum(where=lines.reason == "minutes")
games = rsp.output("games", one_row_per=[lines.player_id, lines.player, lines.team, lines.gw], columns={
    "minutes": minutes,
    "points": lines.points.sum(),
}, filter=minutes > 0)
totals = rsp.output("totals", one_row_per=[games.player_id, games.player, games.team], columns={
    "games": rsp.count(games),
    "points": games.points.sum(),
    "average": games.points.average(scale=2),
    "best": games.points.max(),
})

# 4. Rolling average of this game and the previous two
by_player = {"value": "points", "partition_by": ["player_id"], "order_by": [{"field": "gw"}]}
lagged = rsp.window("lagged", over=games, columns={
    "prev1": {"function": "lag", "offset": 1, **by_player},
    "prev2": {"function": "lag", "offset": 2, **by_player},
})
last3 = lagged.points.sum() + lagged.prev1.single() + lagged.prev2.single()
rolling = rsp.output("rolling", one_row_per=[lagged.player_id, lagged.player, lagged.gw], columns={
    "points": lagged.points.sum(),
    "rolling_3": last3.to_decimal().divide(3, scale=2),
})
recipe = rsp.recipe("Player form from raw FPL", [lines, games, totals, lagged, rolling])


# 5. Fetch the responses and run the recipe on them
def fetch(endpoint):
    try:
        with urlopen(f"https://fantasy.premierleague.com/api/{endpoint}/", timeout=30) as response:
            return response.read()
    except OSError as error:
        sys.exit(f"Cannot reach the FPL API: {error}")


def fetch_all():
    bootstrap = fetch("bootstrap-static")
    finished = [event["id"] for event in json.loads(bootstrap)["events"] if event["finished"]]
    if not finished:
        sys.exit("No gameweek of this season has finished yet, so there are no points to add up.")
    return {
        "players": rsp.json(bootstrap),
        "teams": rsp.json(bootstrap),
        "fixtures": rsp.json(fetch("fixtures")),
        "scores": rsp.json([fetch(f"event/{gw}/live") for gw in finished]),
    }


if __name__ == "__main__":
    with rsp.run(recipe, fetch_all()) as result:
        top = sorted(result.rows("totals"), key=lambda row: -row["points"])[:5]
        for row in top:
            print(row["player"], row["team"], row["games"], row["points"], row["average"])
        print(f"{top[0]['player']}, game by game")
        for row in sorted(result.rows("rolling"), key=lambda row: row["gw"]):
            if row["player_id"] == top[0]["player_id"]:
                print(row["gw"], row["points"], row["rolling_3"], row["_status"])
