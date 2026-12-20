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
 * Dates are read as `2026-12-31` and numbers as `-1234.50`, unless `Formats` says that the
 * file writes them another way.
 */
import {resolve} from 'node:path';
import type {Rounding} from '../document';
import type {Binding, Data, Unnamed} from '../runtime';

/** What a file writes around the digits of a number. `negative` is how it marks one below zero, beside a minus in front. */
export interface NumberFormat {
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

const file = (path: Files, adapter: Binding['adapter'], settings: {[name: string]: unknown} = {}): Binding => ({
  path: typeof path === 'string' ? location(path) : path.map(location), adapter,
  settings: Object.fromEntries(Object.entries(settings).filter(([, value]) => value !== undefined)) as {[name: string]: Data}});

const written = ({dateFormat, timestampFormat, timezone, numberFormat}: Formats) => ({
  date_format: dateFormat, timestamp_format: timestampFormat, timezone, number_format: numberFormat});

/**
 * A JSON file. The recipe's source says where its rows are. `numberFormat` is for numbers
 * held as text. A JSON number is always read as it is.
 */
export const json = (path: Files, formats: Formats = {}): Binding => file(path, 'json', written(formats));

/** An NDJSON file: one JSON value on each line, and each line is a row. Formats apply as in `json`. */
export const ndjson = (path: Files, formats: Formats = {}): Binding => file(path, 'ndjson', written(formats));

/** A local Parquet file. Experimental: the whole file is held in memory, twice while it is decoded, and the decoder's own buffers count toward no limit. See docs/support.md. */
export const parquet = (path: Files, formats: Formats = {}): Binding => file(path, 'parquet', written(formats));

/** A local Arrow IPC file or stream. Experimental: the whole file is held in memory. See docs/support.md. */
export const arrow = (path: Files, formats: Formats = {}): Binding => file(path, 'arrow', written(formats));

/**
 * A CSV file, with its column names on line 1 unless `headerRow` says which. Lines above
 * them are not read. The text is UTF-8 unless `encoding` names another, such as
 * `windows-1252` or `utf-16`. An empty cell is a missing value, except
 * in a text field, where it is empty text. `nullTokens` are the cells that mean a missing
 * value in any field, instead of `\N`. Include `''` when blank text is missing too.
 */
export const csv = (path: Files, {headerRow, encoding, delimiter, quote, nullTokens, leaveOut, ...formats}: {
  headerRow?: number; encoding?: string; delimiter?: string; quote?: string; nullTokens?: string[]; leaveOut?: LeaveOut;
} & Formats = {}): Binding => file(path, 'csv', {
  header_row: headerRow, encoding, delimiter, quote, null_tokens: nullTokens, leave_out: leaveOut, ...written(formats)});

/**
 * One sheet of an Excel workbook, with its column names in `headerRow`.
 *
 * Excel stores numbers as binary, so a decimal field read from numeric cells needs an entry
 * in `decimalQuantization`. `excelDates` lists the date fields stored as Excel dates and not
 * as text. `dateFormat` and `numberFormat` are for the cells that hold text.
 */
export function xlsx(path: Files, options: {sheet: string} & Sheet): Binding;
/** Every sheet of a workbook, for `inspect`. A run needs the name of one. */
export function xlsx(path: Files, options?: {sheet?: undefined} & Sheet): Unnamed;
export function xlsx(path: Files, {sheet, headerRow = 1, decimalQuantization, excelDates, leaveOut, ...formats}: {sheet?: string} & Sheet = {}): Binding | Unnamed {
  return file(path, 'xlsx', {
    sheet, header_row: headerRow, decimal_quantization: decimalQuantization, excel_dates: excelDates, leave_out: leaveOut, ...written(formats)});
}
type Sheet = {
  headerRow?: number; decimalQuantization?: {[field: string]: {scale: number | bigint; rounding: Rounding}}; excelDates?: string[];
  leaveOut?: LeaveOut;
} & Formats;

/** One table of a SQLite database. */
export function sqlite(path: string, options: {table: string; timezone?: string | {[field: string]: string}}): Binding;
/** Every table of a database, for `inspect`. A run needs the name of one. */
export function sqlite(path: string, options?: {table?: undefined; timezone?: string | {[field: string]: string}}): Unnamed;
export function sqlite(path: string, {table, timezone}: {table?: string; timezone?: string | {[field: string]: string}} = {}): Binding | Unnamed {
  return file(path, 'sqlite', {table, timezone});
}

/** Bind a PostgreSQL table by Unix socket path or PostgreSQL URI. TCP requires an explicit database target allowlist. */
export const postgres = (socket: string, {database, user, schema = 'public', table, timezone, sslmode, passwordEnv}: {
  database: string; user: string; schema?: string; table: string;
  timezone?: string | {[field: string]: string}; sslmode?: 'verify-full' | 'verify-ca' | 'require' | 'disable'; passwordEnv?: string;
}): Binding => file(socket, 'postgres', {database, user, schema, table, timezone, sslmode, password_env: passwordEnv});

/** Bind a Snowflake table through a named profile in an external TOML file. */
export const snowflake = (config: string, {profile, database, schema = 'PUBLIC', table}: {
  profile: string; database: string; schema?: string; table: string;
}): Binding => file(config, 'snowflake', {profile, database, schema, table});
