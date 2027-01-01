/**
 * Name the file each source is read from, by its type, and pass them to `run` by source
 * name: `run(recipe, {lines: json('invoices.json'), rates: csv('rates.csv')})`.
 *
 * A relative path is taken from the current directory when it is named here.
 *
 * A list of paths is read as one source, in the order given, as when each month has a file:
 * `csv(['sales-01.csv', 'sales-02.csv'])`. Every option then applies to every file. Each
 * record's evidence says which file it is in.
 *
 * `json` also takes JSON held in memory, as bytes or as a parsed value, so that an API
 * response needs no file: `json(Buffer.from(await response.arrayBuffer()))`.
 *
 * Dates are read as `2026-12-31` and numbers as `-1234.50`, unless `Formats` says that the
 * file writes them another way.
 */
import {resolve} from 'node:path';
import type {Rounding} from '../document';
import type {Binding, Data, InMemory, Unnamed} from '../runtime';

/** What a file writes around the digits of a number. `negative` is how it marks one below zero, beside a minus in front. */
export interface NumberFormat {
  percent?: 'fraction';
  thousands?: ',' | '.' | ' ' | "'"; decimal?: '.' | ','; symbol?: string; negative?: 'minus' | 'brackets' | 'trailing_minus';
}

/**
 * How a file writes its dates and numbers. Each applies to every date or number field of the
 * file, or to the fields it names: `{dateFormat: {sold: 'DD/MM/YYYY', paid: 'MM/DD/YYYY'}}`.
 */
export interface Formats {
  /**
   * A pattern such as `DD/MM/YYYY`, `D MMM YYYY` or `YYYY-MM-DDTHH:mm:ss`. A time is checked
   * and left out of the date, and the date is not moved to another time zone.
   */
  dateFormat?: string | {[field: string]: string};
  /** Pattern for non-ISO timestamp text such as `DD/MM/YYYY HH:mm:ssZ`. */
  timestampFormat?: string | {[field: string]: string};
  /** Explicit IANA time zone or fixed offset for naive timestamp fields. */
  timezone?: string | {[field: string]: string};
  /** `{thousands: ',', symbol: '$', negative: 'brackets'}` reads `($1,234.50)`. */
  numberFormat?: NumberFormat | {[field: string]: NumberFormat};
}

/**
 * The rows of a file that are not records, such as totals, by what a column holds. A column
 * is named as in the file. `{Invoice: 'Total'}` and `{Invoice: ['Total', '']}` take whole
 * texts, where `''` is a blank cell, and `{Invoice: {starts_with: 'Printed on'}}` takes the
 * start of one. The manifest counts these rows.
 */
export type LeaveOut = {[column: string]: string | string[] | {equals?: string | string[]; starts_with?: string | string[]}};

/** One file, or several read as one source in the order given. */
export type Files = string | readonly string[];

const location = (path: string): string => /^(az|abfss|s3|gs|postgres|postgresql):\/\//i.test(path) ? path : resolve(path);

const file = (path: Files, adapter: Binding['adapter'], settings: {[name: string]: unknown} = {}): Binding =>
  binding(typeof path === 'string' ? location(path) : path.map(location), adapter, settings);

const binding = (path: Binding['path'], adapter: Binding['adapter'], settings: {[name: string]: unknown}): Binding => ({
  path, adapter,
  settings: Object.fromEntries(Object.entries(settings).filter(([, value]) => value !== undefined)) as {[name: string]: Data}});

const formatsAllowed = ['dateFormat', 'timestampFormat', 'timezone', 'numberFormat'];
const jsonAllowed = [...formatsAllowed, 'allowAbsentFields'];

function distance(key: string, name: string): number {
  let row = Array.from({length: name.length + 1}, (_, i) => i);
  for (let i = 0; i < key.length; i++) {
    const next = [i + 1];
    for (let j = 0; j < name.length; j++)
      next.push(Math.min(next[j]! + 1, row[j + 1]! + 1, row[j]! + Number(key[i] !== name[j])));
    row = next;
  }
  return row[name.length]!;
}

