"""Draw the bounding boxes from a PDF inspection in a standalone HTML page."""

import json


def html(inspection):
    """Return an offline viewer for an ``inspect(..., layout=True)`` report.

    Select layers, click an existing box or drag an area on the page, then copy
    its coordinates. Text is visible if inspection allowed diagnostic values.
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
  body { margin: 0; color: var(--foreground, #142338); font: 15px/1.45 system-ui, sans-serif; }
  main { max-width: 1120px; margin: auto; padding-block: 12px; }
  h1 { font-size: 1.5rem; margin: 0 0 12px; }
  p { margin: 4px 0 12px; }
  .workspace { display: grid; grid-template-columns: minmax(0, 1fr) 260px; gap: 20px; }
  aside { align-self: start; padding: 14px; background: var(--card, #f5f7fa); border: 1px solid var(--border, #c7d1de); border-radius: var(--radius, 6px); }
  fieldset { margin: 0 0 12px; padding: 4px 10px; border: 1px solid var(--border, #c7d1de); }
  label.layer { display: flex; align-items: center; gap: 8px; padding: 3px 0; }
  label.layer span { width: 10px; height: 10px; border: 2px solid; }
  canvas { width: 100%; height: auto; background: white; display: block; box-shadow: 0 2px 12px #15284018;
           cursor: crosshair; touch-action: none; }
  select, input, button { font: inherit; }
  select, input[readonly], button { padding: 5px 8px; border: 1px solid var(--border, #9baabd); background: var(--background, white); color: var(--foreground, #142338); }
  input[readonly] { width: 100%; margin: 4px 0 8px; font-family: ui-monospace, monospace; }
  button:not(:disabled) { cursor: pointer; }
  button:disabled { opacity: 0.6; }
  #detail { overflow-wrap: anywhere; }
  @media (max-width: 620px) { .workspace { grid-template-columns: 1fr; } aside { grid-row: 1; } fieldset { display: grid; grid-template-columns: 1fr 1fr; } }
</style>
<main>
  <h1>PDF layout inspection</h1>
  <p><label for="page">Page</label> <select id="page"></select></p>
  <div class="workspace">
    <canvas id="paper" aria-label="PDF text and bounding boxes"></canvas>
    <aside>
      <fieldset id="layers"><legend>Bounding boxes</legend></fieldset>
      <p>Click a box or drag a rectangle. Coordinates start at the top left.</p>
      <label for="coords" id="units">Coordinates</label>
      <input id="coords" readonly>
      <button id="copy" disabled>Copy area</button>
      <p id="detail" aria-live="polite"></p>
    </aside>
  </div>
</main>
<script type="application/json" id="layout">LAYOUT_DATA</script>
<script>
const {units, pages} = JSON.parse(document.querySelector('#layout').textContent);
const pageSelect = document.querySelector('#page');
const paper = document.querySelector('#paper');
const ctx = paper.getContext('2d');
const layers = document.querySelector('#layers');
const coords = document.querySelector('#coords');
const copy = document.querySelector('#copy');
const detail = document.querySelector('#detail');
const kinds = {
  block: ['Blocks', '#656580'],
  line: ['Lines', '#806001'],
  word: ['Words', '#215da2'],
  table: ['Tables', '#6c42a7'],
  cell: ['Table cells', '#9771c7'],
  proposed_label: ['Suggested labels', '#a14c17'],
  label: ['Configured labels', '#ce4934'],
  search: ['Search areas', '#187568'],
  value: ['Extracted lines', '#10804a'],
};
const active = new Set(['word', 'table', 'label', 'search', 'value']);
let page, width, height, selected, drag;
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
  layers.append(label);
}
for (const [index, page] of pages.entries()) {
  pageSelect.add(new Option(`File ${page.file}, page ${page.page}`, index));
}
function select(box, name) {
  selected = box;
  coords.value = box ? JSON.stringify(box.map(n => n.toFixed(units === 'points' ? 2 : 6))) : '';
  copy.disabled = !box;
  detail.textContent = name;
  draw();
}
function pageChanged() {
  page = pages[pageSelect.value];
  if (!page) {
    paper.hidden = true;
    detail.textContent = 'There are no selected pages.';
    return;
  }
  width = Number(page.width_pt);
  height = Number(page.height_pt);
  const scale = 1800 / Math.max(width, height);
  paper.width = Math.max(1, Math.round(width * scale));
  paper.height = Math.max(1, Math.round(height * scale));
  ctx.setTransform(paper.width / width, 0, 0, paper.height / height, 0, 0);
  select(null, '');
}
function points([x0, y0, x1, y1]) {
  return units === 'points' ? [x0, y0, x1, y1].map(Number)
                            : [x0 * width, y0 * height, x1 * width, y1 * height];
}
function outline(bounds, color, thick = 1) {
  const [x, y, right, bottom] = points(bounds);
  ctx.strokeStyle = color;
  ctx.lineWidth = thick * width / paper.width;
  ctx.strokeRect(x, y, right - x, bottom - y);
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
    if (active.has(box.kind)) outline(box.bbox, kinds[box.kind][1], 2);
  }
  if (selected) outline(selected, '#101a2d', 4);
}
function position(event) {
  const rect = paper.getBoundingClientRect();
  const clamp = (value) => Math.min(1, Math.max(0, value));
  const x = clamp((event.clientX - rect.left) / rect.width);
  const y = clamp((event.clientY - rect.top) / rect.height);
  return units === 'points' ? [x * width, y * height] : [x, y];
}
function rectangle([x, y], [toX, toY]) {
  return [Math.min(x, toX), Math.min(y, toY), Math.max(x, toX), Math.max(y, toY)];
}
paper.addEventListener('pointerdown', event => {
  if (!page || !event.isPrimary || event.button !== 0) return;
  drag = {from: position(event), x: event.clientX, y: event.clientY};
  paper.setPointerCapture(event.pointerId);
});
paper.addEventListener('pointermove', event => {
  if (drag && event.isPrimary) select(rectangle(drag.from, position(event)), 'Custom area');
});
paper.addEventListener('pointercancel', () => { drag = null; select(null, ''); });
paper.addEventListener('pointerup', event => {
  if (!drag || !event.isPrimary) return;
  const end = position(event);
  const moved = Math.hypot(event.clientX - drag.x, event.clientY - drag.y) > 3;
  if (moved) {
    select(rectangle(drag.from, end), 'Custom area');
  } else {
    const [x, y] = end;
    let smallest = Infinity, match;
    for (const box of page.boxes) {
      if (!active.has(box.kind)) continue;
      const [x0, y0, x1, y1] = box.bbox.map(Number);
      const size = (x1 - x0) * (y1 - y0);
      if (x >= x0 && x <= x1 && y >= y0 && y <= y1 && size <= smallest) {
        smallest = size;
        match = box;
      }
    }
    if (match) select(match.bbox.map(Number), [kinds[match.kind][0], match.name, match.text].filter(Boolean).join(' · '));
    else select(null, '');
  }
  drag = null;
});
copy.addEventListener('click', async () => {
  coords.select();
  try {
    await navigator.clipboard.writeText(coords.value);
    detail.textContent = 'Area copied';
  } catch {
    detail.textContent = 'Area selected. Use your copy shortcut.';
  }
});
pageSelect.addEventListener('change', pageChanged);
pageChanged();
</script>
</html>
"""
