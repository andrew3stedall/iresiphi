import type {RecipeDocument} from './document';
/** Exact domain values. Decimals and ISO dates are strings, Int64 is bigint. */
export type Scalar = null | boolean | string | bigint;
export type Data = null | boolean | string | number | bigint | Data[] | {[key: string]: Data};
/** Integer metadata in returned records is bigint too. */
export type RecordData = {[key: string]: unknown};
/** JSON held in memory, as `json` makes it. `refused` says why a value could not be written as JSON, and `remediation` what to do instead. */
export type InMemory = {memory: Uint8Array; listed?: boolean} | {refused: string; remediation?: string};
export interface Binding {path: string | InMemory | readonly (string | InMemory)[]; adapter: 'json' | 'ndjson' | 'csv' | 'xlsx' | 'sqlite' | 'arrow' | 'parquet' | 'postgres' | 'snowflake'; settings?: {[key: string]: Data}}
export type Bindings = {[source: string]: Binding};
/** What a run may use, and how. Without roots it may read the files it is given and write to its destination. */
export type Policy = PolicyOptions & (
  | {allowed_read_roots: string[]; allowed_output_roots: string[]}
  | {allowed_read_roots?: undefined; allowed_output_roots?: undefined});
export interface PolicyOptions {allowed_read_uris?: string[]; allowed_output_uris?: string[]; allowed_database_targets?: string[]; limits?: {[key: string]: number | bigint}; diagnostic_values?: boolean; placement?: 'local' | 'prefer_source' | 'require_source'; transfers?: 'none' | 'keys'; evidence?: 'problems' | 'full' | 'full_compact'}
export interface Diagnostic extends RecordData {
  code: string; phase: string; message: string; severity: string;
  context: string | null; subject: string | null; check: string | null;
  affected_outputs: string[]; affected_count: bigint | null; count_status: 'exact' | 'unknown';
  samples: {source: string; binding: string; fingerprint: string; location: string}[];
  samples_truncated: boolean; values: unknown[] | null;
  /** How to correct the problem. */
  remediation: string | null;
  /** How to accept the problem instead, if there is a way. It corrects nothing, so whoever reviews the recipe or policy should see it. */
  loosens: string | null;
  /** Further faults found in the same recipe. None of them follows from another one listed. */
  others?: Diagnostic[];
}
/** `message` says what went wrong, where, and how to fix it, for every fault found. `record` has each part by itself. */
export class IresiphiError extends Error {
  readonly others: readonly Diagnostic[];
  readonly code: string; readonly phase: string; readonly severity: string;
  readonly context: string | null; readonly subject: string | null; readonly check: string | null;
  readonly remediation: string | null; readonly loosens: string | null;
  readonly affected_outputs: string[]; readonly affected_count: bigint | null;
  readonly count_status: 'exact' | 'unknown'; readonly samples: Diagnostic['samples'];
  readonly samples_truncated: boolean; readonly values: unknown[] | null;
  readonly record: Diagnostic & {others: Diagnostic[]; report_id: string | null};
  readonly report?: Run; readonly report_id: string | null;
}
export class Recipe {
  /** Validates a recipe document, or the text of a saved `.iresiphi` file. */
  constructor(document: string | RecipeDocument);
  readonly hash: string;
  toJson(): string;
  /** Write this recipe as a new, readable `.iresiphi` file with the same hash. An existing file is never replaced. */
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
  evidence(kind?: 'primary' | 'candidate' | 'detail' | 'allocation' | 'duplicate'): RecordData[];
  close(): void;
}
/** A workbook whose sheet, or a database whose table, is not named. Only `inspect` takes one. */
export type Unnamed = {path: string | readonly string[]; adapter: 'xlsx' | 'sqlite'; settings: {sheet?: undefined; range?: undefined; table?: undefined; [name: string]: Data | undefined}};
export type StoredAs = 'text' | 'number' | 'boolean' | 'date' | 'timestamp' | 'real' | 'blob' | 'error' | 'formula_without_result' | 'other';
/** A type that reads a column, with the settings its file then needs, each as it is written for one field. */
export interface Reading {
  type: 'boolean' | 'date' | 'timestamp' | 'int64' | 'decimal' | 'string';
  date_format?: string; number_format?: {thousands?: ',' | '.' | ' ' | "'"; decimal?: '.' | ','; symbol?: string; negative?: 'minus' | 'brackets' | 'trailing_minus'};
  excel_dates?: true; decimal_quantization?: {scale: bigint; rounding: 'half_even'};
}
export interface ColumnContents {
  /** A column name, or a JSON pointer from the record. */
  name: string;
  /** Every type that reads all values, the likeliest first. */
  reads_as: Reading[];
  /** A type that reads most values, when only text reads all, and where the `others` are. */
  nearly?: Reading & {others: bigint; places: string[]};
  /** How many values are stored each way. Not given for CSV, where all are text. */
  stored?: {[kind in StoredAs]?: bigint};
  blank: bigint; distinct: bigint;
  /** A few of the values, where the policy sets `diagnostic_values`. */
  samples?: string[];
}
/** Something a run would refuse, or might take for a record, and the setting for it. */
export interface Note {code: string; message: string; remediation: string; places?: string[]}
export interface TableContents {
  sheet?: string; table?: string;
  /** The named ranges and tables on a sheet, each of which `xlsx` takes as `range`. */
  ranges?: string[];
  /** The arrays that lead to the records of a JSON level, from the outermost in, as `nested` takes them. */
  arrays?: string[];
  rows: bigint; left_out?: bigint; columns: ColumnContents[];
  key?: {columns: string[]; unique: boolean; blank: bigint; repeated: bigint; places: string[]};
  notes: Note[];
}
export interface Contents {adapter: Binding['adapter']; files: bigint; tables: TableContents[]}
/**
 * What a file holds, for writing a recipe that reads it: its tables and columns, the types
 * that read each column, and whether `key` is unique. Leave out the sheet of a workbook or
 * the table of a database to look at all of them. Several types or formats can fit a
 * column, and none is chosen for you. The report has no values of the file, unless
 * `policy` sets `diagnostic_values`.
 */
export function inspect(file: Binding | Unnamed, settings?: {key?: string | readonly string[]; policy?: Policy}): Promise<Contents>;
/** Open a saved `.iresiphi` file. */
export function load(path: string): Recipe;
export interface RunSettings {
  signal?: AbortSignal;
  /** Writes the outputs to a new directory instead of keeping them in the result. `readBundle` reads it. */
  destination?: string;
  bundleFormat?: "csv" | "parquet" | "arrow";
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
  run(destination: string, settings?: Pick<RunSettings, "signal" | "bundleFormat">): Promise<Run>;
}
export function plan(recipe: Recipe, bindings: Bindings, policy?: Policy): Pipeline;
