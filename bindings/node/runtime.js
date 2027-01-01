'use strict';
// The recipe, run and result handles of the Node package, over the native addon. TypeScript authoring and file helpers are in `src/`.
function checkHost() {
  const {platform, arch, versions, report} = process;
  // Otherwise the report looks up the name of every address the process is connected to.
  const network = report?.excludeNetwork;
  if (report) report.excludeNetwork = true;
  const glibc = report?.getReport?.().header?.glibcVersionRuntime;
  if (report) report.excludeNetwork = network;
  const version = /^(\d+)\.(\d+)(?:\.\d+)?$/.exec(glibc);
  if (platform === 'linux' && arch === 'x64' && ['22', '24'].includes(versions.node.split('.')[0])
      && version && (+version[1] > 2 || (+version[1] === 2 && +version[2] >= 28))) return;
  const detected = platform + ' ' + arch + ', Node ' + versions.node + ', glibc ' + (glibc ?? 'unknown');
  const error = new Error('Iresiphi requires Linux x64, Node 22 or 24, glibc 2.28 or later. Detected ' + detected);
  error.code = 'ERR_IRESIPHI_UNSUPPORTED_HOST';
  throw error;
}
checkHost();
const native = require('./iresiphi.node');
const fs = require('node:fs');
const path = require('node:path');
const lossless = require('lossless-json');
const json = {stringify: lossless.stringify, parse: text => lossless.parse(text, undefined, token => /^-?\d+$/.test(token) ? BigInt(token) : token)};
const copy = value => json.parse(json.stringify(value));
/** How many further faults the text of an error lists. A recipe can have hundreds. */
const SHOWN = 20;
const place = record => record.subject ? ` ${record.subject}` : '';
/** How to correct a fault, and apart from that how to accept it. */
const advice = record => [
  ...record.remediation ? [`How to fix: ${record.remediation}`] : [],
  ...record.loosens ? [`Or loosen the check: ${record.loosens}`] : [],
];
/** The lines that list `others`, with advice where it has not been given yet. */
function further(record, others) {
  if (!others.length) return [];
  const lines = [`${others.length} more fault${others.length === 1 ? '' : 's'}:`];
  const given = new Set(advice(record));
  for (const other of others.slice(0, SHOWN)) {
    lines.push(`- ${other.code}${place(other)}: ${other.message}`);
    for (const line of advice(other).filter(line => !given.has(line))) {
      lines.push(`  ${line}`);
      given.add(line);
    }
  }
  if (others.length > SHOWN) lines.push(`and ${others.length - SHOWN} more in error.others`);
  return lines;
}
/** Says what went wrong as `str(error)` does in Python. The bare message is `record.message`. */
class IresiphiError extends Error {
  constructor(record, report) {
    const others = record.others ?? [];
    // Only a policy with diagnostic_values puts values in the record.
    const values = (record.values ?? []).slice(0, 3).map(value => json.stringify(value)).join(', ');
    const found = values ? `\nFound: ${values}${record.values.length > 3 ? ', ...' : ''}` : '';
    const what = `${record.code} [${record.phase}]${place(record)}: ${record.message}${found}`;
    super([what, ...advice(record), ...further(record, others)].join('\n'));
    this.record = {...record, others, report_id: report?.runId ?? null};
    const {message, ...fields} = this.record;
    // Not enumerable, so that printing the error does not repeat what its message says.
    for (const [name, value] of Object.entries({...fields, record: this.record, report}))
      Object.defineProperty(this, name, {value, writable: true, configurable: true, enumerable: false});
  }
}
IresiphiError.prototype.name = 'IresiphiError';
function failure(code, message, {subject = null, check = 'node', remediation = 'Supply an open handle and valid arguments.', loosens = null} = {}) {
  return new IresiphiError({code, phase: 'node', message, severity: 'error', subject,
    context: null, affected_outputs: [], affected_count: null, count_status: 'unknown', samples: [], samples_truncated: false, values: null, check, remediation, loosens});
}
function document(value) {
  if (typeof value === 'string') return value;
  const seen = new Set();
  function check(v, place) {
    if (v === null || ['string', 'boolean', 'bigint'].includes(typeof v)) return;
    if (typeof v === 'number' && Number.isSafeInteger(v)) return;
    if (typeof v !== 'object' || (!Array.isArray(v) && Object.getPrototypeOf(v) !== Object.prototype) || seen.has(v))
      throw failure('NON_PORTABLE', 'Use portable data and tagged exact scalar strings.', {subject: place || '/'});
    seen.add(v); for (const [key, item] of Object.entries(v)) check(item, `${place}/${key}`); seen.delete(v);
  }
  check(value, ''); return json.stringify(value);
}
/** A policy as text. Its type lets a key be undefined, which means the same as leaving the key out. */
function policyText(policy) {
  if (policy === undefined) return undefined;
  if (policy === null || typeof policy !== 'object' || Object.getPrototypeOf(policy) !== Object.prototype) return document(policy);
  return document(Object.fromEntries(Object.entries(policy).filter(([, value]) => value !== undefined)));
}
/** Bindings as text, and beside it the contents that `json` holds in memory, by position. */
class Bound {
  constructor(text, contents = []) { this.text = text; this.contents = contents; }
  /** Of one file. `files` is of an object that has one for each source. */
  static file(file) { return Bound.#of(contents => taken(file, contents)); }
  static files(files) {
    if (files === undefined || files instanceof Bound) return files ?? new Bound();
    if (files === null || typeof files !== 'object') return new Bound(document(files), []);
    return Bound.#of(contents => Object.getPrototypeOf(files) !== Object.prototype ? files
      : Object.fromEntries(Object.entries(files).map(([source, file]) => [source, taken(file, contents)])));
  }
  static #of(take) { const contents = []; return new Bound(document(take(contents)), contents); }
}
function taken(file, contents) {
  const input = each => each?.memory instanceof Uint8Array ? {...each, memory: contents.push(each.memory) - 1} : each;
  if (file === null || typeof file !== 'object' || !Object.hasOwn(file, 'path')) return file;
  return {...file, path: Array.isArray(file.path) ? file.path.map(input) : input(file.path)};
}
function unwrap(text) {
  const result = json.parse(text);
  if (result.error) throw new IresiphiError(result.error);
  return result.value;
}
class Recipe {
  #loaded;
  constructor(input) { this.#loaded = unwrap(native.inspectRecipe(document(input), 'load')); }
  #get() { if (!this.#loaded) throw failure('HANDLE_CLOSED', 'Recipe is closed'); return this.#loaded; }
  get hash() { return this.#get().hash; }
  toJson() { return this.#get().json; }
  save(path) { fs.writeFileSync(path, unwrap(native.inspectRecipe(this.toJson(), 'readable')), {flag: 'wx'}); }
  canonicalJson() { return this.#get().canonical; }
  validate(bindings, policy, dataChecks = 'none') { const {text, contents} = Bound.files(bindings); return unwrap(native.inspectRecipe(this.toJson(), 'validate', text, policyText(policy), dataChecks, contents)); }
  explain(bindings, policy) { const {text, contents} = Bound.files(bindings); return unwrap(native.inspectRecipe(this.toJson(), 'explain', text, policyText(policy), undefined, contents)); }
  draw(bindings, run) { const {text, contents} = Bound.files(bindings); return unwrap(native.drawRecipe(this.toJson(), text, run === undefined ? undefined : json.stringify({manifest: run.manifest, diagnostics: run.diagnostics}), contents)); }
  close() { this.#loaded = null; }
}
function fromTagged(value) {
  switch (value.kind) {
    case 'null': return null;
    case 'int64': return BigInt(value.value);
    case 'decimal': case 'date': case 'timestamp': case 'string': case 'boolean': return value.value;
    default: throw failure('INVALID_VALUE', 'Unknown scalar kind');
  }
}
/** A materialized native result. Every getter returns a fresh JavaScript value. */
class Run {
  #report;
  constructor(report) { this.#report = report; }
  #get() { if (!this.#report) throw failure('HANDLE_CLOSED', 'Run is closed'); return this.#report; }
  get runId() { return this.#get().runId; }
  get status() { return this.#get().status; }
  get manifest() { return json.parse(this.#get().metadata()); }
  get diagnostics() { return json.parse(this.#get().diagnostics()); }
  get outputs() { return this.#get().outputs(); }
  schema(name) { this.rowCount(name); return json.parse(this.#get().schema(String(name))); }
  rowCount(name) { return unwrap(this.#get().count(String(name))); }
  batch(name, offset = 0, rows = this.#get().cap) {
    const report = this.#get();
    if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(rows) || rows < 0)
      throw failure('INVALID_ARGUMENT', 'Batch size and offset must be nonnegative safe integers');
    if (!rows) throw failure('INVALID_ARGUMENT', 'batch rows must be positive');
    if (rows > report.cap)
      throw failure('RESOURCE_LIMIT', `a batch of ${rows} rows exceeds the batch row limit ${report.cap}`,
        {check: 'budget', remediation: 'Ask for fewer rows at a time, up to the limit.', loosens: 'Raise limits.batch_rows in the policy. It goes up to 8192.'});
    const slice = report.slice(String(name), offset, rows);
    if (typeof slice === 'string') return unwrap(slice);
    const {keys, rows: batch} = slice;
    // Inherited setters such as __proto__ must become ordinary own properties.
    if (keys.some(key => key in Object.prototype))
      return batch.map(values => Object.fromEntries(keys.map((key, i) => [key, values[i]])));
    return batch.map(values => {
      const row = {};
      for (let i = 0; i < keys.length; i++) row[keys[i]] = values[i];
      return row;
    });
  }
  *batches(name, rows) {
    for (let offset = 0; ; ) {
      const batch = this.batch(name, offset, rows);
      if (!batch.length) return;
      yield batch;
      offset += batch.length;
    }
  }
  *rows(name) {
    for (const batch of this.batches(name)) {
      for (const row of batch) { this.#get(); yield row; }
    }
  }
  evidence(kind = 'primary') { return unwrap(this.#get().evidence(String(kind))); }
  close() { this.#report?.close(); this.#report = null; }
}
function load(path) { return new Recipe(fs.readFileSync(path, 'utf8')); }
const settingNames = ['signal', 'destination', 'bundleFormat', 'policy'];
/** `run(recipe, files, settings)`, or `run(recipe, files, policy, settings)`. */
async function run(recipe, bindings, policyOrSettings, settings) {
  const only = settings === undefined && settingNames.some(name => name in (policyOrSettings ?? {}));
  const {signal, destination, policy, bundleFormat} = only ? policyOrSettings : {...settings, policy: policyOrSettings};
  const text = recipe.toJson(), {text: b = document(bindings), contents} = Bound.files(bindings), p = policyText(policy);
  const token = new native.CancelToken();
  const cancel = () => token.cancel();
  signal?.addEventListener('abort', cancel, {once: true});
  if (signal?.aborted) cancel();
  try {
    let output;
    try { output = await native.execute(text, b, p, destination, token, bundleFormat, contents); }
    catch (e) { throw refusal(e); }
    const report = output, result = new Run(report);
    if (['failed', 'cancelled'].includes(report.status)) throw new IresiphiError(json.parse(report.firstError()), result);
    return result;
  } finally { signal?.removeEventListener('abort', cancel); }
}
/** The error that a native call was refused with, before its work started. */
function refusal(e) {
  try { unwrap(e.message); } catch (structured) { if (structured instanceof IresiphiError) return structured; }
  return e;
}
/** What a file holds, before there is a recipe for it. */
async function inspect(file, {key = [], policy, layout = false} = {}) {
  const names = typeof key === 'string' ? [key] : [...key];
  const {text, contents} = Bound.file(file), p = policyText(policy);
  let found;
  try { found = await native.inspectFile(text, names, p, contents, layout); } catch (e) { throw refusal(e); }
  return unwrap(found);
}
class Pipeline {
  #recipe; #bindings; #policy;
  constructor(recipe, bindings, policy) {
    this.#recipe = new Recipe(recipe.toJson());
    this.#bindings = Bound.files(bindings); this.#policy = policy === undefined ? undefined : copy(policy);
  }
  explain() { return this.#recipe.explain(this.#bindings, this.#policy); }
  collect(settings = {}) { return run(this.#recipe, this.#bindings, this.#policy, settings); }
  run(destination, settings = {}) {
    return run(this.#recipe, this.#bindings, this.#policy, {...settings, destination});
  }
}
function plan(recipe, bindings, policy) { return new Pipeline(recipe, bindings, policy); }
/** Read every table of a directory that a run with a `destination` wrote. */
async function readBundle(directory) {
  if (typeof directory !== 'string') throw failure('INVALID_ARGUMENT', 'readBundle takes the path of a directory');
  const tables = unwrap(await native.readBundle(path.resolve(directory)));
  return Object.fromEntries(Object.entries(tables).map(([name, {columns, rows}]) => [name,
    rows.map(row => Object.fromEntries(columns.map((column, i) => [column, fromTagged(row[i])])))]));
}
module.exports = {Recipe, Run, Pipeline, load, plan, run, inspect, readBundle, IresiphiError};
Object.defineProperty(module.exports, 'failure', {value: failure});