function checked<T extends object>(options: T, allowed: string[]): T {
  for (const key of Object.keys(options)) {
    if (allowed.includes(key)) continue;
    const names = [...allowed].sort(), away = new Map(names.map(name => [name, distance(key, name)]));
    const [closest] = [...names].sort((a, b) => away.get(a)! - away.get(b)!);
    throw require('../runtime').failure('INVALID_BINDING', `Unknown option ${key}. Did you mean ${closest}?`, {remediation: `Use only these options: ${names.join(', ')}.`});
  }
  return options;
}

const written = ({dateFormat, timestampFormat, timezone, numberFormat}: Formats) => ({
  date_format: dateFormat, timestamp_format: timestampFormat, timezone, number_format: numberFormat});

/** One input of `json`: a path, the bytes of a document, or the value that `JSON.parse` or `response.json()` returns. */
export type JsonInput = string | Uint8Array | null | boolean | number | bigint | object;

/** Why a value cannot be written as JSON: what it holds, by type and never by value. */
class Unwritable extends Error {}

/** A whole number that JavaScript may have rounded. The value is parsed JSON, so it needs its own advice. */
class Rounded extends Unwritable {
  readonly remediation = 'Give json the original bytes of the document as a Buffer or Uint8Array, or a bigint made from the exact digits. A Number that is already rounded cannot be repaired.';
}

/** How deep a parsed value may go before it is taken to contain itself. The reader allows fewer levels. */
const PARSED_DEPTH = 512;

/** The digits of a finite number without an exponent, which the reader refuses. */
function digits(value: number): string {
  const text = JSON.stringify(value), [number, power] = text.split('e');
  if (power === undefined) return text;
  const sign = number!.startsWith('-') ? '-' : '', [whole, fraction = ''] = number!.replace('-', '').split('.');
  const all = whole! + fraction, point = whole!.length + Number(power);
  if (point <= 0) return `${sign}0.${'0'.repeat(-point)}${all}`;
  return sign + (point >= all.length ? all.padEnd(point, '0') : `${all.slice(0, point)}.${all.slice(point)}`);
}

/** A parsed value as JSON. `JSON.stringify` would leave out or change what JSON cannot hold. */
function parsed(value: unknown, depth = 0, position = 'root'): string {
  if (depth > PARSED_DEPTH) throw new Unwritable('it is nested too deeply, or contains itself');
  if (value === null || typeof value === 'boolean' || typeof value === 'string') return JSON.stringify(value);
  if (typeof value === 'bigint') return value.toString();
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) throw new Unwritable('it holds a number that is NaN or infinite, which JSON cannot hold');
    if (Number.isInteger(value) && !Number.isSafeInteger(value))
      throw new Rounded(`unsafe whole number at ${position}: a JavaScript Number does not keep every digit from 2^53 on`);
    return digits(value);
  }
  // From, not map, so that a hole in a list is refused and not left out.
  if (Array.isArray(value)) return `[${Array.from(value, (item, index) => parsed(item, depth + 1, `${position}[${index}]`)).join()}]`;
  const kind = typeof value === 'object' ? Object.getPrototypeOf(value) : undefined;
  if (kind === null || (kind !== undefined && Object.getPrototypeOf(kind) === null))
    return `{${Object.entries(value as object).map(([key, item], index) => `${JSON.stringify(key)}:${parsed(item, depth + 1, `${position} member ${index + 1}`)}`).join()}}`;
  throw new Unwritable(`it holds a ${typeof value === 'object' ? kind.constructor?.name ?? 'object' : typeof value}, which JSON cannot hold`);
}

/** `listed` says that the input is from a list, which may have been meant as one document. */
function input(each: unknown, listed: boolean): string | InMemory {
  if (typeof each === 'string') return location(each);
  // A copy, so that later changes do not reach the run.
  if (each instanceof Uint8Array) return {memory: Uint8Array.from(each)};
  try {
    return {memory: new TextEncoder().encode(parsed(each)), listed: listed && !Array.isArray(each)};
  } catch (error) {
    // A binding does not know its source, so the refusal is raised where the binding is used.
    if (error instanceof Rounded) return {refused: error.message, remediation: error.remediation};
    if (error instanceof Unwritable) return {refused: `the value given is not parsed JSON: ${error.message}`};
    throw error;
  }
}

