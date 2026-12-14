import type {RecipeDocument} from './document';
/** Exact domain values. Decimals and ISO dates are strings, Int64 is bigint. */
export type Scalar = null | boolean | string | bigint;
export type Data = null | boolean | string | number | bigint | Data[] | {[key: string]: Data};
/** Integer metadata in returned records is bigint too. */
export type RecordData = {[key: string]: unknown};
export interface Binding {path: string | readonly string[]; adapter: 'json' | 'ndjson' | 'csv' | 'xlsx' | 'sqlite'; settings?: {[key: string]: Data}}
export type Bindings = {[source: string]: Binding};
/** What a run may use, and how. Without roots it may read the files it is given and write to its destination. */
export type Policy = PolicyOptions & (
  | {allowed_read_roots: string[]; allowed_output_roots: string[]}
  | {allowed_read_roots?: undefined; allowed_output_roots?: undefined});
export interface PolicyOptions {limits?: {[key: string]: number | bigint}; diagnostic_values?: boolean; placement?: 'local' | 'prefer_source' | 'require_source'; transfers?: 'none' | 'keys'; evidence?: 'problems' | 'full'; spill_directory?: string}
export interface Diagnostic extends RecordData {code: string; phase: string; message: string; severity: string; remediation: string | null}
/** `message` says what went wrong, where, and how to fix it. `record` has each part by itself. */
export class IresiphiError extends Error {
  readonly code: string; readonly phase: string; readonly record: Diagnostic;
  readonly report?: Run; readonly report_id: string | null;
}
export class Recipe {
  /** Validates a recipe document, or the text of a saved `.iresiphi` file. */
  constructor(document: string | RecipeDocument);
  readonly hash: string;
  toJson(): string;
  /** Write this recipe as a new `.iresiphi` file. An existing file is never replaced. */
  save(path: string): void;
  canonicalJson(): string;
  validate(bindings?: Bindings, policy?: Policy, dataChecks?: 'none' | 'full'): RecordData & {valid: boolean};
  explain(bindings?: Bindings, policy?: Policy): RecordData;
  /**
   * This recipe drawn as one HTML page that loads nothing else: how files become outputs, and
   * which field matches which. With `bindings`, sources that share a file are drawn as that
   * file. With `run`, each step shows its row counts. No file is opened.
   */
  draw(bindings?: Bindings, run?: Run): string;
  close(): void;
}
export class Run {
  private constructor();
  readonly runId: string; readonly status: string;
  readonly manifest: RecordData; readonly diagnostics: Diagnostic[]; readonly outputs: string[];
  schema(table: string): RecordData[];
  rowCount(table: string): bigint;
  /** Every row of one output in turn. */
  rows(table: string): Generator<{[column: string]: Scalar}>;
  batch(table: string, offset?: number, rows?: number): {[column: string]: Scalar}[];
  batches(table: string, rows?: number): Generator<{[column: string]: Scalar}[]>;
  /** The evidence records of one kind. After a run with a `destination`, `readBundle` has them, and this fails with `OUTPUT_WRITTEN`. */
  evidence(kind?: 'primary' | 'candidate' | 'detail' | 'allocation'): RecordData[];
  close(): void;
}
/** Open a saved `.iresiphi` file. */
export function load(path: string): Recipe;
export interface RunSettings {
  signal?: AbortSignal;
  /** Writes the outputs to a new directory instead of keeping them in the result. `readBundle` reads it. */
  destination?: string;
  policy?: Policy;
}
/**
 * Run `recipe` over `bindings`, which gives each source's file by the source's name, such as
 * `{lines: csv('lines.csv')}`. Without a policy that lists roots, the run reads those files
 * and writes to `destination`, and nothing else.
 */
export function run(recipe: Recipe, bindings: Bindings, settings?: RunSettings): Promise<Run>;
export function run(recipe: Recipe, bindings: Bindings, policy: Policy, settings?: Omit<RunSettings, 'policy'>): Promise<Run>;
/**
 * Read every table of a directory that a run with a `destination` wrote: the outputs, and
 * the tables the run adds, whose names start with `_`, such as `_evidence`. The rows have
 * the values that `Run.rows` gives. Every row is held in memory.
 */
export function readBundle(directory: string): Promise<{[table: string]: {[column: string]: Scalar}[]}>;

/** Deferred declarations. No sources open until collect/run. Execution currently
 * materializes source rows; collect also retains output rows. */
export class Pipeline {
  constructor(recipe: Recipe, bindings: Bindings, policy?: Policy);
  explain(): RecordData;
  collect(settings?: {signal?: AbortSignal}): Promise<Run>;
  run(destination: string, settings?: {signal?: AbortSignal}): Promise<Run>;
}
export function plan(recipe: Recipe, bindings: Bindings, policy?: Policy): Pipeline;
