"""Draw the bounding boxes from a PDF inspection in a standalone HTML page."""

import json


def html(inspection):
    """Return an offline viewer for an ``inspect(..., layout=True)`` report.

    Select layers, click or multi-select boxes to group them into a relative
    label rule (without overfitting to fixed page coordinates), or inspect and
    remap table columns and boundaries. Text is visible if inspection allowed
    diagnostic values.
    """
    layout = inspection.get("layout")
    if layout is None:
        raise ValueError("inspect a PDF with layout=True")
    data = json.dumps(layout, ensure_ascii=True, separators=(",", ":")).replace("<", "\\u003c")
    return _VIEWER.replace("LAYOUT_DATA", data, 1)


_VIEWER = """<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>PDF layout inspection</title>
<style>
  * { box-sizing: border-box; }
  body { margin: 0; color: var(--foreground, #142338); font: 14px/1.45 system-ui, sans-serif; background: #fafbfd; }
  main { max-width: 1260px; margin: auto; padding: 12px 16px 24px; }
  h1 { font-size: 1.4rem; margin: 0 0 8px; }
  h2 { font-size: 0.95rem; margin: 12px 0 6px; }
  .toolbar { display: flex; flex-wrap: wrap; align-items: center; gap: 12px; margin: 0 0 12px; }
  .workspace { display: grid; grid-template-columns: minmax(0, 1fr) 340px; gap: 18px; }
  aside { align-self: start; padding: 14px; background: var(--card, #f5f7fa); border: 1px solid var(--border, #c7d1de); border-radius: var(--radius, 6px); }
  fieldset { margin: 0 0 12px; padding: 6px 10px 8px; border: 1px solid var(--border, #c7d1de); border-radius: 4px; }
  legend { font-weight: 600; padding: 0 4px; }
  label.layer { display: flex; align-items: center; gap: 7px; padding: 2px 0; cursor: pointer; }
  label.layer span { width: 10px; height: 10px; border: 2px solid; flex-shrink: 0; }
  .layers-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 2px 8px; }
  canvas { width: 100%; height: auto; background: white; display: block; box-shadow: 0 2px 12px #15284018;
           cursor: crosshair; touch-action: none; }
  select, input, button, textarea { font: inherit; }
  select, input[type="text"], input[type="number"], input[readonly], button, textarea {
    padding: 4px 7px; border: 1px solid var(--border, #9baabd); border-radius: 3px;
    background: var(--background, white); color: var(--foreground, #142338);
  }
  input[readonly], textarea[readonly] { width: 100%; font-family: ui-monospace, monospace; font-size: 12px; }
  textarea[readonly] { resize: vertical; min-height: 68px; }
  button:not(:disabled) { cursor: pointer; }
  button:disabled { opacity: 0.55; }
  button.primary { background: #1c5599; color: white; border-color: #1c5599; }
  button.active { background: #ce4934; color: white; border-color: #ce4934; }
  .row { display: flex; gap: 6px; align-items: center; margin: 5px 0; }
  .row > input[type="text"], .row > select { flex: 1; min-width: 0; }
  .tabs { display: grid; grid-template-columns: repeat(3, 1fr); gap: 4px; margin: 6px 0 8px; }
  .tabs button { font-size: 12px; padding: 4px 6px; }
  .tabs button[aria-pressed="true"] { background: #142338; color: white; border-color: #142338; }
  .side-row { display: grid; grid-template-columns: 58px minmax(0, 1fr) auto auto; gap: 4px; align-items: center; margin: 4px 0; }
  .side-row label { font-size: 12px; font-weight: 600; }
  .side-row button { padding: 3px 6px; font-size: 12px; }
  .hint { font-size: 12px; color: #475569; margin: 4px 0; }
  .status { font-size: 12px; margin: 6px 0; padding: 6px 8px; border-radius: 4px; background: #eef2f7; }
  .status.ok { background: #e6f6ec; color: #0f5c35; }
  .status.warn { background: #fef3e2; color: #8c420c; }
  .col-row { display: grid; grid-template-columns: 26px minmax(0, 1fr) auto auto; gap: 4px; align-items: center; margin: 4px 0; font-size: 12px; }
  .col-row input[type="text"] { font-size: 12px; padding: 3px 5px; }
  .col-row button { font-size: 11px; padding: 2px 5px; }
  .preview { font-family: ui-monospace, monospace; font-size: 12px; white-space: pre-wrap; max-height: 92px; overflow: auto;
             background: white; border: 1px solid #d7e0eb; border-radius: 3px; padding: 5px 7px; margin: 6px 0; }
  #detail { overflow-wrap: anywhere; font-size: 13px; margin: 6px 0 0; }
  [hidden] { display: none !important; }
  @media (max-width: 780px) { .workspace { grid-template-columns: 1fr; } aside { grid-row: 1; } }
</style>
<main>
  <h1>PDF layout inspection</h1>
  <div class="toolbar">
    <label for="page">Page</label>
    <select id="page"></select>
    <label><input type="radio" name="tool" value="select" checked> Select / group boxes</label>
    <label><input type="radio" name="tool" value="draw"> Draw area</label>
    <label><input type="checkbox" id="multi"> Add clicks to group</label>
  </div>
  <div class="workspace">
    <canvas id="paper" aria-label="PDF text and bounding boxes"></canvas>
    <aside>
      <fieldset id="layers"><legend>Bounding boxes</legend><div class="layers-grid"></div></fieldset>

      <fieldset id="selection-box">
        <legend>Selection &amp; group</legend>
        <p class="hint">Click a box, Shift+click (or drag) to select several, then join them into a grouped box.</p>
        <div class="row">
          <button id="group-btn" disabled>Join into group</button>
          <button id="clear-btn" disabled>Clear</button>
        </div>
        <p id="detail" aria-live="polite"></p>
        <div id="group-preview" class="preview" hidden></div>
      </fieldset>

      <fieldset id="table-box" hidden>
        <legend>Table columns</legend>
        <div class="row" id="table-pick-row" hidden>
          <label for="table-select">Table</label>
          <select id="table-select"></select>
        </div>
        <p class="hint">Rename a misidentified column, skip one, or join adjacent columns.</p>
        <div id="table-cols"></div>
        <div class="row">
          <button type="button" id="join-cols" disabled>Join selected columns</button>
          <button type="button" id="reset-cols">Reset</button>
        </div>
        <label for="table-snippet">Table binding update</label>
        <textarea id="table-snippet" readonly></textarea>
        <div class="row">
          <button type="button" id="copy-table" class="primary">Copy table binding</button>
        </div>
      </fieldset>

      <fieldset id="rule-box">
        <legend>Capture rule</legend>
        <div class="row">
          <label for="field-name">Field</label>
          <input id="field-name" type="text" value="Buyer" placeholder="Recipe field name">
        </div>
        <div class="tabs" role="group" aria-label="Rule type">
          <button type="button" data-rule="relative" aria-pressed="true">Relative</button>
          <button type="button" data-rule="anchor" aria-pressed="false">Anchor box</button>
          <button type="button" data-rule="area" aria-pressed="false">Fixed area</button>
        </div>

        <div id="panel-relative">
          <p class="hint">Bound the capture by other texts so future pages can shift up or down.</p>
          <div class="side-row"><label for="rel-below">Below</label><input id="rel-below" type="text" placeholder="Text above value"><button type="button" data-pick="below">Pick</button><button type="button" data-clear="below" aria-label="Clear below">&times;</button></div>
          <div class="side-row"><label for="rel-above">Above</label><input id="rel-above" type="text" placeholder="Text below value"><button type="button" data-pick="above">Pick</button><button type="button" data-clear="above" aria-label="Clear above">&times;</button></div>
          <div class="side-row"><label for="rel-right">Right of</label><input id="rel-right" type="text" placeholder="Text left of value"><button type="button" data-pick="right_of">Pick</button><button type="button" data-clear="right_of" aria-label="Clear right of">&times;</button></div>
          <div class="side-row"><label for="rel-left">Left of</label><input id="rel-left" type="text" placeholder="Text right of value"><button type="button" data-pick="left_of">Pick</button><button type="button" data-clear="left_of" aria-label="Clear left of">&times;</button></div>
          <div class="row">
            <button type="button" id="suggest-rel" disabled>Auto-suggest landmarks</button>
          </div>
        </div>

        <div id="panel-anchor" hidden>
          <p class="hint">Offset relative to one stable text anchor on the page.</p>
          <div class="side-row"><label for="anc-text">Anchor</label><input id="anc-text" type="text" placeholder="Stable anchor text"><button type="button" data-pick="anchor">Pick</button><button type="button" data-clear="anchor" aria-label="Clear anchor">&times;</button></div>
          <div class="row">
            <label for="anc-dir">Direction</label>
            <select id="anc-dir">
              <option value="below">below</option>
              <option value="right">right</option>
              <option value="left">left</option>
              <option value="above">above</option>
            </select>
            <label for="anc-pad">Margin</label>
            <input id="anc-pad" type="number" value="4" min="0" max="100" style="width:62px">
          </div>
        </div>

        <div id="panel-area" hidden>
          <p class="hint">Fixed page rectangle. Prefer Relative when positions vary across documents.</p>
        </div>

        <div class="row">
          <input id="rule-stop" type="text" placeholder="Optional stop_at text">
          <input id="rule-lines" type="number" min="1" placeholder="Lines" style="width:74px">
        </div>
        <div id="rule-status" class="status" hidden></div>
        <div id="rule-preview" class="preview" hidden></div>
        <label for="snippet">Binding rule</label>
        <textarea id="snippet" readonly></textarea>
        <div class="row">
          <button type="button" id="copy-rule" class="primary" disabled>Copy rule</button>
        </div>
        <label for="coords" id="units">Coordinates</label>
        <div class="row">
          <input id="coords" readonly>
          <button type="button" id="copy" disabled>Copy area</button>
        </div>
      </fieldset>
    </aside>
  </div>
</main>
<script type="application/json" id="layout">LAYOUT_DATA</script>
<script>
const {units, pages} = JSON.parse(document.querySelector('#layout').textContent);
const pageSelect = document.querySelector('#page');
const paper = document.querySelector('#paper');
const ctx = paper.getContext('2d');
const layersGrid = document.querySelector('#layers .layers-grid');
const coords = document.querySelector('#coords');
const copy = document.querySelector('#copy');
const detail = document.querySelector('#detail');
const groupBtn = document.querySelector('#group-btn');
const clearBtn = document.querySelector('#clear-btn');
const groupPreview = document.querySelector('#group-preview');
const multiCheck = document.querySelector('#multi');
const fieldNameInput = document.querySelector('#field-name');
const snippetArea = document.querySelector('#snippet');
const copyRuleBtn = document.querySelector('#copy-rule');
const ruleStatus = document.querySelector('#rule-status');
const rulePreview = document.querySelector('#rule-preview');
const ruleStopInput = document.querySelector('#rule-stop');
const ruleLinesInput = document.querySelector('#rule-lines');
const suggestRelBtn = document.querySelector('#suggest-rel');
const relInputs = {
  below: document.querySelector('#rel-below'),
  above: document.querySelector('#rel-above'),
  right_of: document.querySelector('#rel-right'),
  left_of: document.querySelector('#rel-left'),
};
const ancText = document.querySelector('#anc-text');
const ancDir = document.querySelector('#anc-dir');
const ancPad = document.querySelector('#anc-pad');
const tableBox = document.querySelector('#table-box');
const tableSelect = document.querySelector('#table-select');
const tablePickRow = document.querySelector('#table-pick-row');
const tableColsEl = document.querySelector('#table-cols');
const joinColsBtn = document.querySelector('#join-cols');
const resetColsBtn = document.querySelector('#reset-cols');
const tableSnippet = document.querySelector('#table-snippet');
const copyTableBtn = document.querySelector('#copy-table');

const kinds = {
  block: ['Blocks', '#656580'],
  line: ['Lines', '#806001'],
  word: ['Words', '#215da2'],
  table: ['Tables', '#6c42a7'],
  column: ['Columns', '#4b53bc'],
  cell: ['Table cells', '#9771c7'],
  proposed_label: ['Suggested labels', '#a14c17'],
  label: ['Configured labels', '#ce4934'],
  search: ['Search areas', '#187568'],
  value: ['Extracted lines', '#10804a'],
};
const active = new Set(['word', 'table', 'column', 'label', 'search', 'value']);

let page, width, height, drag;
let toolMode = 'select';
let ruleMode = 'relative';
let pickingSlot = null;
let selectedBoxes = [];
let customRect = null;
let isGrouped = false;
let computedPreview = null; // {rect, anchors, capturedWords, extraWords, status, statusKind}
let pageRuns = [];
let pageTables = new Map();
let tableEdits = new Map(); // tableNum -> {cols: [{x0, x1, origName, name, skip}]}

document.querySelector('#units').textContent = `Coordinates in ${units}`;
for (const [kind, [title, color]] of Object.entries(kinds)) {
  const label = document.createElement('label');
  label.className = 'layer';
  const check = document.createElement('input');
  check.type = 'checkbox';
  check.checked = active.has(kind);
  check.addEventListener('change', () => {
    if (check.checked) active.add(kind); else active.delete(kind);
    draw();
  });
  const swatch = document.createElement('span');
  swatch.style.borderColor = color;
  label.append(check, swatch, title);
  layersGrid.append(label);
}
for (const [index, p] of pages.entries()) {
  pageSelect.add(new Option(`File ${p.file}, page ${p.page}`, index));
}
for (const radio of document.querySelectorAll('input[name="tool"]')) {
  radio.addEventListener('change', () => {
    if (radio.checked) toolMode = radio.value;
  });
}

function fmt(n) { return n.toFixed(units === 'points' ? 2 : 6); }
function numBox(b) { return b.map(Number); }
function unionBox(boxes) {
  return boxes.reduce((a, b) => [
    Math.min(a[0], b[0]), Math.min(a[1], b[1]),
    Math.max(a[2], b[2]), Math.max(a[3], b[3]),
  ]);
}
function centerOf([x0, y0, x1, y1]) { return [(x0 + x1) / 2, (y0 + y1) / 2]; }
function inRect(box, rect) {
  const [cx, cy] = centerOf(box);
  return cx >= rect[0] && cx <= rect[2] && cy >= rect[1] && cy <= rect[3];
}
function overlapsBox(a, b) {
  return a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1];
}
function points([x0, y0, x1, y1]) {
  return units === 'points' ? [x0, y0, x1, y1].map(Number)
                            : [x0 * width, y0 * height, x1 * width, y1 * height];
}
function fromPoints([x0, y0, x1, y1]) {
  return units === 'points' ? [x0, y0, x1, y1]
                            : [x0 / width, y0 / height, x1 / width, y1 / height];
}
function pageBounds() {
  return units === 'points' ? [0, 0, width, height] : [0, 0, 1, 1];
}
function padUnits(pt) {
  return units === 'points' ? pt : pt / Math.max(width, height);
}

/** Build horizontal text runs from word boxes so landmark matching mirrors Rust. */
function buildPageRuns(p) {
  const words = p.boxes
    .filter(b => b.kind === 'word' && b.text)
    .map(b => ({text: b.text, bbox: numBox(b.bbox), pt: points(b.bbox)}));
  words.sort((a, b) => a.pt[1] - b.pt[1] || a.pt[0] - b.pt[0]);
  const lines = [];
  for (const w of words) {
    const h = Math.max(1, w.pt[3] - w.pt[1]);
    let line = lines.find(l => Math.abs(l.cy - (w.pt[1] + w.pt[3]) / 2) <= Math.min(l.h, h) * 0.55);
    if (!line) {
      line = {cy: (w.pt[1] + w.pt[3]) / 2, h, words: []};
      lines.push(line);
    }
    line.words.push(w);
  }
  const runs = [];
  for (const line of lines) {
    line.words.sort((a, b) => a.pt[0] - b.pt[0]);
    let cur = [];
    for (const w of line.words) {
      if (cur.length) {
        const prev = cur[cur.length - 1];
        const gap = w.pt[0] - prev.pt[2];
        const h = Math.min(prev.pt[3] - prev.pt[1], w.pt[3] - w.pt[1]);
        if (gap > Math.max(h * 1.1, 8)) {
          runs.push(makeRun(cur));
          cur = [];
        }
      }
      cur.push(w);
    }
    if (cur.length) runs.push(makeRun(cur));
  }
  return runs;
}
function makeRun(words) {
  const text = words.map(w => w.text).join(' ');
  const bbox = unionBox(words.map(w => w.bbox));
  const clean = text.replace(/[:#\\s]+$/, '');
  return {text, clean: clean || text, words, bbox};
}

/** Find all matches of a landmark string on the current page (mirroring literal word-boundary matching). */
function findLandmarkMatches(query) {
  const target = query.trim().replace(/\\s+/g, '');
  if (!target) return [];
  const matches = [];
  const endsThere = (label, rest) => /^[:#]/.test(rest) || !/[A-Za-z0-9]$/.test(label);
  for (const run of pageRuns) {
    let covered = 0;
    for (let from = 0; from < run.words.length; from++) {
      if (from < covered) continue;
      let left = target;
      let endWord = -1;
      for (let i = from; i < run.words.length; i++) {
        const w = run.words[i].text;
        let ok = true;
        for (let ci = 0; ci < w.length; ci++) {
          if (!left.length) {
            if (ci === 0 || endsThere(target, w.slice(ci))) endWord = i;
            ok = false;
            break;
          }
          if (w[ci] !== left[0]) { ok = false; break; }
          left = left.slice(1);
        }
        if (!ok) break;
        if (!left.length) { endWord = i + 1; break; }
      }
      if (endWord > from) {
        // Include attached colon/hash word if present
        while (endWord < run.words.length && /^[:#]+$/.test(run.words[endWord].text)) endWord++;
        const slice = run.words.slice(from, endWord);
        matches.push({text: slice.map(w => w.text).join(' '), bbox: unionBox(slice.map(w => w.bbox))});
        covered = endWord;
      }
    }
  }
  return matches;
}

function wordsInRect(rect) {
  if (!page) return [];
  return page.boxes
    .filter(b => b.kind === 'word' && inRect(numBox(b.bbox), rect))
    .map(b => ({box: b, bbox: numBox(b.bbox), pt: points(b.bbox)}));
}

function textOfWords(words) {
  if (!words.length) return '';
  const sorted = [...words].sort((a, b) => a.pt[1] - b.pt[1] || a.pt[0] - b.pt[0]);
  const lines = [];
  for (const w of sorted) {
    const h = Math.max(1, w.pt[3] - w.pt[1]);
    const cy = (w.pt[1] + w.pt[3]) / 2;
    let line = lines.find(l => Math.abs(l.cy - cy) <= Math.min(l.h, h) * 0.55);
    if (!line) { line = {cy, h, words: []}; lines.push(line); }
    line.words.push(w);
  }
  lines.sort((a, b) => a.cy - b.cy);
  return lines.map(l => l.words.sort((a, b) => a.pt[0] - b.pt[0]).map(w => w.box.text || '').filter(Boolean).join(' ')).filter(Boolean).join('\\n');
}

function activeSelectionRect() {
  if (customRect) return customRect;
  if (selectedBoxes.length) return unionBox(selectedBoxes.map(b => numBox(b.bbox)));
  return null;
}

function candidateLandmarks(targetRect) {
  const candidates = [];
  const seen = new Set();
  const add = (text, bbox, priority) => {
    const clean = (text || '').trim().replace(/[:#\\s]+$/, '');
    if (!clean || clean.length > 60 || overlapsBox(bbox, targetRect)) return;
    if (seen.has(clean)) return;
    const matches = findLandmarkMatches(clean);
    if (matches.length !== 1) return;
    seen.add(clean);
    const hasDigit = /\\d/.test(clean);
    candidates.push({text: clean, bbox: matches[0].bbox, score: priority + (hasDigit ? 5 : 0)});
  };
  for (const b of page.boxes) {
    if (b.kind === 'label' && b.name) add(b.name, numBox(b.bbox), 0);
    else if (b.kind === 'proposed_label' && b.name) add(b.name, numBox(b.bbox), 1);
    else if (b.kind === 'column' && b.name) add(b.name, numBox(b.bbox), 2);
  }
  for (const run of pageRuns) {
    if (run.words.length <= 6) add(run.clean, run.bbox, 3);
  }
  return candidates;
}

function autoSuggestRelative() {
  const rect = activeSelectionRect();
  if (!rect || !page) return;
  const cands = candidateLandmarks(rect);
  const [gx0, gy0, gx1, gy1] = rect;
  const hOverlap = b => b[0] < gx1 && b[2] > gx0;
  const vOverlap = b => b[1] < gy1 && b[3] > gy0;

  const pickBest = (list, distFn) => {
    if (!list.length) return null;
    list.sort((a, b) => distFn(a) - distFn(b) || a.score - b.score);
    return list[0];
  };

  // Vertical bounds: prefer landmarks overlapping horizontally with the group, then nearest overall
  const aboveCands = cands.filter(c => c.bbox[3] <= gy0);
  const belowHit = pickBest(aboveCands.filter(c => hOverlap(c.bbox)), c => gy0 - c.bbox[3])
                || pickBest(aboveCands, c => gy0 - c.bbox[3]);
  const belowCands = cands.filter(c => c.bbox[1] >= gy1);
  const aboveHit = pickBest(belowCands.filter(c => hOverlap(c.bbox)), c => c.bbox[1] - gy1)
                || pickBest(belowCands, c => c.bbox[1] - gy1);

  const [px0, py0, px1, py1] = pageBounds();
  const bandY0 = belowHit ? belowHit.bbox[3] : py0;
  const bandY1 = aboveHit ? aboveHit.bbox[1] : py1;

  // Check if horizontal bounds are needed to exclude words to the left or right in the vertical band
  const bandWords = wordsInRect([px0, bandY0, px1, bandY1]);
  const targetWordSet = new Set(wordsInRect(rect).map(w => w.box));
  const extraRight = bandWords.filter(w => !targetWordSet.has(w.box) && centerOf(w.bbox)[0] > gx1);
  const extraLeft = bandWords.filter(w => !targetWordSet.has(w.box) && centerOf(w.bbox)[0] < gx0);

  let leftOfHit = null;
  if (extraRight.length) {
    const minExtraX = Math.min(...extraRight.map(w => centerOf(w.bbox)[0]));
    const rightCands = cands.filter(c => c.bbox[0] >= gx1 && c.bbox[0] <= minExtraX);
    leftOfHit = pickBest(rightCands.filter(c => vOverlap(c.bbox)), c => c.bbox[0] - gx1)
             || pickBest(rightCands, c => c.bbox[0] - gx1);
  }
  let rightOfHit = null;
  if (extraLeft.length) {
    const maxExtraX = Math.max(...extraLeft.map(w => centerOf(w.bbox)[0]));
    const leftCands = cands.filter(c => c.bbox[2] <= gx0 && c.bbox[2] >= maxExtraX);
    rightOfHit = pickBest(leftCands.filter(c => vOverlap(c.bbox)), c => gx0 - c.bbox[2])
              || pickBest(leftCands, c => gx0 - c.bbox[2]);
  }

  relInputs.below.value = belowHit ? belowHit.text : '';
  relInputs.above.value = aboveHit ? aboveHit.text : '';
  relInputs.left_of.value = leftOfHit ? leftOfHit.text : '';
  relInputs.right_of.value = rightOfHit ? rightOfHit.text : '';

  // Also seed the single-anchor tab with the nearest landmark
  const bestAnchor = belowHit || leftOfHit || rightOfHit || aboveHit;
  if (bestAnchor) {
    ancText.value = bestAnchor.text;
    if (bestAnchor === belowHit) ancDir.value = 'below';
    else if (bestAnchor === aboveHit) ancDir.value = 'above';
    else if (bestAnchor === leftOfHit) ancDir.value = 'left';
    else ancDir.value = 'right';
  }
  updateRule();
}

function updateRule() {
  const rect = activeSelectionRect();
  const fieldName = fieldNameInput.value.trim() || 'Field';
  const stopAt = ruleStopInput.value.trim();
  const maxLines = ruleLinesInput.value ? Number(ruleLinesInput.value) : null;
  coords.value = rect ? JSON.stringify(rect.map(fmt)) : '';
  copy.disabled = !rect;
  suggestRelBtn.disabled = !rect || !pageRuns.length;

  computedPreview = null;
  let ruleObj = null;
  let statusText = '';
  let statusKind = '';
  let previewText = '';

  const targetWords = rect ? new Set(wordsInRect(rect).map(w => w.box)) : new Set();

  if (ruleMode === 'relative') {
    const [px0, py0, px1, py1] = pageBounds();
    const spec = {};
    const anchors = [];
    const problems = [];
    let rx0 = px0, ry0 = py0, rx1 = px1, ry1 = py1;
    const sides = [
      ['below', m => { ry0 = m.bbox[3]; }],
      ['above', m => { ry1 = m.bbox[1]; }],
      ['right_of', m => { rx0 = m.bbox[2]; }],
      ['left_of', m => { rx1 = m.bbox[0]; }],
    ];
    for (const [key, apply] of sides) {
      const val = relInputs[key].value.trim();
      if (!val) continue;
      spec[key] = val;
      const matches = findLandmarkMatches(val);
      if (matches.length === 0) problems.push(`"${val}" not found on this page`);
      else if (matches.length > 1) problems.push(`"${val}" matches ${matches.length} places on this page`);
      else { anchors.push(matches[0].bbox); apply(matches[0]); }
    }
    if (Object.keys(spec).length) {
      ruleObj = {...spec};
      if (stopAt) ruleObj.stop_at = stopAt;
      if (maxLines && maxLines >= 1) ruleObj.lines = maxLines;
      if (problems.length) {
        statusText = problems.join('; ');
        statusKind = 'warn';
      } else if (rx0 >= rx1 || ry0 >= ry1) {
        statusText = 'Landmarks do not enclose an area (edges cross).';
        statusKind = 'warn';
      } else {
        const searchRect = [rx0, ry0, rx1, ry1];
        const captured = wordsInRect(searchRect);
        const extra = rect ? captured.filter(w => !targetWords.has(w.box)) : [];
        const missed = rect ? [...targetWords].filter(b => !captured.some(w => w.box === b)) : [];
        previewText = textOfWords(captured);
        if (rect && !extra.length && !missed.length && captured.length) {
          statusText = `Matches selection exactly (${captured.length} words, zero fixed coordinates).`;
          statusKind = 'ok';
        } else if (extra.length || missed.length) {
          const parts = [];
          if (extra.length) parts.push(`${extra.length} extra word${extra.length === 1 ? '' : 's'}`);
          if (missed.length) parts.push(`${missed.length} missed`);
          statusText = `Captures ${captured.length} words (${parts.join(', ')}). Pick another landmark or set stop_at.`;
          statusKind = 'warn';
        } else {
          statusText = `Captures ${captured.length} words in dynamic region.`;
          statusKind = captured.length ? 'ok' : 'warn';
        }
        computedPreview = {rect: searchRect, anchors, capturedWords: captured, extraWords: extra};
      }
    }
  } else if (ruleMode === 'anchor') {
    const anchorStr = ancText.value.trim();
    const dir = ancDir.value;
    const pad = padUnits(Math.max(0, Number(ancPad.value) || 0));
    if (anchorStr && rect) {
      const matches = findLandmarkMatches(anchorStr);
      if (matches.length !== 1) {
        statusText = matches.length === 0 ? `"${anchorStr}" not found on this page` : `"${anchorStr}" matches ${matches.length} places`;
        statusKind = 'warn';
      } else {
        const a = matches[0].bbox;
        const [gx0, gy0, gx1, gy1] = rect;
        let near, far, from, to;
        if (dir === 'below') {
          near = Math.max(0, gy0 - a[3] - pad);
          far = Math.max(near + padUnits(4), gy1 - a[3] + pad);
          from = gx0 - a[0] - pad;
          to = gx1 - a[0] + pad;
        } else if (dir === 'above') {
          near = Math.max(0, a[1] - gy1 - pad);
          far = Math.max(near + padUnits(4), a[1] - gy0 + pad);
          from = gx0 - a[0] - pad;
          to = gx1 - a[0] + pad;
        } else if (dir === 'right') {
          near = Math.max(0, gx0 - a[2] - pad);
          far = Math.max(near + padUnits(4), gx1 - a[2] + pad);
          from = gy0 - a[1] - pad;
          to = gy1 - a[1] + pad;
        } else {
          near = Math.max(0, a[0] - gx1 - pad);
          far = Math.max(near + padUnits(4), a[0] - gx0 + pad);
          from = gy0 - a[1] - pad;
          to = gy1 - a[1] + pad;
        }
        const searchRect = dir === 'below' ? [a[0] + from, a[3] + near, a[0] + to, a[3] + far]
                         : dir === 'above' ? [a[0] + from, a[1] - far, a[0] + to, a[1] - near]
                         : dir === 'right' ? [a[2] + near, a[1] + from, a[2] + far, a[1] + to]
                         : [a[0] - far, a[1] + from, a[0] - near, a[1] + to];
        const captured = wordsInRect(searchRect);
        const extra = captured.filter(w => !targetWords.has(w.box));
        previewText = textOfWords(captured);
        const lineCount = previewText ? previewText.split('\\n').length : 1;
        ruleObj = {
          text: anchorStr,
          direction: dir,
          box: [near, far, from, to].map(fmt),
          lines: maxLines && maxLines >= 1 ? maxLines : Math.max(lineCount, 1),
        };
        if (stopAt) ruleObj.stop_at = stopAt;
        statusText = extra.length
          ? `Relative box captures ${extra.length} extra word(s). Reduce margin or set stop_at.`
          : `Relative to "${anchorStr}" (${captured.length} words).`;
        statusKind = extra.length ? 'warn' : 'ok';
        computedPreview = {rect: searchRect, anchors: [a], capturedWords: captured, extraWords: extra};
      }
    }
  } else if (ruleMode === 'area' && rect) {
    ruleObj = {area: rect.map(fmt)};
    if (stopAt) ruleObj.stop_at = stopAt;
    if (maxLines && maxLines >= 1) ruleObj.lines = maxLines;
    const captured = wordsInRect(rect);
    previewText = textOfWords(captured);
    statusText = `Fixed page coordinates (${captured.length} words).`;
    statusKind = '';
    computedPreview = {rect, anchors: [], capturedWords: captured, extraWords: []};
  }

  if (statusText) {
    ruleStatus.hidden = false;
    ruleStatus.textContent = statusText;
    ruleStatus.className = `status ${statusKind}`.trim();
  } else {
    ruleStatus.hidden = true;
  }
  if (previewText) {
    rulePreview.hidden = false;
    rulePreview.textContent = previewText;
  } else {
    rulePreview.hidden = true;
  }
  snippetArea.value = ruleObj ? JSON.stringify({[fieldName]: ruleObj}, null, 2) : '';
  copyRuleBtn.disabled = !ruleObj;
  draw();
}

function updateSelectionUI() {
  const rect = activeSelectionRect();
  groupBtn.disabled = selectedBoxes.length < 2;
  clearBtn.disabled = !rect;
  const selectedCols = selectedBoxes.filter(b => b.kind === 'column');
  joinColsBtn.disabled = !canJoinSelectedColumns(selectedCols);
  if (customRect) {
    detail.textContent = 'Custom area';
    groupPreview.hidden = true;
  } else if (selectedBoxes.length === 0) {
    detail.textContent = '';
    groupPreview.hidden = true;
  } else if (selectedBoxes.length === 1) {
    const b = selectedBoxes[0];
    const parts = [kinds[b.kind]?.[0] || b.kind];
    if (b.table != null) parts.push(`Table ${b.table}`);
    if (b.column != null) parts.push(`Col ${b.column}`);
    if (b.row != null) parts.push(`Row ${b.row}`);
    if (b.name) parts.push(b.name);
    if (b.text) parts.push(b.text);
    detail.textContent = parts.join(' · ');
    groupPreview.hidden = true;
  } else {
    detail.textContent = `${isGrouped ? 'Grouped' : 'Selected'} ${selectedBoxes.length} boxes`;
    const text = textOfWords(wordsInRect(rect));
    if (text) {
      groupPreview.hidden = false;
      groupPreview.textContent = text;
    } else {
      groupPreview.hidden = true;
    }
  }
  updateRule();
}

/* ---------- Table column adaptation ---------- */
function buildPageTables(p) {
  pageTables = new Map();
  tableEdits = new Map();
  for (const b of p.boxes) {
    if (b.kind !== 'column' || b.table == null) continue;
    if (!pageTables.has(b.table)) pageTables.set(b.table, []);
    pageTables.get(b.table).push(b);
  }
  for (const [num, cols] of pageTables) {
    cols.sort((a, b) => (a.column || 0) - (b.column || 0));
    tableEdits.set(num, cols.map(c => ({
      x0: Number(c.bbox[0]),
      x1: Number(c.bbox[2]),
      origName: c.name || '',
      name: c.name || '',
      skip: false,
      merged: false,
    })));
  }
  tableSelect.innerHTML = '';
  const nums = [...pageTables.keys()].sort((a, b) => a - b);
  if (!nums.length) {
    tableBox.hidden = true;
    return;
  }
  tableBox.hidden = false;
  for (const num of nums) tableSelect.add(new Option(`Table ${num}`, String(num)));
  tablePickRow.hidden = nums.length <= 1;
  renderTableCols();
}

function currentTableNum() { return Number(tableSelect.value); }

function canJoinSelectedColumns(cols) {
  if (cols.length < 2) return false;
  const tableNum = cols[0].table;
  if (!cols.every(c => c.table === tableNum)) return false;
  const indices = cols.map(c => c.column).sort((a, b) => a - b);
  return indices.every((v, i) => i === 0 || v === indices[i - 1] + 1);
}

function renderTableCols() {
  const num = currentTableNum();
  const cols = tableEdits.get(num);
  if (!cols) return;
  tableColsEl.innerHTML = '';
  cols.forEach((col, i) => {
    const row = document.createElement('div');
    row.className = 'col-row';
    const idx = document.createElement('span');
    idx.textContent = `#${i + 1}`;
    const input = document.createElement('input');
    input.type = 'text';
    input.value = col.name;
    input.disabled = col.skip;
    input.placeholder = col.origName || `Column ${i + 1}`;
    input.setAttribute('aria-label', `Column ${i + 1} name`);
    input.addEventListener('input', () => {
      col.name = input.value;
      updateTableSnippet();
      draw();
    });
    const skipLabel = document.createElement('label');
    skipLabel.title = 'Skip this column';
    const skip = document.createElement('input');
    skip.type = 'checkbox';
    skip.checked = col.skip;
    skip.addEventListener('change', () => {
      col.skip = skip.checked;
      input.disabled = col.skip;
      updateTableSnippet();
      draw();
    });
    skipLabel.append(skip, 'Skip');
    const mergeBtn = document.createElement('button');
    mergeBtn.type = 'button';
    mergeBtn.textContent = 'Join →';
    mergeBtn.title = 'Join this column with the next column';
    mergeBtn.disabled = i >= cols.length - 1;
    mergeBtn.addEventListener('click', () => {
      const next = cols[i + 1];
      col.x1 = next.x1;
      col.name = [col.name, next.name].filter(Boolean).join(' ') || col.origName;
      col.merged = true;
      cols.splice(i + 1, 1);
      renderTableCols();
      draw();
    });
    row.append(idx, input, skipLabel, mergeBtn);
    tableColsEl.append(row);
  });
  updateTableSnippet();
}

function updateTableSnippet() {
  const num = currentTableNum();
  const cols = tableEdits.get(num);
  if (!cols) return;
  const orig = pageTables.get(num) || [];
  const merged = cols.length !== orig.length || cols.some(c => c.merged);
  const hasSkip = cols.some(c => c.skip);
  const hasUnnamedOrig = orig.some(c => !c.name);
  const origNames = orig.map(c => c.name || '');
  const uniqueOrig = new Set(origNames.filter(Boolean)).size === origNames.length && !hasUnnamedOrig;

  const out = {};
  if (merged) {
    out.vertical_strategy = 'explicit';
    const lines = [cols[0].x0, ...cols.map(c => c.x1)].map(fmt);
    out.explicit_vertical_lines = lines;
    out.columns = cols.map(c => (c.skip || !c.name.trim()) ? null : c.name.trim());
  } else if (hasSkip || !uniqueOrig) {
    out.columns = cols.map(c => (c.skip || !c.name.trim()) ? null : c.name.trim());
  } else {
    const map = {};
    for (const col of cols) {
      const target = col.name.trim();
      if (target && target !== col.origName) map[target] = col.origName;
    }
    if (Object.keys(map).length) out.columns = map;
  }
  tableSnippet.value = Object.keys(out).length ? JSON.stringify(out, null, 2) : '// No column changes yet';
}

joinColsBtn.addEventListener('click', () => {
  const selectedCols = selectedBoxes.filter(b => b.kind === 'column');
  if (!canJoinSelectedColumns(selectedCols)) return;
  const num = selectedCols[0].table;
  tableSelect.value = String(num);
  const cols = tableEdits.get(num);
  const xs = selectedCols.map(c => Number(c.bbox[0]));
  const minX = Math.min(...xs);
  const maxX = Math.max(...selectedCols.map(c => Number(c.bbox[2])));
  const startIdx = cols.findIndex(c => Math.abs(c.x0 - minX) < 1e-4);
  const endIdx = cols.findIndex(c => Math.abs(c.x1 - maxX) < 1e-4);
  if (startIdx >= 0 && endIdx > startIdx) {
    const group = cols.slice(startIdx, endIdx + 1);
    const merged = {
      x0: group[0].x0,
      x1: group[group.length - 1].x1,
      origName: group[0].origName,
      name: group.map(c => c.name).filter(Boolean).join(' '),
      skip: false,
      merged: true,
    };
    cols.splice(startIdx, endIdx - startIdx + 1, merged);
    selectedBoxes = [];
    renderTableCols();
    updateSelectionUI();
  }
});

resetColsBtn.addEventListener('click', () => {
  const num = currentTableNum();
  const orig = pageTables.get(num) || [];
  tableEdits.set(num, orig.map(c => ({
    x0: Number(c.bbox[0]),
    x1: Number(c.bbox[2]),
    origName: c.name || '',
    name: c.name || '',
    skip: false,
    merged: false,
  })));
  renderTableCols();
  draw();
});
tableSelect.addEventListener('change', () => { renderTableCols(); draw(); });

/* ---------- Drawing ---------- */
function outline(bounds, color, thick = 1, dash = []) {
  const [x, y, right, bottom] = points(bounds);
  ctx.save();
  ctx.strokeStyle = color;
  ctx.lineWidth = thick * width / paper.width;
  ctx.setLineDash(dash.map(d => d * width / paper.width));
  ctx.strokeRect(x, y, right - x, bottom - y);
  ctx.restore();
}
function fillBox(bounds, fill) {
  const [x, y, right, bottom] = points(bounds);
  ctx.save();
  ctx.fillStyle = fill;
  ctx.fillRect(x, y, right - x, bottom - y);
  ctx.restore();
}

function draw() {
  if (!page) return;
  ctx.clearRect(0, 0, width, height);
  ctx.fillStyle = '#172337';
  for (const box of page.boxes) {
    if (box.kind !== 'word' || !box.text) continue;
    const [x, y, right, bottom] = points(box.bbox);
    if (right <= x || bottom <= y) continue;
    ctx.font = `${(bottom - y) * 1.12}px sans-serif`;
    ctx.textBaseline = 'alphabetic';
    ctx.fillText(box.text, x, bottom, right - x);
  }
  for (const box of page.boxes) {
    if (!active.has(box.kind)) continue;
    if (box.kind === 'column') continue; // drawn below with edited names
    outline(box.bbox, kinds[box.kind][1], 2);
  }
  if (active.has('column')) {
    for (const [num, cols] of tableEdits) {
      const orig = pageTables.get(num);
      if (!orig || !orig.length) continue;
      const top = Number(orig[0].bbox[1]);
      const bottom = Number(orig[0].bbox[3]);
      cols.forEach((col, i) => {
        const b = [col.x0, top, col.x1, bottom];
        if (col.skip) fillBox(b, 'rgba(148, 163, 184, 0.22)');
        outline(b, kinds.column[1], 2, col.skip ? [6, 4] : []);
        const [px, py] = points(b);
        const label = `#${i + 1}${col.skip ? ' (skip)' : col.name ? ': ' + col.name : ''}`;
        ctx.save();
        const fontSize = Math.max(8, Math.min(11, width * 0.015));
        ctx.font = `600 ${fontSize}px sans-serif`;
        const tw = ctx.measureText(label).width + 6;
        const th = fontSize + 4;
        const ly = Math.max(0, py - th);
        ctx.fillStyle = col.skip ? '#64748b' : '#4b53bc';
        ctx.fillRect(px, ly, tw, th);
        ctx.fillStyle = 'white';
        ctx.textBaseline = 'top';
        ctx.fillText(label, px + 3, ly + 2);
        ctx.restore();
      });
    }
  }
  if (computedPreview) {
    fillBox(computedPreview.rect, 'rgba(24, 117, 104, 0.10)');
    outline(computedPreview.rect, '#187568', 3, [8, 4]);
    for (const a of computedPreview.anchors) {
      fillBox(a, 'rgba(206, 73, 52, 0.16)');
      outline(a, '#ce4934', 3);
    }
    for (const w of computedPreview.capturedWords) {
      fillBox(w.bbox, 'rgba(16, 128, 74, 0.16)');
    }
    for (const w of computedPreview.extraWords) {
      fillBox(w.bbox, 'rgba(217, 119, 6, 0.30)');
      outline(w.bbox, '#b45309', 2);
    }
  }
  for (const box of selectedBoxes) {
    fillBox(numBox(box.bbox), 'rgba(28, 85, 153, 0.12)');
    outline(numBox(box.bbox), '#1c5599', 2.5, selectedBoxes.length > 1 ? [5, 3] : []);
  }
  const rect = activeSelectionRect();
  if (rect) outline(rect, '#101a2d', 4);
}

/* ---------- Pointer interactions ---------- */
function position(event) {
  const rect = paper.getBoundingClientRect();
  const clamp = value => Math.min(1, Math.max(0, value));
  const x = clamp((event.clientX - rect.left) / rect.width);
  const y = clamp((event.clientY - rect.top) / rect.height);
  return units === 'points' ? [x * width, y * height] : [x, y];
}
function rectangle([x, y], [toX, toY]) {
  return [Math.min(x, toX), Math.min(y, toY), Math.max(x, toX), Math.max(y, toY)];
}
function boxAt(x, y) {
  let smallest = Infinity, match = null;
  for (const box of page.boxes) {
    if (!active.has(box.kind)) continue;
    const [x0, y0, x1, y1] = numBox(box.bbox);
    const size = (x1 - x0) * (y1 - y0);
    if (x >= x0 && x <= x1 && y >= y0 && y <= y1 && size <= smallest) {
      smallest = size;
      match = box;
    }
  }
  return match;
}
function textAtBox(box) {
  if (!box) return '';
  if (box.name && ['label', 'proposed_label', 'column'].includes(box.kind)) return box.name;
  // Find the containing horizontal run if user clicked a word or line
  const b = numBox(box.bbox);
  const hitRun = pageRuns.find(r => inRect(b, r.bbox));
  if (hitRun) return hitRun.clean;
  if (box.text) return box.text;
  return textOfWords(wordsInRect(b));
}
function clearPickMode() {
  pickingSlot = null;
  for (const btn of document.querySelectorAll('[data-pick]')) btn.classList.remove('active');
}

paper.addEventListener('pointerdown', event => {
  if (!page || !event.isPrimary || event.button !== 0) return;
  drag = {from: position(event), x: event.clientX, y: event.clientY};
  paper.setPointerCapture(event.pointerId);
});
paper.addEventListener('pointermove', event => {
  if (!drag || !event.isPrimary || pickingSlot) return;
  const moved = Math.hypot(event.clientX - drag.x, event.clientY - drag.y) > 4;
  if (!moved) return;
  const rect = rectangle(drag.from, position(event));
  if (toolMode === 'draw') {
    selectedBoxes = [];
    customRect = rect;
    isGrouped = false;
    updateSelectionUI();
  } else {
    draw();
    outline(rect, '#1c5599', 2, [5, 3]);
  }
});
paper.addEventListener('pointercancel', () => { drag = null; draw(); });
paper.addEventListener('pointerup', event => {
  if (!drag || !event.isPrimary) return;
  const end = position(event);
  const moved = Math.hypot(event.clientX - drag.x, event.clientY - drag.y) > 4;
  const start = drag.from;
  drag = null;

  if (pickingSlot) {
    const match = boxAt(end[0], end[1]);
    const label = textAtBox(match);
    if (label) {
      if (pickingSlot === 'anchor') ancText.value = label;
      else if (relInputs[pickingSlot]) relInputs[pickingSlot].value = label;
      clearPickMode();
      updateRule();
    } else {
      clearPickMode();
      detail.textContent = 'No text at clicked box. Enable diagnostic_values or type the landmark text.';
    }
    return;
  }

  if (moved) {
    const rect = rectangle(start, end);
    if (toolMode === 'draw') {
      selectedBoxes = [];
      customRect = rect;
      isGrouped = false;
    } else {
      const layerPriority = ['line', 'word', 'cell', 'column', 'block', 'value', 'label', 'proposed_label'];
      const pickLayer = layerPriority.find(k => active.has(k) && page.boxes.some(b => b.kind === k && inRect(numBox(b.bbox), rect)));
      const hits = pickLayer ? page.boxes.filter(b => b.kind === pickLayer && inRect(numBox(b.bbox), rect)) : [];
      if (hits.length) {
        customRect = null;
        if (event.shiftKey || event.ctrlKey || event.metaKey || multiCheck.checked) {
          for (const h of hits) if (!selectedBoxes.includes(h)) selectedBoxes.push(h);
        } else {
          selectedBoxes = hits;
        }
        isGrouped = selectedBoxes.length > 1;
        if (isGrouped && ruleMode === 'relative') autoSuggestRelative();
      } else {
        selectedBoxes = [];
        customRect = rect;
        isGrouped = false;
      }
    }
    updateSelectionUI();
    return;
  }

  const match = boxAt(end[0], end[1]);
  if (!match) {
    selectedBoxes = [];
    customRect = null;
    isGrouped = false;
    updateSelectionUI();
    return;
  }
  customRect = null;
  const additive = event.shiftKey || event.ctrlKey || event.metaKey || multiCheck.checked;
  if (additive) {
    const idx = selectedBoxes.indexOf(match);
    if (idx >= 0) selectedBoxes.splice(idx, 1);
    else selectedBoxes.push(match);
  } else {
    selectedBoxes = [match];
  }
  isGrouped = false;
  updateSelectionUI();
});

/* ---------- Controls ---------- */
groupBtn.addEventListener('click', () => {
  if (selectedBoxes.length < 2) return;
  isGrouped = true;
  if (ruleMode === 'relative') autoSuggestRelative();
  updateSelectionUI();
});
clearBtn.addEventListener('click', () => {
  selectedBoxes = [];
  customRect = null;
  isGrouped = false;
  for (const inp of Object.values(relInputs)) inp.value = '';
  ancText.value = '';
  updateSelectionUI();
});
suggestRelBtn.addEventListener('click', autoSuggestRelative);

for (const btn of document.querySelectorAll('[data-rule]')) {
  btn.addEventListener('click', () => {
    ruleMode = btn.dataset.rule;
    for (const other of document.querySelectorAll('[data-rule]')) {
      other.setAttribute('aria-pressed', String(other === btn));
    }
    document.querySelector('#panel-relative').hidden = ruleMode !== 'relative';
    document.querySelector('#panel-anchor').hidden = ruleMode !== 'anchor';
    document.querySelector('#panel-area').hidden = ruleMode !== 'area';
    clearPickMode();
    if (ruleMode === 'relative' && activeSelectionRect() && Object.values(relInputs).every(i => !i.value.trim())) {
      autoSuggestRelative();
    } else {
      updateRule();
    }
  });
}
for (const btn of document.querySelectorAll('[data-pick]')) {
  btn.addEventListener('click', () => {
    const slot = btn.dataset.pick;
    if (pickingSlot === slot) { clearPickMode(); return; }
    clearPickMode();
    pickingSlot = slot;
    btn.classList.add('active');
    detail.textContent = `Click a text box on the page to set "${slot.replace('_', ' ')}".`;
  });
}
for (const btn of document.querySelectorAll('[data-clear]')) {
  btn.addEventListener('click', () => {
    const slot = btn.dataset.clear;
    if (slot === 'anchor') ancText.value = '';
    else if (relInputs[slot]) relInputs[slot].value = '';
    updateRule();
  });
}
for (const el of [fieldNameInput, ruleStopInput, ruleLinesInput, ancText, ancDir, ancPad, ...Object.values(relInputs)]) {
  el.addEventListener('input', updateRule);
  el.addEventListener('change', updateRule);
}

async function copyText(el, okMsg, fallbackMsg) {
  el.select();
  try {
    await navigator.clipboard.writeText(el.value);
    detail.textContent = okMsg;
  } catch {
    detail.textContent = fallbackMsg;
  }
}
copy.addEventListener('click', () => copyText(coords, 'Area copied', 'Area selected. Use your copy shortcut.'));
copyRuleBtn.addEventListener('click', () => copyText(snippetArea, 'Rule copied', 'Rule selected. Use your copy shortcut.'));
copyTableBtn.addEventListener('click', () => copyText(tableSnippet, 'Table binding copied', 'Table binding selected. Use your copy shortcut.'));

function pageChanged() {
  page = pages[pageSelect.value];
  selectedBoxes = [];
  customRect = null;
  isGrouped = false;
  clearPickMode();
  for (const inp of Object.values(relInputs)) inp.value = '';
  ancText.value = '';
  if (!page) {
    paper.hidden = true;
    detail.textContent = 'There are no selected pages.';
    return;
  }
  paper.hidden = false;
  width = Number(page.width_pt);
  height = Number(page.height_pt);
  const scale = 1800 / Math.max(width, height);
  paper.width = Math.max(1, Math.round(width * scale));
  paper.height = Math.max(1, Math.round(height * scale));
  ctx.setTransform(paper.width / width, 0, 0, paper.height / height, 0, 0);
  pageRuns = buildPageRuns(page);
  buildPageTables(page);
  updateSelectionUI();
}
pageSelect.addEventListener('change', pageChanged);
pageChanged();
</script>
</html>
"""