/**
 * A JSON file, or JSON held in memory. The recipe's source says where its rows are.
 *
 * `path` can be the bytes of a document, such as the body of a response, or what
 * `JSON.parse` returns. A string is always a path: pass JSON text as `Buffer.from(text)`.
 * What is given is copied, so changing it later does not change a run.
 *
 * A list always means several inputs, each a path, bytes or a parsed value. A parsed
 * document that is itself a list is one input, so wrap it: `json([response])`.
 *
 * Bytes keep every digit. `JSON.parse` makes `1.10` the number `1.1`, and rounds integers
 * past 2^53, before they get here. A number is read by its shortest decimal form.
 *
 * `numberFormat` is for numbers held as text. A JSON number is always read as it is.
 */
export const json = (path: JsonInput | readonly JsonInput[], formats: Formats & {allowAbsentFields?: string[]} = {}): Binding =>
  binding(Array.isArray(path) ? path.map(each => input(each, true)) : input(path, false), 'json', {...written(checked(formats, jsonAllowed)), allow_absent_fields: formats.allowAbsentFields});

/** An NDJSON file: one JSON value on each line, and each line is a row. Formats apply as in `json`. */
export const ndjson = (path: Files, formats: Formats & {allowAbsentFields?: string[]} = {}): Binding => file(path, 'ndjson', {...written(checked(formats, jsonAllowed)), allow_absent_fields: formats.allowAbsentFields});

/** A local Parquet file. Experimental: the whole file is held in memory, twice while it is decoded, and the decoder's own buffers count toward no limit. See docs/support.md. */
export const parquet = (path: Files, formats: Formats = {}): Binding => file(path, 'parquet', written(checked(formats, formatsAllowed)));

/** A local Arrow IPC file or stream. Experimental: the whole file is held in memory. See docs/support.md. */
export const arrow = (path: Files, formats: Formats = {}): Binding => file(path, 'arrow', written(checked(formats, formatsAllowed)));

/**
 * A CSV file, with its column names on line 1 unless `headerRow` says which. Lines above
 * them are not read. The text is UTF-8 unless `encoding` names another, such as
 * `windows-1252` or `utf-16`. An empty cell is a missing value, except
 * in a text field, where it is empty text. `nullTokens` are the cells that mean a missing
 * value in any field, instead of `\N`. Include `''` when blank text is missing too. Any other
 * data cell that starts with two backslashes loses one, so `\\server` reads as `\server`.
 */
export const csv = (path: Files, options: {
  headerRow?: number; encoding?: string; delimiter?: string; quote?: string; nullTokens?: string[]; leaveOut?: LeaveOut;
} & Formats = {}): Binding => {
  const {headerRow, encoding, delimiter, quote, nullTokens, leaveOut, ...formats} = checked(options, [...formatsAllowed, 'headerRow', 'encoding', 'delimiter', 'quote', 'nullTokens', 'leaveOut']);
  return file(path, 'csv', {
  header_row: headerRow, encoding, delimiter, quote, null_tokens: nullTokens, leave_out: leaveOut, ...written(formats)});
};

/**
 * One sheet of an Excel workbook, or a range in it, with its column names in `headerRow`.
 *
 * `sheet` is a name, or a position among the worksheets, where the first is 1. `range` is
 * the name of a named range or an Excel table, and nothing outside of it is a record.
 * `headerRow` counts from 1 at the top of the sheet, or of the range when there is one.
 *
 * Excel stores numbers as binary, so a decimal field read from numeric cells needs an entry
 * in `decimalQuantization`. `excelDates` lists the date fields stored as Excel dates and not
 * as text. `dateFormat` and `numberFormat` are for the cells that hold text.
 */
