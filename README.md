# Iresiphi

**Iresiphi** (isiZulu for "recipe") is a library for authoring and maintaining reusable recipes across datasets. In a recipe, you describe what each source record represents, how records relate, which transformations and aggregations apply, and which outputs you want. The inputs can keep their native schemas and levels of detail.

Save the recipe as a reviewable `.iresiphi` document. Bind it to files or tables, validate it, and run its declared outputs directly from those sources. Iresiphi handles the execution stages. You can rebind the same recipe for fresh data that fits its declared source structure without maintaining intermediate datasets or running each stage yourself. Output evidence helps you trace results and identify unresolved records.

Author recipes in Python or TypeScript and run them with the shared Rust core. Iresiphi 0.1.1 is an alpha developer preview. The [quickstart](docs/quickstart.md) goes from a clean install to finished tables from a public API. The [support matrix](docs/support.md) lists the supported platforms, sources and limits. For complete API documentation covering every class, method, property, parameter and example, see the separate [Python developer reference](docs/wiki/README.md) and [TypeScript / Node.js developer reference](docs/wiki-ts/README.md).

## Install

The Python package is on [PyPI](https://pypi.org/project/iresiphi/) (wheels for CPython 3.12 to 3.15 on Linux x86_64, plus experimental wheels for Linux ARM64, macOS Apple Silicon, and Windows x86_64). The npm package and the Rust crate are not published yet. To build from a checkout instead, you need Rust 1.94.0 (pinned in `rust-toolchain.toml`) and a C compiler. See [Windows source builds](docs/windows.md) for experimental Windows source-build instructions.

### Python (3.12 to 3.15)

Add `iresiphi` to a project with [uv](https://docs.astral.sh/uv/):

```sh
uv add iresiphi
```

Or run a standalone script directly without creating a project (its inline script metadata fetches `iresiphi` from PyPI):

```sh
uv run examples/quickstart/fpl.py
```

Or install into a virtual environment:

```sh
uv venv --python 3.12
uv pip install iresiphi
```

(If you use `pip` instead of `uv`, run `pip install iresiphi`.)

To build from a checkout instead, run `uv pip install .` (or `uv pip install -e .` for an editable install while developing) from the repository root. Pass `--python 3.13`, `3.14` or `3.15` to `uv venv` for those versions. Release wheels target CPython 3.12 to 3.15; local source builds via `pyproject.toml` produce a `cp312-abi3` wheel with the optional `snowflake` feature enabled. The first source build compiles the Rust core and its bundled SQLite, and takes several minutes. Once installed, the package has no Python dependencies (`pyarrow` is needed only for the experimental `rsp.arrow_table` dataframe binding).

### TypeScript / Node.js (Node 22 or 24)

Build the local addon from the repository root:

```sh
cd bindings/node
npm ci
npm run build
```

To use it from another local project, install the built directory: `npm install /path/to/iresiphi/bindings/node`. See [Node.js bindings](docs/node.md) for testing, typechecking and usage details.

### Rust (1.94.0)

Add `iresiphi` as a path or git dependency in `Cargo.toml`, or run the checked-in examples directly:

```sh
cargo run --example customer_month -- /tmp/iresiphi-customer-month
```

See [Use the Rust crate](docs/rust.md) for the Rust API and the optional `snowflake` feature.

## Example: from an API to finished tables

The Fantasy Premier League (FPL) API needs no key. Its live scores are nested three levels deep, and the gameweek and the names are only in other responses. One recipe takes the raw responses to season totals and a rolling average for each player. The [quickstart](docs/quickstart.md) walks through it.

### Python

This is [`examples/quickstart/fpl.py`](examples/quickstart/fpl.py). Run it with `uv run examples/quickstart/fpl.py` — it needs no other package, and writes no files.

```python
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
```

### TypeScript

This is [`bindings/node/examples/fpl.ts`](bindings/node/examples/fpl.ts).

```ts
/** Season totals and a 3-game rolling average of FPL points, straight from the API. */
import * as rsp from '@iresiphi/node';

// 1. Describe the raw JSON
const Score = rsp.record({
  player_id: rsp.integer(),
  fixture_id: rsp.integer(),
  reason: rsp.text(), // 'minutes', 'goals_scored', 'bonus', ...
  value: rsp.integer(), // such as 90 minutes or 2 goals
  points: rsp.integer(), // the points earned for it
}, {identity: ['player_id', 'fixture_id', 'reason']});

const Fixture = rsp.record({
  id: rsp.integer(),
  event: rsp.integer({nullable: true}), // the gameweek
}, {identity: 'id'});

const Player = rsp.record({
  id: rsp.integer(),
  web_name: rsp.text(),
  team: rsp.integer(),
}, {identity: 'id'});

const Team = rsp.record({
  id: rsp.integer(),
  name: rsp.text(),
}, {identity: 'id'});

const scores = rsp.source('scores', Score, {nested: [
  ['/elements', {player_id: '/id'}],
  ['/explain', {fixture_id: '/fixture'}],
  ['/stats', {reason: '/identifier', value: '/value', points: '/points'}],
]});
const fixtures = rsp.source('fixtures', Fixture, {array: ''});
const players = rsp.source('players', Player, {array: '/elements'});
const teams = rsp.source('teams', Team, {array: '/teams'});

// 2. Join them
const fixture = scores.lookup(fixtures, {on: {id: scores.fixture_id}});
const player = scores.lookup(players, {on: {id: scores.player_id}});
const team = player.lookup(teams, {on: {id: player.team}});
const lines = rsp.output('lines', {oneRowPer: scores, columns: {
  player_id: scores.player_id, player: player.web_name, team: team.name, gw: fixture.event,
  reason: scores.reason, value: scores.value, points: scores.points,
}});

// 3. Aggregate: points lines -> games -> player totals
const minutes = lines.value.sum({where: lines.reason.equals('minutes')});
const games = rsp.output('games', {
  oneRowPer: [lines.player_id, lines.player, lines.team, lines.gw],
  columns: {minutes, points: lines.points.sum()},
  filter: minutes.moreThan(0),
});
const totals = rsp.output('totals', {oneRowPer: [games.player_id, games.player, games.team], columns: {
  games: rsp.count(games),
  points: games.points.sum(),
  average: games.points.average({scale: 2}),
  best: games.points.max(),
}});

// 4. Rolling average of this game and the previous two
const byPlayer = {value: 'points', partitionBy: ['player_id'], orderBy: [{field: 'gw'}]};
const lagged = rsp.window('lagged', {over: games, columns: {
  prev1: {function: 'lag', offset: 1, ...byPlayer},
  prev2: {function: 'lag', offset: 2, ...byPlayer},
}});
const last3 = lagged.points.sum().plus(lagged.prev1.single()).plus(lagged.prev2.single());
const rolling = rsp.output('rolling', {oneRowPer: [lagged.player_id, lagged.player, lagged.gw], columns: {
  points: lagged.points.sum(),
  rolling_3: last3.toDecimal().divide(3, {scale: 2}),
}});
export const recipe = rsp.recipe('Player form from raw FPL', [lines, games, totals, lagged, rolling]);

// 5. Fetch the responses and run the recipe on them
async function fetchBytes(endpoint: string): Promise<Uint8Array> {
  const response = await fetch(`https://fantasy.premierleague.com/api/${endpoint}/`, {signal: AbortSignal.timeout(30_000)})
    .catch(error => { throw new Error(`Cannot reach the FPL API: ${error.cause?.message ?? error.message}`); });
  if (!response.ok) throw new Error(`Cannot reach the FPL API: HTTP ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

export async function fetchAll(): Promise<rsp.Bindings> {
  const bootstrap = await fetchBytes('bootstrap-static');
  const {events} = JSON.parse(new TextDecoder().decode(bootstrap)) as {events: {id: number; finished: boolean}[]};
  const finished = events.filter(event => event.finished);
  if (!finished.length) throw new Error('No gameweek of this season has finished yet, so there are no points to add up.');
  const live = [];
  for (const {id} of finished) live.push(await fetchBytes(`event/${id}/live`));
  return {
    players: rsp.json(bootstrap),
    teams: rsp.json(bootstrap),
    fixtures: rsp.json(await fetchBytes('fixtures')),
    scores: rsp.json(live),
  };
}

async function main() {
  const result = await rsp.run(recipe, await fetchAll());
  const top = [...result.rows('totals')].sort((a, b) => Number(b.points) - Number(a.points)).slice(0, 5);
  for (const row of top) console.log(String(row.player), String(row.team), String(row.games), String(row.points), row.average);
  console.log(`${top[0].player}, game by game`);
  const form = [...result.rows('rolling')].filter(row => row.player_id === top[0].player_id);
  for (const row of form.sort((a, b) => Number(a.gw) - Number(b.gw)))
    console.log(String(row.gw), String(row.points), row.rolling_3, row._status);
}
if (require.main === module) main().catch(error => { console.error(error.message); process.exitCode = 1; });
```

### What it prints

On the [invented responses](tests/fixtures/fpl.json) that the tests use. The live API gives real players, and its results change each week:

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

The columns of the first part are the player, team, games, points and average. TypeScript prints `null` where Python prints `None`.

- The rolling average covers the last three games a player appeared in, not the last three gameweeks. The first two games have none, and `_status` says `incomplete`.
- Two matches in one gameweek count as one game here. Add the fixture ID to the outputs to separate them.
- `team` is the player's current club, also for games played before a transfer.

Both programs build the same recipe, with the same hash. `recipe.save("form.iresiphi")` writes it to a file that either language opens with `rsp.load`.

[A second guide](docs/monthly-files.md) checks freight invoices against contracted rates. It saves a recipe, runs it on each month's files, traces the lines that did not resolve, and repairs the recipe when a file changes shape.

### See the recipe

`recipe.draw(files)` returns one HTML page, in either language. It shows how the files become the outputs, and which field matches which. For nested JSON, it shows the level of each field.

### Files and access

A recipe holds no paths. You name the files when you run it, by the name each source has in the recipe: `rsp.json(path)`, `rsp.ndjson(path)`, `rsp.csv(path)`, `rsp.xlsx(path, sheet="Review")` or `rsp.sqlite(path, table="orders")`. In TypeScript, the options go in an object: `rsp.xlsx(path, {sheet: 'Review'})`. `rsp.json` also takes [JSON held in memory](docs/authoring.md#json-from-an-api), as in the example.

Parquet (`rsp.parquet(path)`), Arrow IPC (`rsp.arrow(path)`), Python dataframes (`rsp.arrow_table(frame)`), PostgreSQL over TCP or a local socket (`rsp.postgres(...)`), Snowflake tables ([`rsp.snowflake(...)`](docs/snowflake.md)) and files in cloud object storage are experimental. The release checks do not run them on the installed wheel. The [support matrix](docs/support.md#sources) gives each source's status, memory and access limits. The PyPI wheels have no Snowflake connector.

A run reads the files you name and no others. Give it a `destination` to write the results to a new directory instead of keeping them in memory. To restrict a service to certain directories, or to change the resource limits, pass a [policy](docs/wiki/builders/runtime-bindings-policy.md#policy).

## Developer API reference

The Python and TypeScript API references live in separate locations. Each documents every exported class, method, property, function, parameter and usage example:

- [Python developer reference](docs/wiki/README.md) ([all symbols A-Z](docs/wiki/all-symbols.md), [classes](docs/wiki/classes/README.md), [functions](docs/wiki/functions/README.md), [builders](docs/wiki/builders/README.md), [expressions](docs/wiki/expressions/README.md), [exceptions](docs/wiki/exceptions/README.md)).
- [TypeScript / Node.js developer reference](docs/wiki-ts/README.md) ([all symbols A-Z](docs/wiki-ts/all-symbols.md), [classes](docs/wiki-ts/classes/README.md), [writing a recipe](docs/wiki-ts/writing/README.md), [functions & file bindings](docs/wiki-ts/functions/README.md), [types & document schema](docs/wiki-ts/types/README.md)).

## Where to go next

- [Quickstart](docs/quickstart.md) installs the package and walks through the example above.
- [One recipe, every month's files](docs/monthly-files.md) saves a freight invoice recipe, runs it on monthly files, traces what did not resolve, and repairs it when a file changes shape.
- [Write a recipe in Python](docs/authoring.md) covers summaries, detail rows, populations, stacks and allocation.
- [Node.js bindings](docs/node.md) covers building, testing and running recipes from Node 22 or 24.
- [Use the Rust crate](docs/rust.md) covers loading, validating, explaining and running recipes directly from Rust.
- [Larger examples](examples/authoring) include [an invoice review for two suppliers](examples/authoring/invoice_review.py), [stacked freight layouts](examples/authoring/stacked_freight.py) and four more recipes. The [TypeScript versions](bindings/node/examples) compile to the same recipes and hashes.
- [Trace a result back to its inputs](docs/reconciliation.md) through the evidence a run records.
- [Dataset modeling guide](docs/modeling.md) explains grain, relationships and status in three scenarios.
- [Explicit populations and allocation](docs/allocation.md) explains calendar-month populations, completeness and conservation-checked allocation.
- [PDF sources](docs/pdf.md) covers reading the words of PDF files, from Rust with the optional `pdf` feature.
- [SQLite sources](docs/sqlite.md) covers reading ordinary rowid tables from SQLite files.
- [Support matrix](docs/support.md) states what the release supports and how each claim is checked; the [preview guide](docs/preview.md) describes every feature and limit.
- [Recipe documents and builders](docs/builders.md) is for writing the `.iresiphi` document directly from Python dictionaries.
- [Releasing](docs/release.md) covers qualification, the rehearsal, publishing and yanking. The [0.1.1 records](docs/release/0.1.1/README.md) hold the evidence.

## Design direction

- Keep source datasets in their native structure and field names.
- Declare how source fields correspond and how records relate.
- State the grain of each source and output.
- Make aggregation, broadcasting and allocation explicit when data changes granularity.
- Track the source fields and operations behind each output for lineage and debugging.
- Add further sources, such as databases and dataframes, through adapters, and plan whether work runs at a source or locally.

Rust does the validation, planning and execution. Performance work covers complete recipes, including data movement and memory use.

## Compared with DuckDB and dbt

On the same files and with the same output rows, DuckDB took 3 to 6.5 times as long as
Iresiphi with four threads, and used more memory. On 1.7 million score lines, Iresiphi took
1.1 s and DuckDB 6.9 s. Iresiphi stopped on a renamed field that the other two turned into
empty totals. The [comparison](docs/measurements/tools.md) has the method, every figure, what
is not this fast, and when to use which.

## Benchmarks over time (historical, December 2026)

These measurements record the December 2026 performance reviews of the earlier row-by-row engine, before the columnar rewrite measured in [the DuckDB and dbt comparison](docs/measurements/tools.md) above. The chart follows the standard 100,000-line invoice fixture through those reviews. Each bar measures elapsed time to read the
sources, reconcile the invoices, and write the bundle on x86_64.

![Standard invoice workload, in milestone order: 9.837, 5.00, 4.882, 2.20, 2.338, and 1.885 seconds](docs/measurements/invoice-benchmark-history.svg)

The bars come from separate review runs with different machine loads and
temporary storage settings. For a controlled comparison, the XLSX review
reran the December baseline and the two latest points together using disk
for temporary files. The median fell from 9.837 s at the December baseline
to 2.338 s before that change and 1.885 s after it.

The four milestone pull requests were [parallel reads](https://github.com/andrew3stedall/iresiphi/pull/92),
[parallel decoding](https://github.com/andrew3stedall/iresiphi/pull/93),
[one-pass XLSX path](https://github.com/andrew3stedall/iresiphi/pull/96),
and [XLSX reader comparison](https://github.com/andrew3stedall/iresiphi/pull/98).

The standard fixture has one rate per supplier. A separate benchmark with
2,048 rates per supplier and shuffled invoice dates went from 22.76 s to
1.80 s (12.6× faster) after the date join changed. That benchmark also times the entire
bundle. See the [date-qualified join measurements](docs/measurements/temporal-join.md).

### Historical date-qualified join measurements

This benchmark ran a complete invoice reconciliation on the December 2026 engine, reading JSON, CSV and
XLSX inputs, matching 100,000 invoice lines against date-qualified rate histories,
building results and evidence, and writing a bundle. Each figure is wall time for
the full `run_bundle` operation on the recorded x86_64 runner; the experimental
join trials used the same release binary with the sweep path switched off or on.

| Measurement | Task / fixture | Full bundle time |
| --- | --- | ---: |
| Original invoice fixture | 100,000 lines, one rate per supplier | 2.15 s before sweep; 2.03 s sweep with reuse |
| Longer rate history | 100,000 lines, 256 versions per supplier, one probe date | 4.49 s; 2.19 s |
| Long rate history | 100,000 lines, 2,048 versions per supplier, one probe date | 23.59 s; 2.17 s |
| Shuffled dates | 100,000 lines, 2,048 versions per supplier | 23.93 s; 1.96 s |
| Overlaps and gaps | 100,000 lines, 2,047 versions per supplier | 23.93 s; 1.96 s |

Times are shown before the sweep, then with the sweep and reuse enabled. The long-history fixtures
show the cost of scanning many versions per lookup. The sweep reduced complete
bundle time by up to 12.2× while preserving CSVs, schema, diagnostics and
totals. The original fixture has short histories and changed little. These are
measurements on one machine, not performance guarantees. The results and setup
are in the [date-qualified join benchmark record](docs/measurements/temporal-join.md).

The benchmark invokes the public Rust API like this:

```rust
let report = ExecutionContext::default().run_bundle(
    &recipe,
    &bindings,
    &policy,
    Path::new(bundle_destination),
    &cancel,
);
```

Here, `recipe` describes invoice reconciliation, `bindings` point to its JSON,
CSV and XLSX inputs, `policy` sets allowed reads and resource limits, and the
bundle destination receives result and evidence tables. See the full
[workload runner](examples/workload.rs) and [fixture generator](scripts/generate_fixture.py)
to run the same class of task.

## Project status

The Node.js 22 and 24 bindings are [built from source](docs/node.md).

[SQLite sources](docs/sqlite.md) covers reading ordinary rowid tables from SQLite files into the local executor.

The 0.1.1 Python developer preview is published on [PyPI](https://pypi.org/project/iresiphi/).
The Rust crate (`crates.io`) and Node.js package (`npm`) are not published yet. The
[support matrix](docs/support.md) states what the release supports and how it is
qualified. The [preview guide](docs/preview.md) describes the scope and remaining
limitations. The [developer-preview map](https://github.com/andrew3stedall/iresiphi/issues/2)
tracks preview decisions; its resolution comments govern preview contracts, while
the design direction above preserves broader product intent.

## Name

"Iresiphi" is the isiZulu word for "recipe." The name reflects a reusable specification that turns source datasets into declared outputs.

## Design and research

- [Developer-preview decision map](https://github.com/andrew3stedall/iresiphi/issues/2) indexes the invoice-review workflow and resolved planning decisions.
- [Implementation status](docs/status.md) records completed work, verification gates and remaining scope.
- [Engine and bindings evidence](docs/research/preview-engine-bindings.md) records primary-source findings and implementation acceptance gates.
- [Code map](docs/code-map.md) follows one run through the code, for anyone about to change it.
- [Design notes](DESIGN.md) record the current intent, the workflows used to validate it, and the original design questions with their answers.
- [Shared terminology](CONTEXT.md) defines the domain language.
- [Sources and execution](docs/design/sources-and-execution.md) captures format/location independence, cross-source composition, and proposed execution strategies.
- [Domain grounding](docs/research/domain-grounding.md) examines related systems, documented tradeoffs, correctness pitfalls, lineage, and execution options. It includes a worked example and distinguishes evidence from hypotheses for Iresiphi.
- [Snowflake sources](docs/snowflake.md) describes the optional Rust adapter and live fixture.
- [Snowflake semantic views](docs/research/snowflake-semantic-views.md) studies reusable source mappings, relationship-aware metrics, level-of-detail calculations, and their implications for Iresiphi.

## Checks

`scripts/ci/local.sh` runs the formatting, Rust, workload, wheel and Node checks on an
x86_64 Linux machine. A passing run is not required to merge. A GitHub workflow, started
by hand, builds and tests the wheels for Linux x86_64 and ARM64, macOS arm64 and Windows
x86_64. See the [support matrix](docs/support.md) for the status of each platform and
[Local checks](docs/ci.md) for the jobs.

## License

Iresiphi's code and documentation are licensed under the [Apache License 2.0](LICENSE). The Rust crates it depends on keep their own licenses; [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists them and reproduces their NOTICE files.

The `council`, `ux-council`, `code-council` and `tiered-council` skills under `.claude/skills` and `.agents/skills` are this project's own. The other agent skills vendored there are third-party material under their own MIT licenses (`MATT-POCOCK-LICENSE`, and `unslop/LICENSE` with `unslop/NOTICE.md`). Apache-2.0 does not apply to them, and they are not part of the crate or the Python distributions.
