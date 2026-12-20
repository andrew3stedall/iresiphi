const {spawnSync} = require('node:child_process');
const {copyFileSync} = require('node:fs');
const path = require('node:path');
const args = ['build', '--locked', '--manifest-path', path.join(__dirname, 'Cargo.toml'),
  '--config', 'profile.dev.package.iresiphi.codegen-units=207'];
const result = spawnSync('cargo', args, {stdio: 'inherit'});
if (result.status !== 0) process.exit(result.status ?? 1);
const library = {
  linux: 'libiresiphi_node.so',
  darwin: 'libiresiphi_node.dylib',
  win32: 'iresiphi_node.dll',
}[process.platform];
if (!library) throw new Error(`Unsupported platform: ${process.platform}`);
const target = process.env.CARGO_TARGET_DIR || path.join(__dirname, 'target');
copyFileSync(path.resolve(target, 'debug', library), path.join(__dirname, 'iresiphi.node'));
