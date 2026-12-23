'use strict';
// Answers the requests of examples/fpl.ts with the invented responses, in place of the network.
// Loaded with --require, or called with other responses.
const fs = require('node:fs');
const path = require('node:path');
const FPL = JSON.parse(fs.readFileSync(path.join(__dirname, '../../../../tests/fixtures/fpl.json'), 'utf8'));
const ROOT = 'https://fantasy.premierleague.com/api/';
const answer = responses => async url => {
  if (!url.startsWith(ROOT) || !url.endsWith('/')) throw new Error(`unexpected request ${url}`);
  return new Response(JSON.stringify(responses[url.slice(ROOT.length, -1)]));
};
globalThis.fetch = answer(FPL.responses);
module.exports = {FPL, answer};
