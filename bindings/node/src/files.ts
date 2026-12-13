/**
 * Name the file each source is read from, by its type, and pass them to `run` by source
 * name: `run(recipe, {lines: json('invoices.json'), rates: csv('rates.csv')})`.
 *
 * A relative path is taken from the current directory when it is named here.
 */
import {resolve} from 'node:path';
import type {Rounding} from '../document';
import type {Binding, Data} from '../runtime';

const file = (path: string, adapter: Binding['adapter'], settings: {[name: string]: unknown} = {}): Binding => ({
  path: resolve(path), adapter,
  settings: Object.fromEntries(Object.entries(settings).filter(([, value]) => value !== undefined)) as {[name: string]: Data}});

/** A JSON file. The recipe's source says where its rows are. */
export const json = (path: string): Binding => file(path, 'json');

/** An NDJSON file: one JSON value on each line, and each line is a row. */
export const ndjson = (path: string): Binding => file(path, 'ndjson');

/**
 * A CSV file with one header row, read as UTF-8. An empty cell is a missing value, except
 * in a text field, where it is empty text. `nullTokens` are the cells that mean a missing
 * value in any field, instead of `\N`. Include `''` when blank text is missing too.
 */
export const csv = (path: string, {delimiter, quote, nullTokens}: {delimiter?: string; quote?: string; nullTokens?: string[]} = {}): Binding =>
  file(path, 'csv', {delimiter, quote, null_tokens: nullTokens});

/**
 * One sheet of an Excel workbook, with its column names in `headerRow`.
 *
 * Excel stores numbers as binary, so a decimal field read from numeric cells needs an entry
 * in `decimalQuantization`. `excelDates` lists the date fields stored as Excel dates and not
 * as text.
 */
export const xlsx = (path: string, {sheet, headerRow = 1, decimalQuantization, excelDates}: {
  sheet: string; headerRow?: number; decimalQuantization?: {[field: string]: {scale: number; rounding: Rounding}}; excelDates?: string[];
}): Binding => file(path, 'xlsx', {sheet, header_row: headerRow, decimal_quantization: decimalQuantization, excel_dates: excelDates});

/** One table or view of a SQLite database. */
export const sqlite = (path: string, {table}: {table: string}): Binding => file(path, 'sqlite', {table});
