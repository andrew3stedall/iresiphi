# Quickstart: from an API to finished tables

One script fetches raw responses from the Fantasy Premier League (FPL) API and turns them
into season totals and a rolling average for each player. It needs no account, no other
package and no input files. The whole script is
[`examples/quickstart/fpl.py`](../examples/quickstart/fpl.py), and
[`bindings/node/examples/fpl.ts`](../bindings/node/examples/fpl.ts) is the same recipe in
TypeScript, with the same hash.

FPL gives each footballer points for what they do in a match. The API answers in three
shapes, and no single one has the answer:

| Response | What it holds |
| --- | --- |
| `event/1/live`, one for each gameweek | Every points line, nested three levels deep: player, match, reason |
| `fixtures` | The gameweek of each match |
| `bootstrap-static` | The names of players and teams, and which gameweeks have finished |

## Install

Supported wheels target Linux x86_64 (glibc 2.28 or later) and CPython 3.12 to 3.15.
Experimental wheels are also published on [PyPI](https://pypi.org/project/iresiphi/) for
Linux ARM64, macOS Apple Silicon, and Windows x86_64. See the [support matrix](support.md)
for everything else.

### From PyPI

Copy [`examples/quickstart/fpl.py`](../examples/quickstart/fpl.py) into a new directory, and
run it directly with [uv](https://docs.astral.sh/uv/) (the script's inline metadata selects
CPython 3.12 to 3.15 and installs `iresiphi` from PyPI):

```sh
uv run fpl.py
```

To add `iresiphi` to a project instead:

```sh
uv add iresiphi
```

Or install into a virtual environment (`uv venv --python 3.12 && uv pip install iresiphi`).
Without `uv`, use `python3.12 -m venv .venv && .venv/bin/pip install iresiphi && .venv/bin/python fpl.py`.

### From a source checkout

To install from a clone of this repository, you also need Rust 1.94.0 (pinned in
`rust-toolchain.toml`) and a C compiler. From the repository root:

```sh
uv venv --python 3.12
uv pip install .
.venv/bin/python examples/quickstart/fpl.py
```

Pass `--python 3.13`, `3.14` or `3.15` for those versions (or use `python3.12 -m venv .venv`
and `.venv/bin/pip install .` without `uv`). `uv` invokes the pinned `maturin` build backend
in `pyproject.toml` to compile the Rust extension; the first source build takes several
minutes.

In either setup, the installed package has no Python dependencies.

## 1. Describe the raw JSON

A `Record` says what one record is and what makes it unique. The first is one points line:
player 1 earned 4 points in match 7 for `goals_scored`.

```python
class Score(rsp.Record, identity=["player_id", "fixture_id", "reason"]):
    player_id = rsp.integer()
    fixture_id = rsp.integer()
    reason = rsp.text()      # "minutes", "goals_scored", "bonus", ...
    value = rsp.integer()    # such as 90 minutes or 2 goals
    points = rsp.integer()   # the points earned for it
```

A source says where the records are. `nested` goes down one array at a time and says which
fields to pick up at each level, so the JSON stays as the API sent it:

```python
scores = rsp.source("scores", Score, nested=[
    ("/elements", {"player_id": "/id"}),
    ("/explain", {"fixture_id": "/fixture"}),
    ("/stats", {"reason": "/identifier", "value": "/value", "points": "/points"}),
])
fixtures = rsp.source("fixtures", Fixture, array="")
players = rsp.source("players", Player, array="/elements")
teams = rsp.source("teams", Team, array="/teams")
```

`array=""` means that the response is itself the list of records. The recipe names no URL
and no file. `players` and `teams` are two sources in the same response.

## 2. Join

A lookup finds the one record that matches. The points lines do not say which gameweek
they belong to, so that comes from the match, and the names come from the players and teams:

```python
fixture = scores.lookup(fixtures, on={"id": scores.fixture_id})
player = scores.lookup(players, on={"id": scores.player_id})
team = player.lookup(teams, on={"id": player.team})
lines = rsp.output("lines", one_row_per=scores, columns={
    "player_id": scores.player_id, "player": player.web_name, "team": team.name, "gw": fixture.event,
    "reason": scores.reason, "value": scores.value, "points": scores.points,
})
```

`team` is the player's current club, because that is all the API says. It is also shown for
games played before a transfer.

## 3. Aggregate

Points lines become games, and games become totals. An output can read the output before it:

```python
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
```

The filter drops the gameweeks in which a player was listed but did not play.

`games` has one row per player and gameweek. When a team plays twice in one gameweek, the
two matches count as one game. The example keeps this for simplicity. To separate them,
put `scores.fixture_id` in the columns of `lines`, group `games` and `rolling` by it as well,
and order the window of the next step by it after `gw`.

## 4. Roll

The rolling average reads the two rows before each row with `lag`:

```python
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
```

It covers the last three games **the player appeared in**, not the last three gameweeks. A
player who missed a month is averaged over the games on either side of it.

The first two games have no average, because there are not three to average yet. Their
`rolling_3` is `None` and their `_status` is `incomplete`. Nothing is dropped or guessed.

## 5. Fetch and run

Fetching is plain Python. `rsp.json` takes the bytes of each response as they arrived, and a
list of responses is read as one source:

```python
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
```

```python
if __name__ == "__main__":
    with rsp.run(recipe, fetch_all()) as result:
        top = sorted(result.rows("totals"), key=lambda row: -row["points"])[:5]
        for row in top:
            print(row["player"], row["team"], row["games"], row["points"], row["average"])
        print(f"{top[0]['player']}, game by game")
        for row in sorted(result.rows("rolling"), key=lambda row: row["gw"]):
            if row["player_id"] == top[0]["player_id"]:
                print(row["gw"], row["points"], row["rolling_3"], row["_status"])
```

On the invented responses that the tests use, it prints:

```text
Ash Alder 4 28 7.00
Brook Birch 3 14 4.67
Ely Alder 1 1 1.00
Drew Dune 2 -2 -1.00
Ash, game by game
1 9 None incomplete
2 2 None incomplete
3 5 5.33 matched
4 12 6.33 matched
```

The columns of the first part are the player, team, games, points and average. Yours will
show real players, and will change each week. Before the first gameweek of a season
finishes, and when the API cannot be reached, the script says so and stops.

Ash played twice in gameweek 3, which is one row here. Brook missed gameweek 2, so Brook's
one rolling average, 4.67, is of gameweeks 1, 3 and 4.

On 23 December 2026, a run of this recipe on the live API gave the official season points
for all 469 players who had played.

## Next

- [One recipe, every month's files](monthly-files.md) saves a recipe, runs it on new
  deliveries, traces what did not resolve, and repairs it when a file changes shape.
- [Write a recipe in Python](authoring.md) covers summaries, details, populations and stacks.
- [Python developer reference](wiki/README.md) documents every class, function and expression.
- [Node.js bindings](node.md) and [Use the Rust crate](rust.md) show how to run the same saved `.iresiphi` file from TypeScript or Rust.
- The [support matrix](support.md) lists the supported sources, platforms and limits.