export function xlsx(path: Files, options: ({sheet: string | number; range?: string} | {sheet?: undefined; range: string}) & Sheet): Binding;
/** Every sheet of a workbook, for `inspect`. A run needs one, or a range. */
export function xlsx(path: Files, options?: {sheet?: undefined; range?: undefined} & Sheet): Unnamed;
export function xlsx(path: Files, options: {sheet?: string | number; range?: string} & Sheet = {}): Binding | Unnamed {
  const {sheet, range, headerRow = 1, decimalQuantization, excelDates, leaveOut, ...formats} = checked(options, [...formatsAllowed, 'sheet', 'range', 'headerRow', 'decimalQuantization', 'excelDates', 'leaveOut']);
  return file(path, 'xlsx', {
    sheet, range, header_row: headerRow, decimal_quantization: decimalQuantization, excel_dates: excelDates, leave_out: leaveOut, ...written(formats)});
}
type Sheet = {
  headerRow?: number; decimalQuantization?: {[field: string]: {scale: number | bigint; rounding: Rounding}}; excelDates?: string[];
  leaveOut?: LeaveOut;
} & Formats;

/** One table of a SQLite database. */
export function sqlite(path: string, options: {table: string; timezone?: string | {[field: string]: string}}): Binding;
/** Every table of a database, for `inspect`. A run needs the name of one. */
export function sqlite(path: string, options?: {table?: undefined; timezone?: string | {[field: string]: string}}): Unnamed;
export function sqlite(path: string, options: {table?: string; timezone?: string | {[field: string]: string}} = {}): Binding | Unnamed {
  const {table, timezone} = checked(options, ['table', 'timezone']);
  return file(path, 'sqlite', {table, timezone});
}

/** How a PDF is read, whatever its records are. */
type PdfText = {
  /** Only text that the file itself has is read. */
  ocr: 'never';
  /** Whether the evidence says where on the page each field comes from. It does unless this is false, which takes less memory. */
  fieldBboxes?: boolean;
  /** Places are in points with 2 decimal places, or parts of the visible page from 0 to 1, with 6. Points when left out. */
  units?: 'points' | 'normalized';
};

/** A whole number, or the text of a decimal such as `'2.5'`. A number with a fraction is refused, as it is not exact. */
export type Length = number | string;

/** The left, top, right and bottom edges, from the top left of the visible page, in `units`. */
export type Box = readonly [Length, Length, Length, Length];

/** How a table goes on over several pages: not at all, where its names are there again, or where its columns are at the same places. */
export type Continuation = 'none' | 'repeated_header' | 'same_columns';
/** What divides the columns or rows of a table. */
export type TableStrategy = 'lines' | 'lines_strict' | 'text' | 'explicit';

/** Which tables of a PDF are read, and how. */
export type PdfTableOptions = PdfText & {
  /** Each row of a table is a record. */
  mode: 'table';
  /** The first row with names, from 1. The rows above it are not read. */
  headerRow?: number;
  /** How many rows the names have. A heading over several columns is joined to those below it, as `Price / Unit`. */
  headerRows?: number;
  /**
   * How the table writes names for which the recipe has others, as `{item: 'Item code'}`. Or a list
   * with the names of all columns from the left, for tables without a row of names, where `null` is
   * a column that is not read.
   */
  columns?: readonly (string | null)[] | {readonly [name: string]: string};
  /** The columns in which each row that a merged cell covers has its value. In others only the first has it. */
  repeatedColumns?: readonly string[];
  /** The columns whose text can go on over several lines of a row, for rows without lines between them. */
  wrappedColumns?: readonly string[];
  leaveOut?: LeaveOut;
  /** Whether the first table of a page goes on with the last one of the page before. */
  continuation?: Continuation;
  /** The row where a table ends, by its text. That row and what is below it are not read. */
  stopAt?: LeaveOut;
  /**
   * The labels of the document that its rows have too, such as an invoice number above the table.
   * A `header` field of the source is one of them also when it is not here. They repeat on every
   * row, so adding them up is refused.
   */
  labels?: Labels;
  /** The label that has another value for each document of a file. */
  startsAt?: string;
  /** Numbers, and ranges such as `'2-5'` or `'3-'`. All pages when left out. */
  pages?: readonly (number | string)[];
  /** Read only this table of each page, from 1. */
  tableIndex?: number;
  /** Read only what is in this box, and cut lines at its edges. */
  crop?: Box;
  /** Read only words and lines that are completely in this box. */
  withinBbox?: Box;
  /** Read only words and lines that are completely outside of this box. */
  outsideBbox?: Box;
  /**
   * What divides the columns. `lines_strict` leaves out the sides of colored areas, `text` takes
   * the space between texts, and `explicit` the places in `explicitVerticalLines`.
   */
  verticalStrategy?: TableStrategy;
  /** The same for the rows. */
  horizontalStrategy?: TableStrategy;
  /** Places from the left of the visible page, in `units`. */
  explicitVerticalLines?: readonly Length[];
  /** Places from its top. */
  explicitHorizontalLines?: readonly Length[];
  /** In points, 3 when left out: lines so close beside each other are one, */
  snapTolerance?: Length;
  /** lines with such a gap go on with each other, */
  joinTolerance?: Length;
  /** lines that end so far from another one still meet it, */
  intersectionTolerance?: Length;
  /** and shorter lines do not count. */
  edgeMinLength?: Length;
} & Formats;

