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
