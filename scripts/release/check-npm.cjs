// Check the published preview, its tags and a fresh consumer's installed bytes.
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const spec = '@iresiphi/node@0.1.0';

function verify(record, metadata) {
  assert.equal(record.id, spec);
  assert.match(record.integrity, /^sha512-[A-Za-z0-9+/]{86}==$/);
  assert.equal(metadata.dist.integrity, record.integrity);
  assert.equal(metadata['dist-tags'].next, '0.1.0');
  return metadata['dist-tags'].latest ?? 'unset';
}

function check(file) {
  const record = JSON.parse(fs.readFileSync(file, 'utf8'));
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'iresiphi-preview-'));
  const npm = (...args) => execFileSync('npm', [...args, '--cache', path.join(cwd, 'cache'),
    '--registry=https://registry.npmjs.org/'], {cwd, encoding: 'utf8'});
  try {
    const latest = verify(record, JSON.parse(npm('view', spec, '--json')));
    console.log(spec, record.integrity, 'next=0.1.0', 'latest=' + latest);
    fs.writeFileSync(path.join(cwd, 'package.json'), '{"name":"consumer","private":true}');
    npm('install', '--save-exact', '--ignore-scripts', '--engine-strict', '--no-audit', '--no-fund', spec);
    const lock = JSON.parse(fs.readFileSync(path.join(cwd, 'package-lock.json'), 'utf8'));
    assert.equal(lock.packages['node_modules/@iresiphi/node'].integrity, record.integrity);
    execFileSync(process.execPath, ['-e', `
      const rsp = require('@iresiphi/node');
      const items = rsp.source('items', rsp.record({id: rsp.text()}, {identity: 'id'}), {array: ''});
      const recipe = rsp.recipe('Check', rsp.output('out', {oneRowPer: items, columns: {id: items.id}}));
      rsp.run(recipe, {items: rsp.json([[{id: 'a'}]])}).then(result => {
        require('node:assert/strict').equal(result.batch('out')[0].id, 'a');
        result.close();
      });
    `], {cwd, stdio: 'inherit'});
    console.log('Fresh install passed');
  } finally {
    fs.rmSync(cwd, {recursive: true, force: true});
  }
}

if (require.main === module) check(process.argv[2]);
module.exports = {verify};
