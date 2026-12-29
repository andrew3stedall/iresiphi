// Measure event-loop delay until the first timer tick after a native run settles.
const rsp = require(process.argv[2]);
const fs = require('node:fs');
const path = require('node:path');
const os = require('node:os');
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-delay-'));
const sales = rsp.source('sales', rsp.record({id: rsp.integer(), price: rsp.decimal(),
  region: rsp.text(), sold: rsp.date()}, {identity: 'id'}));
const recipe = rsp.recipe('Sales', rsp.output('lines', {oneRowPer: sales,
  columns: {id: sales.id, price: sales.price, region: sales.region, sold: sales.sold}}));
async function measure(files, options) {
  let done, peak = 0, last = performance.now();
  const start = last;
  const tick = new Promise(resolve => {
    const timer = setInterval(() => {
      const now = performance.now();
      peak = Math.max(peak, now - last - 5);
      last = now;
      if (done) { clearInterval(timer); resolve(); }
    }, 5);
  });
  try {
    const run = await rsp.run(recipe, files, options);
    const elapsed = performance.now() - start;
    done = true;
    await tick;
    run.close();
    return {elapsed, peak, rssKiB: process.resourceUsage().maxRSS};
  } finally { done = true; }
}
async function main() {
  const file = path.join(root, 'sales.csv');
  for (const count of [10000, 300000]) {
    const rows = Array.from({length: count}, (_, i) => `${i},1.25,east,2026-01-01\n`);
    fs.writeFileSync(file, 'id,price,region,sold\n' + rows.join(''));
    for (const destination of [false, true]) {
      for (let i = 0; i <= 5; i++) {
        const settings = destination ? {destination: path.join(root, `${count}-${i}`)} : undefined;
        const result = await measure({sales: rsp.csv(file)}, settings);
        if (i) console.log(JSON.stringify({node: process.version, count, destination, ...result}));
      }
    }
  }
}
main().finally(() => fs.rmSync(root, {recursive: true}));