/** Where a value is from its label. */
export type LabelDirection = 'right' | 'below' | 'left' | 'above';
/** How a label of a document is found, and its value. */
export type LabelRule = {
  /** To the right when left out. */
  direction?: LabelDirection;
  /** The nearest and the furthest place of the value from the label, and from where to where across that, in `units`. */
  box?: Box;
  /** A fixed rectangle on the first page of the document, in binding units. */
  area?: Box;
  /** Start the search area below this text landmark on the page. */
  below?: string | readonly string[];
  /** End the search area above this text landmark on the page. */
  above?: string | readonly string[];
  /** Start the search area to the right of this text landmark on the page. */
  rightOf?: string | readonly string[];
  /** End the search area to the left of this text landmark on the page. */
  leftOf?: string | readonly string[];
  /** The most lines the value has. Defaults to all lines for an area or relative bounds, and 1 for a label. */
  lines?: number;
  /** The text before which the value ends. */
  stopAt?: string;
  /** Picks the value of what is there: its group if it has one, or else all that it matches. */
  valueRegex?: string;
  /** Which one counts when the label is there several times. With `only`, all have to say the same. */
  take?: 'only' | 'first' | 'last';
} & ({
  /** How the page writes the label, when that is not the name that the recipe reads. */
  text?: string | readonly string[]; regex?: undefined;
} | {
  /** A pattern for the label, in place of `text`. */
  regex: string; text?: undefined;
});

/** Where the value of each label is, by the name that a field reads. */
export type Labels = {readonly [label: string]: LabelDirection | LabelRule};

/** Which labels of the documents in a PDF are read, and how. */
export type PdfDocumentOptions = PdfText & {
  /** Each file is a record, or each part of it that `startsAt` tells apart. A field reads a label by its name. */
  mode: 'document';
  /** Where the values are of labels that do not have them to the right. */
  labels?: Labels;
  /** The label that has another value for each document of a file. */
  startsAt?: string;
  /** Numbers, and ranges such as `'2-5'` or `'3-'`. All pages when left out. */
  pages?: readonly (number | string)[];
  /** Read only what is in this box. */
  crop?: Box;
  /** Read only words that are completely in this box. */
  withinBbox?: Box;
  /** Read only words that are completely outside of this box. */
  outsideBbox?: Box;
} & Formats;

/** How a PDF is read. */
export type PdfOptions = PdfTableOptions | PdfDocumentOptions | PdfText & {
  /** What is a record: each word, line or block. */
  mode: 'words' | 'lines' | 'blocks';
};

/**
 * The words, lines or blocks of PDF files, the rows of their tables, or whole documents with the
 * values of their labels, each a record with its page and its box.
 *
 * Experimental. Invisible text is left out, so a scan that was made searchable gives no
 * words and no error. See docs/pdf.md.
 */
