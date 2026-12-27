// Prove host checks run before the native loader and preserve its own errors.
const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const runtime = fs.readFileSync(path.join(path.dirname(require.resolve('..')), 'runtime.js'), 'utf8');

test('unsupported hosts never call the native loader', () => {
  const missing = new Error('missing addon');
  function load({platform = 'linux', arch = 'x64', node = '22.16.0', libc = '2.28'}) {
    const report = {getReport: () => ({header: {glibcVersionRuntime: libc}})};
    vm.runInNewContext(runtime, {
      process: {platform, arch, versions: {node}, report},
      require(name) { assert.equal(name, './iresiphi.node'); throw missing; },
    });
  }
  for (const host of [{platform: 'darwin'}, {arch: 'arm64'}, {node: '23.0.0'},
                       {libc: '2.9'}, {libc: '2.27'}, {libc: null}, {libc: 'musl'}])
    assert.throws(() => load(host), {code: 'ERR_IRESIPHI_UNSUPPORTED_HOST'});
  for (const libc of ['2.28', '2.40', '3.0'])
    assert.throws(() => load({libc}), error => error === missing);
});
