"""Write the raw files that the tool comparison reads. Everything in them is invented.

FPL player form: responses in the shape and size of the FPL API's. One league has 20 teams,
686 players and 16 gameweeks, about 15,000 score lines. A larger size is more leagues with
their own IDs, so each file stays the size the API sends.

Invoice review: the files of scripts/generate_fixture.py, with three changes. In every
1,000 lines, two items have no mapping and two have two rates valid on the invoice date, and
each supplier has rates that ended or have not started. One ends on the invoice date, which is
the first day it no longer counts.
"""
import csv
import json
import random
import subprocess
import sys
from pathlib import Path

GENERATOR = Path(__file__).resolve().parents[2] / "generate_fixture.py"
INVOICE_DATE = "2026-11-12"   # as generate_fixture.py writes it
TEAMS, PLAYERS, GAMEWEEKS, ALL_GAMEWEEKS = 20, 686, 16, 38
STATS = ["goals_scored", "assists", "clean_sheets", "goals_conceded", "own_goals", "penalties_saved",
         "penalties_missed", "yellow_cards", "red_cards", "saves", "bonus", "bps", "influence", "creativity",
         "threat", "ict_index", "clearances_blocks_interceptions", "recoveries", "tackles",
         "defensive_contribution", "starts", "expected_goals", "expected_assists",
         "expected_goal_involvements", "expected_goals_conceded"]
DETAILS = [f"{name}{suffix}" for name in STATS for suffix in ("", "_rank", "_rank_type", "_per_90")]


def write(path, value):
    path.write_text(json.dumps(value, separators=(",", ":")), encoding="utf-8")


def score_lines(rng):
    """What one player earned in one match: minutes, then a few other reasons."""
    minutes = rng.choice([90, 90, 90, 78, 64, 45, 20, 9])
    lines = [("minutes", 2 if minutes >= 60 else 1, minutes)]
    for reason, chance, each in [("goals_scored", 0.10, 4), ("assists", 0.10, 3), ("clean_sheets", 0.25, 4),
                                 ("goals_conceded", 0.25, -1), ("saves", 0.05, 1), ("yellow_cards", 0.15, -1),
                                 ("bonus", 0.10, 1), ("defensive_contribution", 0.15, 2)]:
        if rng.random() < chance:
            value = rng.choice([1, 1, 1, 2, 3]) if reason in ("goals_scored", "assists", "bonus") else 1
            lines.append((reason, each * value, value))
    return [{"identifier": reason, "points": points, "value": value, "points_modification": 0}
            for reason, points, value in lines]


def league(root, number):
    rng = random.Random(f"iresiphi-tools-v1-{number}")
    team_base, player_base, fixture_base = (number * size for size in (TEAMS, PLAYERS, TEAMS // 2 * ALL_GAMEWEEKS))
    (root / "live").mkdir(parents=True)
    write(root / "bootstrap-static.json", {
        "events": [{"id": gw, "name": f"Gameweek {gw}", "finished": gw <= GAMEWEEKS} for gw in range(1, ALL_GAMEWEEKS + 1)],
        "teams": [{"id": team_base + t + 1, "name": f"Team {team_base + t + 1}", "short_name": f"T{t:02d}",
                   "strength": 3, "played": 0} for t in range(TEAMS)],
        "elements": [{"id": player_base + p + 1, "web_name": f"Player {player_base + p + 1}",
                      "team": team_base + p % TEAMS + 1, "element_type": p % 4 + 1, "news": "", "status": "a",
                      **{name: rng.randrange(500) for name in DETAILS}} for p in range(PLAYERS)],
    })
    fixtures, matches = [], {}
    for gw in range(1, ALL_GAMEWEEKS + 1):
        order = rng.sample(range(TEAMS), TEAMS)
        for home, away in zip(order[::2], order[1::2]):
            number_ = fixture_base + len(fixtures) + 1
            # One match of gameweek 7 is played in gameweek 9, so two teams play twice there.
            played = 9 if gw == 7 and home == order[0] else gw
            unscheduled = gw == ALL_GAMEWEEKS and home == order[0]
            fixtures.append({"id": number_, "event": None if unscheduled else played, "finished": gw <= GAMEWEEKS,
                             "team_h": team_base + home + 1, "team_a": team_base + away + 1,
                             "kickoff_time": None if unscheduled else "2026-08-21T19:00:00Z",
                             "stats": [{"identifier": s, "a": [], "h": [{"value": 1, "element": player_base + 1}]}
                                       for s in STATS[:12]]})
            for team in (home, away):
                matches.setdefault((played, team), []).append(number_)
    write(root / "fixtures.json", fixtures)
    for gw in range(1, GAMEWEEKS + 1):
        elements = []
        for p in range(PLAYERS):
            appears = rng.random() < 0.49
            explain = [{"fixture": match, "stats": score_lines(rng) if appears else
                        [{"identifier": "minutes", "points": 0, "value": 0, "points_modification": 0}]}
                       for match in matches.get((gw, p % TEAMS), [])]
            elements.append({"id": player_base + p + 1,
                             "stats": {**{name: rng.randrange(100) for name in STATS}, "total_points": 0,
                                       "in_dreamteam": False, "played": appears, "can_auto_sub_out": False,
                                       "can_auto_sub_in": True},
                             "explain": explain, "modified": False})
        write(root / "live" / f"GW{gw:02d}.json", {"elements": elements})


def fpl(root, leagues):
    for number in range(leagues):
        league(root / f"league{number:03d}", number)


def invoice(root, lines):
    subprocess.run([sys.executable, str(GENERATOR), str(root), "--lines", str(lines)],
                   check=True, stdout=subprocess.DEVNULL)
    for name in ("recipe.iresiphi", "bindings.json", "policy.json", "fixture-manifest.json"):
        (root / name).unlink()   # they describe the files before the changes
    for name, array, item, supplier in [("a.json", "lines", "item", "A"), ("b.json", "details", "description", "B")]:
        document = json.loads((root / name).read_text())
        for index, line in enumerate(document[array]):
            if index % 500 == 1:
                line[item] = "unknown"
            elif index % 500 == 2:
                line[item] = f"disputed {supplier}"
        write(root / name, document)

    def add(name, rows):
        with (root / name).open("a", newline="") as stream:
            csv.writer(stream, lineterminator="\n").writerows(rows)
    add("mapping.csv", [("m3", "A", "disputed A", "disputed"), ("m4", "B", "disputed B", "disputed")])
    add("rates.csv", [
        ("r3", "A", "shared", "48", "2025-01-01", INVOICE_DATE), ("r4", "B", "shared", "44", "2025-01-01", INVOICE_DATE),
        ("r5", "A", "shared", "55", "2030-01-02", ""), ("r6", "B", "shared", "49", "2030-01-02", ""),
        ("r7", "A", "disputed", "30", "2026-01-01", ""), ("r8", "A", "disputed", "31", "2026-06-01", ""),
        ("r9", "B", "disputed", "40", "2026-01-01", ""), ("r10", "B", "disputed", "41", "2026-06-01", "")])


SIZES = {"fpl-1": lambda root: fpl(root, 1), "fpl-100": lambda root: fpl(root, 100),
         "invoice-100k": lambda root: invoice(root, 100_000), "invoice-400k": lambda root: invoice(root, 400_000)}