export function pdf(path: Files, options: PdfOptions): Binding {
  const {mode, ocr, fieldBboxes = true, units = 'points', ...others} = checked(options, [
    'mode', 'ocr', 'fieldBboxes', 'units', ...options.mode === 'table' ? [...tableAllowed, ...formatsAllowed] : [],
    ...options.mode === 'document' ? [...documentAllowed, ...formatsAllowed] : []]);
  const settings = {mode, ocr, field_bboxes: fieldBboxes, units};
  if (options.mode === 'document') {
    const document = others as Omit<PdfDocumentOptions, keyof PdfText | 'mode'>;
    return file(path, 'pdf', {
      ...settings, labels: document.labels && rules(document.labels), starts_at: document.startsAt, pages: document.pages,
      crop: document.crop, within_bbox: document.withinBbox, outside_bbox: document.outsideBbox, ...written(document)});
  }
  if (options.mode !== 'table') return file(path, 'pdf', settings);
  const table = others as Omit<PdfTableOptions, keyof PdfText | 'mode'>;
  return file(path, 'pdf', {
    ...settings, header_row: table.headerRow, header_rows: table.headerRows, columns: table.columns,
    repeated_columns: table.repeatedColumns, wrapped_columns: table.wrappedColumns, leave_out: table.leaveOut,
    continuation: table.continuation, stop_at: table.stopAt, labels: table.labels && rules(table.labels), starts_at: table.startsAt, pages: table.pages, table_index: table.tableIndex,
    crop: table.crop, within_bbox: table.withinBbox, outside_bbox: table.outsideBbox,
    vertical_strategy: table.verticalStrategy, horizontal_strategy: table.horizontalStrategy,
    explicit_vertical_lines: table.explicitVerticalLines, explicit_horizontal_lines: table.explicitHorizontalLines,
    snap_tolerance: table.snapTolerance, join_tolerance: table.joinTolerance,
    intersection_tolerance: table.intersectionTolerance, edge_min_length: table.edgeMinLength, ...written(table)});
}
/** The rules of labels with the names that a binding has for their parts. */
const rules = (labels: Labels) => Object.fromEntries(Object.entries(labels).map(([name, rule]) => {
  if (rule === null || typeof rule !== 'object') return [name, rule];
  const {stopAt, valueRegex, rightOf, leftOf, ...others} = checked(rule, [
    'direction', 'text', 'regex', 'box', 'area', 'below', 'above', 'rightOf', 'leftOf', 'lines', 'stopAt', 'valueRegex', 'take']);
  const all = Object.entries({...others, right_of: rightOf, left_of: leftOf, stop_at: stopAt, value_regex: valueRegex});
  return [name, Object.fromEntries(all.filter(([, value]) => value !== undefined))];
}));
const documentAllowed = ['labels', 'startsAt', 'pages', 'crop', 'withinBbox', 'outsideBbox'];
const tableAllowed = [
  'headerRow', 'headerRows', 'columns', 'repeatedColumns', 'wrappedColumns', 'leaveOut', 'continuation', 'stopAt', 'labels', 'startsAt', 'pages', 'tableIndex', 'crop',
  'withinBbox', 'outsideBbox', 'verticalStrategy', 'horizontalStrategy', 'explicitVerticalLines', 'explicitHorizontalLines',
  'snapTolerance', 'joinTolerance', 'intersectionTolerance', 'edgeMinLength'];

/** Bind a PostgreSQL table by Unix socket path or PostgreSQL URI. TCP requires an explicit database target allowlist. */
export const postgres = (socket: string, options: {
  database: string; user: string; schema?: string; table: string;
  timezone?: string | {[field: string]: string}; sslmode?: 'verify-full' | 'verify-ca' | 'require' | 'disable'; passwordEnv?: string;
}): Binding => {
  const {database, user, schema = 'public', table, timezone, sslmode, passwordEnv} = checked(options, ['database', 'user', 'schema', 'table', 'timezone', 'sslmode', 'passwordEnv']);
  return file(socket, 'postgres', {database, user, schema, table, timezone, sslmode, password_env: passwordEnv});
};

/** Bind a Snowflake table through a named profile in an external TOML file. */
export const snowflake = (config: string, options: {
  profile: string; database: string; schema?: string; table: string;
}): Binding => {
  const {profile, database, schema = 'PUBLIC', table} = checked(options, ['profile', 'database', 'schema', 'table']);
  return file(config, 'snowflake', {profile, database, schema, table});
};
