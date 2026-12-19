/**
 * Write a recipe as records, lookups and expressions.
 *
 * The TypeScript half of python/iresiphi/authoring.py: the same names and rules, with
 * methods where Python has operators. docs/authoring.md is the guide.
 *
 * This layer only builds documents. Rust validates and runs the result. The compiler
 * catches misspelled names and mixed types. What it cannot see, such as combining values
 * of different rows, throws a TypeError on the line that holds it.
 */
import type {RangeBounds, RecipeDocument, Rounding} from '../document';
import {Recipe} from '../runtime';

// ---------------------------------------------------------------- which row a value belongs to

/** A declared source, or a population when it has `recipients`. */
interface Source {
  id: string; record: RecordType<any>; declared: Json; recipients?: Source;
  periods?: Source; // the source a population reads its months from
}
interface Relationship {
  id: string; declared: Json; origin: Source; target: Source;
  uses: Relationship[]; // lookups its keys are read through
  complete: boolean;
}
/** The rows a value is computed for: one value for each of them. */
interface Scope {
  name: string; of: Source | Finished;
  through?: Relationship; // set for detail rows
  parent?: Scope; // the rows that totals of these rows belong to
}
/** An output's parts. */
interface Finished {
  id: string; columns: Map<string, AnyExpr>; declared: Json; anchor: Source; uses: Relationship[]; scope: Scope;
  /** The output whose rows this one groups. */
  summarises?: Finished;
  /** Further outputs whose rows follow those of `summarises`, for a stack. */
  stacked?: Finished[];
}
/** What rows of a source are: reached by which lookups, and which row they are a value of. */
interface Place {source: Source; path: Relationship[]; scope: Scope}
/** A declaration being built. Rust checks the finished document. */
type Json = {[key: string]: any};

/** Where rows and outputs keep their internals, out of the way of field names. */
const inner = Symbol('iresiphi');
const inspect = Symbol.for('nodejs.util.inspect.custom');

const sameStep = (a: Relationship, b: Relationship): boolean => a === b
  || (JSON.stringify(a.declared) === JSON.stringify(b.declared) && a.origin === b.origin && a.target === b.target
    && a.complete === b.complete && a.uses.length === b.uses.length && a.uses.every((use, i) => sameStep(use, b.uses[i]!)));
const sameScope = (a?: Scope, b?: Scope): boolean => a === b || (!!a && !!b && a.of === b.of && a.name === b.name
  && !a.through === !b.through && (!a.through || sameStep(a.through, b.through!)) && sameScope(a.parent, b.parent));
/** Whether `group` is the rows of a summary of `rows`. */
const isGroupOf = (group: Scope, rows: Scope) => !rows.through && !!rows.parent && sameScope(rows.parent, group);
const isOutput = (of: Source | Finished): of is Finished => 'columns' in of;

function suggest(name: string, known: Iterable<string>): string {
  const names = [...known];
  const distance = (a: string, b: string) => {
    let row = Array.from({length: b.length + 1}, (_, i) => i);
    for (let i = 1; i <= a.length; i++) {
      const next = [i];
      for (let j = 1; j <= b.length; j++)
        next.push(Math.min(row[j]! + 1, next[j - 1]! + 1, row[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1)));
      row = next;
    }
    return row[b.length]!;
  };
  const close = names.map(known => ({known, far: distance(name, known)})).sort((a, b) => a.far - b.far)[0];
  return close && close.far <= Math.max(1, name.length / 3) ? `; did you mean "${close.known}"?` : `; it has ${names.join(', ')}`;
}
function knownFields(names: string[], type: RecordType<any>, owner: string): void {
  for (const name of names)
    if (!Object.hasOwn(type.fields, name)) throw new TypeError(`${owner} has no field "${name}"${suggest(name, Object.keys(type.fields))}`);
}
/** Makes reading a name that does not exist an error, for callers no compiler checks. */
function guarded<T extends object>(target: T, missing: (name: string) => string): T {
  return new Proxy(target, {get(of, name) {
    // Promises and JSON.stringify look for these on any object.
    if (typeof name === 'string' && !(name in of) && name !== 'then' && name !== 'toJSON') throw new TypeError(missing(name));
    return Reflect.get(of, name);
  }});
}
const list = <T>(value: T | readonly T[]): T[] => Array.isArray(value) ? [...value] : [value as T];
/** `declared` without the keys that are undefined, false or an empty list. */
const stated = (declared: Json): Json => Object.fromEntries(Object.entries(declared).filter(([, value]) =>
  value !== undefined && value !== false && !(Array.isArray(value) && !value.length)));
const ref = (source: string, field: string, path: string[] = []): Json => ({op: 'field', source, field, path});

// ---------------------------------------------------------------- values

/** The type of a value. */
export type Kind = 'text' | 'decimal' | 'integer' | 'date' | 'boolean';
type Numeric = 'decimal' | 'integer';
/** What the recipe format calls each type. */
const format = {text: 'string', decimal: 'decimal', integer: 'int64', date: 'date', boolean: 'boolean'} as const;

/**
 * A constant beside a value of type K. A decimal is text such as `'1.10'`, or a whole
 * number. A date is text such as `'2026-01-31'`.
 */
export type Constant<K extends Kind = Kind> =
  K extends 'text' | 'date' ? string : K extends 'boolean' ? boolean : K extends 'integer' ? number | bigint : string | number | bigint;
/** A value of type K, or a constant that can stand beside one. */
export type Operand<K extends Kind> = Expr<K> | Constant<K>;
type Condition = Expr<'boolean'>;
type AnyExpr = Expr<any>;
/** Picks the rows that count toward one total. */
export interface Where {where?: Expr<'boolean'>}

/** How an average gives an exact decimal, and which rows it reads. */
export interface Average extends Where {
  /** How many decimal places to keep, from 0 to 38. */
  scale: number;
  rounding?: Rounding;
}

/** How a division gives an exact decimal. */
export interface Division {
  /** How many decimal places to keep, from 0 to 38. */
  scale: number;
  rounding?: Rounding;
  /** What dividing by zero gives: a failed run, which is the default, or a missing value. */
  onZero?: 'error' | 'null';
}

/** A value a recipe computes for each row. */
class Expr<K extends Kind> {
  readonly kind: K;
  /** @internal */ readonly declared: Json;
  /** @internal */ readonly text: string;
  /** @internal */ readonly scope: Scope | undefined;
  /** @internal */ readonly uses: Relationship[];
  /** @internal */ constructor(kind: K, declared: Json, text: string, scope?: Scope, uses: Relationship[] = []) {
    this.kind = kind; this.declared = declared; this.text = text; this.scope = scope; this.uses = uses;
  }

  plus(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return number(this, 'plus', 'add', other) as Expr<K>; }
  minus(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return number(this, 'minus', 'subtract', other) as Expr<K>; }
  times(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return number(this, 'times', 'multiply', other) as Expr<K>; }
  /**
   * This value over `other`, as a decimal with `scale` decimal places. The exact quotient is
   * rounded once, as `round` does. Dividing by zero fails the run, or gives null with `onZero: 'null'`.
   */
  divide(this: Expr<K & Numeric>, other: Operand<K & Numeric>, options: Division): Expr<'decimal'> {
    numeric(this, 'divide()');
    const {scale, rounding = 'half_even', onZero = 'error'} = options ?? {};
    rounds(scale, rounding);
    if (onZero !== 'error' && onZero !== 'null') throw new TypeError(`onZero is 'error' or 'null', not ${onZero}`);
    const quotient = pair(this, 'divide', 'divide', other, 'decimal');
    return new Expr('decimal', {...quotient.declared, scale, rounding, on_zero: onZero}, quotient.text, quotient.scope, quotient.uses);
  }
  /** The same size with the other sign. */
  negate(this: Expr<K & Numeric>): Expr<K> {
    const value = number(literal(numeric(this, 'negate()'), 0), 'minus', 'subtract', this);
    return change(this, this.kind, value.declared, 'negate()') as Expr<K>;
  }
  /** The size without the sign, such as a variance in either direction. */
  abs(this: Expr<K & Numeric>): Expr<K> {
    const zero = literal(numeric(this, 'abs()'), 0);
    const negative: Json = {op: 'less', left: this.declared, right: zero.declared};
    return change(this, this.kind, {op: 'case', condition: negative, then: this.negate().declared, otherwise: this.declared}, 'abs()') as Expr<K>;
  }
  /** Round to `scale` decimal places. By default an exact half goes to the even digit, so 0.125 becomes 0.12. */
  round(this: Expr<K & 'decimal'>, scale: number, rounding: Rounding = 'half_even'): Expr<'decimal'> {
    if ((this.kind as Kind) !== 'decimal') throw new TypeError(`${this} is ${this.kind}; only a decimal is rounded`);
    rounds(scale, rounding);
    return change(this, 'decimal', {op: 'quantize', expr: this.declared, scale, rounding}, `round(${scale})`);
  }

  equals(other: Operand<K>): Expr<'boolean'> { return pair(this, 'equals', 'equal', other, 'boolean'); }
  lessThan(other: Operand<K>): Expr<'boolean'> { return pair(this, 'lessThan', 'less', other, 'boolean'); }
  /** Less than or equal to `other`. */
  atMost(other: Operand<K>): Expr<'boolean'> { return pair(this, 'atMost', 'less_equal', other, 'boolean'); }
  moreThan(other: Operand<K>): Expr<'boolean'> { return pair(this, 'moreThan', 'less', other, 'boolean', true); }
  /** More than or equal to `other`. */
  atLeast(other: Operand<K>): Expr<'boolean'> { return pair(this, 'atLeast', 'less_equal', other, 'boolean', true); }
  and(this: Expr<'boolean'>, other: Expr<'boolean'>): Expr<'boolean'> { return both(this, 'and', other); }
  or(this: Expr<'boolean'>, other: Expr<'boolean'>): Expr<'boolean'> { return both(this, 'or', other); }
  not(this: Expr<'boolean'>): Expr<'boolean'> {
    return change(condition(this, 'not()'), 'boolean', {op: 'not', expr: this.declared}, 'not()');
  }
  /** Whether this value equals one of `values`, such as `line.code.isIn(['A', 'B'])`. */
  isIn(values: readonly Operand<K>[]): Expr<'boolean'> {
    if (!Array.isArray(values) || !values.length) throw new TypeError(`${this}.isIn() takes a list of at least one value`);
    // In halves, because a document may nest only so deep.
    const anyOf = (matches: Condition[]): Condition => {
      const half = matches.length >> 1;
      return half ? both(anyOf(matches.slice(0, half)), 'or', anyOf(matches.slice(half))) : matches[0]!;
    };
    const listed = values.map(value => operand(this, value)), found = anyOf(listed.map(value => this.equals(value as Operand<K>)));
    return new Expr('boolean', found.declared, `${this.text}.isIn([${listed.map(value => value.text).join(', ')}])`, found.scope, found.uses);
  }
  /** Whether the value is missing. */
  isNull(): Expr<'boolean'> { return change(this, 'boolean', {op: 'is_null', expr: this.declared}, 'isNull()'); }

  /** The text without the spaces, tabs and line ends at either end. */
  trim(this: Expr<K & 'text'>): Expr<'text'> { return onText(this, 'trim()', {op: 'trim'}); }
  /** The text in capital letters. */
  upper(this: Expr<K & 'text'>): Expr<'text'> { return onText(this, 'upper()', {op: 'upper'}); }
  /** The text in small letters. */
  lower(this: Expr<K & 'text'>): Expr<'text'> { return onText(this, 'lower()', {op: 'lower'}); }
  /**
   * The characters from `start` up to but not including `end`. Both count from 0, or back from
   * the end of the text when negative, so `.slice(0, 3)` is the first three characters and
   * `.slice(-4)` the last four. A character such as an emoji, which JavaScript counts as two, is one.
   */
  slice(this: Expr<K & 'text'>, start: number, end?: number): Expr<'text'> {
    whole('start', start);
    if (end !== undefined) whole('end', end);
    return onText(this, end === undefined ? `slice(${start})` : `slice(${start}, ${end})`, {op: 'slice', start, end: end ?? null});
  }
  /**
   * One of the parts between separators, such as `.part('-', 0)` for the first. Parts count from 0,
   * or back from the last when negative. A text without that part gives null.
   */
  part(this: Expr<K & 'text'>, separator: string, index: number): Expr<'text'> {
    plain('separator', separator);
    whole('index', index);
    return onText(this, `part(${JSON.stringify(separator)}, ${index})`, {op: 'part', separator, index});
  }
  /** The text with every `old` in it replaced by `by`. Neither is a pattern. */
  replace(this: Expr<K & 'text'>, old: string, by: string): Expr<'text'> {
    plain('old', old);
    plain('by', by, true);
    return onText(this, `replace(${JSON.stringify(old)}, ${JSON.stringify(by)})`, {op: 'replace', old, new: by});
  }
  /** The text made `length` characters long by putting `fill` before it: `.padStart(6, '0')` makes `42` into `000042`. A longer text is unchanged. */
  padStart(this: Expr<K & 'text'>, length: number, fill: string): Expr<'text'> { return pad(this, 'padStart', length, fill, 'start'); }
  /** The text made `length` characters long by putting `fill` after it. */
  padEnd(this: Expr<K & 'text'>, length: number, fill: string): Expr<'text'> { return pad(this, 'padEnd', length, fill, 'end'); }

  /** The date `days` later, or earlier when negative. `days` can be a value of each row, such as a customer's payment terms. */
  addDays(this: Expr<K & 'date'>, days: Operand<'integer'>): Expr<'date'> { return moved(this, 'addDays', 'add_days', 'days', days); }
  /**
   * The same day of the month `months` later, or earlier when negative. A month too short to have
   * that day gives its last day, so a month after 31 January is 28 or 29 February.
   */
  addMonths(this: Expr<K & 'date'>, months: Operand<'integer'>): Expr<'date'> { return moved(this, 'addMonths', 'add_months', 'months', months); }
  /** How many days this date is after `earlier`. Negative when it is before. */
  daysSince(this: Expr<K & 'date'>, earlier: Operand<K & 'date'>): Expr<'integer'> {
    if (this.kind !== 'date') throw new TypeError(`cannot write ${this}.daysSince(): ${this} is ${this.kind as Kind}, not a date`);
    const days = pair(this, 'daysSince', 'days_between', earlier, 'integer');
    return new Expr('integer', {op: 'days_between', start: days.declared.right, end: days.declared.left}, days.text, days.scope, days.uses);
  }

  toText(): Expr<'text'> { return cast(this, 'text', 'toText()'); }
  toInteger(): Expr<'integer'> { return cast(this, 'integer', 'toInteger()'); }
  toDecimal(): Expr<'decimal'> { return cast(this, 'decimal', 'toDecimal()'); }
  toDate(): Expr<'date'> { return cast(this, 'date', 'toDate()'); }
  toBoolean(): Expr<'boolean'> { return cast(this, 'boolean', 'toBoolean()'); }

  /** Add this value up over detail rows, or over the rows of a group. */
  sum(this: Expr<K & Numeric>, options: Where = {}): Expr<K> {
    if (!isNumeric(this.kind)) throw new TypeError(`${this} is ${this.kind as Kind}, not a number to sum`);
    return total('sum', this as AnyExpr, this.scope, options) as Expr<K>;
  }
  /** The smallest value over detail rows, or over the rows of a group. */
  min(options: Where = {}): Expr<K> { return total('min', this, this.scope, options) as Expr<K>; }
  /** The largest value over detail rows, or over the rows of a group. */
  max(options: Where = {}): Expr<K> { return total('max', this, this.scope, options) as Expr<K>; }
  /**
   * How many different values there are over detail rows, or over the rows of a group. A null
   * is not counted. Decimals that differ only in trailing zeros, such as 10.5 and 10.50, are one value.
   */
  countDistinct(options: Where = {}): Expr<'integer'> {
    return total('count_distinct', this, this.scope, options) as Expr<'integer'>;
  }
  /**
   * The mean over detail rows, or over the rows of a group, with `scale` decimal places. It is the
   * sum divided by the count of values that are not null, and the recipe holds it that way. Rows
   * without a value are left out, and with none it is null.
   */
  average(this: Expr<K & Numeric>, options: Average): Expr<'decimal'> {
    if (!isNumeric(this.kind)) throw new TypeError(`${this} is ${this.kind as Kind}, not a number to average`);
    const {scale, rounding, where} = options ?? {};
    const counted = count(this as AnyExpr, {where});
    const sum = (this as Expr<Numeric>).sum({where}) as Expr<Numeric>;
    const mean = sum.divide(this.kind === 'decimal' ? counted.toDecimal() : counted, {scale, rounding, onZero: 'null'});
    return new Expr('decimal', mean.declared, `${this}.average({scale: ${scale}})`, mean.scope, mean.uses);
  }
  /**
   * The one value every row of a group shares. The run fails if they differ.
   * Use it for a value read through a lookup, which is context and not added up.
   */
  single(): Expr<K> {
    if (this.scope?.through) throw new TypeError(`${this}.single() works on the rows of a group; use min() or max() over detail rows`);
    return total('min', this, this.scope, {}, true) as Expr<K>;
  }

  toString(): string { return this.text.length <= 80 ? this.text : `${this.text.slice(0, 77)}...`; }
  /** @internal */ [inspect](): string { return this.text; }
  /** @internal */ [Symbol.toPrimitive](hint: string): string {
    if (hint === 'string') return this.toString();
    throw new TypeError(`${this} has no value until the recipe runs; calculate with its methods, such as .plus(), .divide(), .negate() and .moreThan()`);
  }
}
export type {Expr};

const roundings: readonly Rounding[] = ['half_even', 'toward_zero', 'ceiling', 'away_from_zero'];
/** Refuses a number of decimal places or a rounding the format does not have. */
function rounds(scale: unknown, rounding: Rounding): void {
  if (!Number.isInteger(scale) || (scale as number) < 0 || (scale as number) > 38)
    throw new TypeError(`scale is a whole number of decimal places from 0 to 38, not ${scale}`);
  if (!roundings.includes(rounding)) throw new TypeError(`there is no rounding ${rounding}; it is one of ${roundings.join(', ')}`);
}
function whole(name: string, value: unknown): void {
  if (!Number.isSafeInteger(value)) throw new TypeError(`${name} is a whole number, not ${value}`);
}
/** Refuses anything but text written into the recipe. */
function plain(name: string, value: unknown, empty = false): void {
  if (typeof value !== 'string') throw new TypeError(`${name} is text written in the recipe, such as '-', not ${value}`);
  if (!value && !empty) throw new TypeError(`${name} needs at least one character`);
}
function onText(of: AnyExpr, call: string, declared: Json): Expr<'text'> {
  if (of.kind !== 'text') throw new TypeError(`cannot write ${of}.${call}: ${of} is ${of.kind}, not text; convert it with .toText()`);
  return change(of, 'text', {...declared, expr: of.declared}, call);
}
function moved(of: AnyExpr, method: string, op: string, name: string, count: unknown): Expr<'date'> {
  if (of.kind !== 'date') throw new TypeError(`cannot write ${of}.${method}(): ${of} is ${of.kind}, not a date; convert text with .toDate()`);
  if (!(count instanceof Expr) && typeof count !== 'bigint') whole(name, count);
  const by: AnyExpr = count instanceof Expr ? count : literal('integer', count as number | bigint);
  if (by.kind !== 'integer') throw new TypeError(`${name} is a whole number, and ${by} is ${by.kind}; convert it with .toInteger()`);
  return new Expr('date', {op, expr: of.declared, [name]: by.declared}, `${of.text}.${method}(${by.text})`, sameRows(of, by), [...of.uses, ...by.uses]);
}
function pad(of: AnyExpr, method: string, length: number, fill: string, side: 'start' | 'end'): Expr<'text'> {
  if (!Number.isInteger(length) || length < 1 || length > 1000)
    throw new TypeError(`length is a whole number of characters from 1 to 1000, not ${length}`);
  plain('fill', fill);
  if ([...fill].length !== 1) throw new TypeError(`fill is one character, not ${JSON.stringify(fill)}`);
  return onText(of, `${method}(${length}, ${JSON.stringify(fill)})`, {op: 'pad', length, fill, side});
}
const isNumeric = (kind: Kind) => kind === 'decimal' || kind === 'integer';

/** The exact value of `value` as a `kind`, or an error that says how to write one. */
function literal<K extends Kind>(kind: K, value: Constant<K>, beside?: AnyExpr): Expr<K> {
  const whole = typeof value === 'bigint' || (typeof value === 'number' && Number.isSafeInteger(value));
  const right = kind === 'text' ? typeof value === 'string'
    : kind === 'boolean' ? typeof value === 'boolean'
    : kind === 'integer' ? whole
    : kind === 'decimal' ? whole || (typeof value === 'string' && /^[+-]?\d+(\.\d+)?$/.test(value))
    : typeof value === 'string' && /^\d{4}-\d\d-\d\d$/.test(value);
  if (!right) {
    const shown = typeof value === 'string' ? JSON.stringify(value) : String(value);
    if (value === null || value === undefined)
      throw new TypeError(`${shown} is not a ${kind}${beside ? `; use ${beside}.isNull() to ask whether a value is missing` : ''}`);
    if (typeof value === 'number' && kind === 'decimal')
      throw new TypeError(`the number ${shown} is not exact; write it as text, such as '${shown}'`);
    throw new TypeError(`${beside ? `${beside} is ${kind}, and ` : ''}${shown} is not ${
      {text: 'text', boolean: 'true or false', integer: 'a whole number', decimal: "a decimal, such as '1.10'", date: "a date, such as '2026-01-31'"}[kind]}`);
  }
  return new Expr(kind, {op: 'literal', value: {kind: format[kind], value: kind === 'boolean' ? value : String(value)}},
    isNumeric(kind) || kind === 'boolean' ? String(value) : JSON.stringify(value));
}

/**
 * A constant as a value, for where no other value gives its type: `constant('decimal', '1.50')`
 * as a column, or `constant('decimal', 100).minus(share)`.
 */
export function constant<K extends Kind>(kind: K, value: Constant<K>): Expr<K> { return literal(kind, value); }

/** A constant that stands alone. Its JavaScript type gives its type, so a decimal needs `constant()`. */
type Alone = string | boolean | number | bigint;
type KindOf<V> = V extends Expr<infer K> ? K : V extends string ? 'text' : V extends boolean ? 'boolean' : 'integer';
const alone = (value: AnyExpr | Alone, what: string): AnyExpr => {
  if (value instanceof Expr) return value;
  if (typeof value === 'object' && value !== null && 'nullable' in value)
    throw new TypeError(`${what} is a field of a record; read it from rows, which source() and lookup() return`);
  return literal(typeof value === 'string' ? 'text' : typeof value === 'boolean' ? 'boolean' : 'integer', value);
};

function change<K extends Kind>(of: AnyExpr, kind: K, declared: Json, call: string): Expr<K> {
  return new Expr(kind, declared, `${of.text}.${call}`, of.scope, of.uses);
}
function cast<K extends Kind>(of: AnyExpr, kind: K, call: string): Expr<K> {
  return change(of, kind, {op: 'cast', expr: of.declared, data_type: {kind: format[kind]}}, call);
}
const operand = (beside: AnyExpr, other: unknown): AnyExpr =>
  other instanceof Expr ? other : literal(beside.kind as Kind, other as Constant, beside);
function pair<R extends Kind>(left: AnyExpr, method: string, op: string, other: unknown, result: R, swap = false): Expr<R> {
  const right = operand(left, other), text = `${left.text}.${method}(${right.text})`;
  if (right.kind !== left.kind)
    throw new TypeError(`cannot write ${text}: ${left} is ${left.kind}, but ${right} is ${right.kind}${
      isNumeric(left.kind) && isNumeric(right.kind) ? '; convert the integer with .toDecimal()' : ''}`);
  const [a, b] = swap ? [right, left] : [left, right];
  return new Expr(result, {op, left: a.declared, right: b.declared}, text, sameRows(left, right), [...left.uses, ...right.uses]);
}
function numeric(value: AnyExpr, method: string): Numeric {
  if (!isNumeric(value.kind)) throw new TypeError(`cannot write ${value}.${method}: ${value} is ${value.kind}, not a number`);
  return value.kind as Numeric;
}
function number(left: AnyExpr, method: string, op: string, other: unknown): AnyExpr {
  if (!isNumeric(left.kind)) throw new TypeError(`cannot write ${left}.${method}(): ${left} is ${left.kind}, not a number${
    left.kind === 'date' ? '; use .addDays(), .addMonths() or .daysSince()' : ''}`);
  return pair(left, method, op, other, left.kind as Kind);
}
function condition(value: unknown, where: string): Condition {
  if (!(value instanceof Expr) || value.kind !== 'boolean')
    throw new TypeError(`${where} takes a condition such as line.quantity.moreThan(1), and ${value} is not one`);
  return value;
}
const both = (left: Condition, op: 'and' | 'or', right: Condition) =>
  pair(condition(left, `${op}()`), op, op, condition(right, `${op}()`), 'boolean');

/** The rows that all of `values` belong to. */
function sameRows(...values: AnyExpr[]): Scope | undefined {
  let first: {value: AnyExpr; scope: Scope} | undefined;
  for (const value of values) {
    const {scope} = value;
    if (!scope) continue;
    if (!first || isGroupOf(scope, first.scope)) first = {value, scope}; // a group's filter may read its keys beside its totals
    else if (!sameScope(scope, first.scope) && !isGroupOf(first.scope, scope)) {
      const many = sameScope(first.scope.parent, scope) ? first.value : sameScope(scope.parent, first.scope) ? value : undefined;
      const sources = [first.scope, scope].every(one => !isOutput(one.of) && !one.through);
      throw new TypeError(`cannot combine ${first.value} and ${value}: one is a value of each ${first.scope.name} row, the other of each ${
        scope.name} row${many ? `; total ${many} first, such as ${many}.sum()`
        : sources ? `; match them with .lookup(), and read ${value} from the rows it returns` : ''}`);
    }
  }
  return first?.scope;
}

type TotalFunction = 'sum' | 'min' | 'max' | 'count_records' | 'count_non_null' | 'count_distinct';
function total(fn: TotalFunction, value: AnyExpr | undefined, scope: Scope | undefined, {where}: Where, context = false): AnyExpr {
  if (!scope?.parent)
    throw new TypeError(`${value} has one value per row, so there is nothing to total; total details() rows, or a column of another output`);
  const counts = fn === 'count_records' || fn === 'count_non_null';
  const method = context ? 'single' : fn === 'count_distinct' ? 'countDistinct' : fn;
  const text = counts ? `count(${value ?? scope.name})` : `${value}.${method}()`;
  if (where !== undefined && condition(where, 'where').scope && !sameScope(where.scope, scope))
    throw new TypeError(`where reads ${where}, which is not a value of each ${scope.name} row`);
  const uses = [...(value?.uses ?? []), ...(where?.uses ?? [])], reads = value?.declared;
  let declared: Json;
  if (!scope.through) {
    if (value && !fn.startsWith('count') && !context && owner(value.declared, scope.of as Finished) === 'lookup')
      throw new TypeError(`${value} comes from a lookup, so rows repeat it; read the one value they share with .single(), or total it in an output of the rows it comes from`);
    declared = {op: 'total', function: fn, value: reads, where: where?.declared, context};
  } else {
    for (const part of [value, where]) if (part?.uses.length)
      throw new TypeError(`a total over detail rows reads their own fields, and ${part} reads a lookup or another total; make an output with oneRowPer the ${scope.through.target.id} source, then total its column`);
    declared = stated({op: 'aggregate', relationship: scope.through.id, function: fn, filter: where?.declared,
      ...(reads?.op === 'field' ? {field: reads.field} : {expr: reads})});
    uses.push(scope.through);
  }
  return new Expr(fn.startsWith('count') ? 'integer' : value!.kind, declared, text, scope.parent, uses);
}

/** What belongs to the row as soon as one of its parts does. */
const ownedByOne = ['multiply', 'add_days', 'add_months', 'days_between'];

/**
 * Whether each row has a value of its own, "row", or repeats one from a "lookup". The
 * engine applies the same rule: a looked-up rate is repeated, but a quantity times that
 * rate, or divided by it, belongs to the row. So do the days between a row's date and a looked-up one. `lines` is the output whose columns `declared` reads, if any.
 */
function owner(declared: Json, lines: Finished | undefined): 'row' | 'lookup' | undefined {
  if (declared.op === 'field') {
    if (declared.source !== lines?.id) return declared.path.length ? 'lookup' : 'row';
    const column = lines!.columns.get(declared.field);
    if (!column) throw new TypeError("a row's status is read by where and filter, not totalled; count rows with count(lines, {where: status(lines).equals('matched')})");
    return owner(column.declared, lines!.summarises);
  }
  if (declared.op === 'total' && declared.context) return 'lookup';
  if (['aggregate', 'total', 'allocate'].includes(declared.op)) return 'row';
  if (declared.op === 'divide') return owner(declared.left, lines) ?? owner(declared.right, lines);
  const parts = Object.entries(declared).filter(([key]) => key !== 'condition').flatMap(([, part]) => list(part));
  const owners = new Set(parts.filter(part => part?.op).map(part => owner(part, lines)));
  if (owners.has('lookup') && !(ownedByOne.includes(declared.op) && owners.has('row'))) return 'lookup';
  return owners.has('row') ? 'row' : undefined;
}

/**
 * How many rows there are, or how many have a value. Pass `details()` rows or another
 * output to count its rows. Pass one of their values to count the rows where it is not null.
 */
export function count(what: AnyRows | AnyOutput | Expr<Kind>, options: Where = {}): Expr<'integer'> {
  if (what instanceof Expr) return total('count_non_null', what, what.scope, options) as Expr<'integer'>;
  const at = (what as Partial<AnyRows | AnyOutput> | undefined)?.[inner];
  if (!at || ('path' in at && (at.path.length || !at.scope.through)))
    throw new TypeError('count() takes details() rows, another output, or a value of either');
  return total('count_records', undefined, at.scope, options) as Expr<'integer'>;
}

/** The first of the values that is not null. */
export function coalesce<K extends Kind>(value: Expr<K>, ...others: Operand<K>[]): Expr<K> {
  const values = [value, ...others.map(other => operand(value, other))];
  oneKind('coalesce()', values);
  return new Expr(value.kind, {op: 'coalesce', values: values.map(v => v.declared)}, `coalesce(${values.map(v => v.text).join(', ')})`,
    sameRows(...values), values.flatMap(v => v.uses));
}

/**
 * Text values one after another, with `separator` between them: `joinText([line.region, line.code], '-')`
 * gives `EU-104`. It is null when any of the values is, so give one that may be missing as `coalesce(value, '')`.
 */
export function joinText(values: readonly Operand<'text'>[], separator = ''): Expr<'text'> {
  if (!Array.isArray(values) || !values.length) throw new TypeError('joinText() takes a list of at least one value');
  plain('separator', separator, true);
  const listed = values.map(value => value instanceof Expr ? value as AnyExpr : literal('text', value));
  for (const value of listed)
    if (value.kind !== 'text') throw new TypeError(`joinText() joins text, and ${value} is ${value.kind}; convert it with .toText()`);
  return new Expr('text', {op: 'join_text', values: listed.map(v => v.declared), separator},
    `joinText([${listed.map(v => v.text).join(', ')}]${separator ? `, ${JSON.stringify(separator)}` : ''})`, sameRows(...listed), listed.flatMap(v => v.uses));
}

/** `then` where the condition `when` is true, and `otherwise` everywhere else. */
function choose<K extends Kind>(when: Expr<'boolean'>, then: Expr<K>, otherwise: Operand<K>): Expr<K>;
function choose<K extends Kind>(when: Expr<'boolean'>, then: Constant<K>, otherwise: Expr<K>): Expr<K>;
function choose<T extends Alone>(when: Expr<'boolean'>, then: T, otherwise: NoInfer<T> extends string ? string : NoInfer<T> extends boolean ? boolean : number | bigint): Expr<KindOf<T>>;
function choose(when: Expr<'boolean'>, then: AnyExpr | Alone, otherwise: AnyExpr | Alone): AnyExpr {
  condition(when, 'case()');
  const like = then instanceof Expr ? then : otherwise instanceof Expr ? otherwise : alone(then, 'then');
  const a = operand(like, then), b = operand(like, otherwise);
  oneKind('case()', [a, b]);
  return new Expr(like.kind, {op: 'case', condition: when.declared, then: a.declared, otherwise: b.declared},
    `case(${when.text}, ${a.text}, ${b.text})`, sameRows(when, a, b), [...when.uses, ...a.uses, ...b.uses]);
}
export {choose as case};

function oneKind(what: string, values: AnyExpr[]): void {
  for (const value of values)
    if (value.kind !== values[0]!.kind)
      throw new TypeError(`${what} needs values of one type: ${values[0]} is ${values[0]!.kind}, but ${value} is ${value.kind}`);
}

/**
 * Whether a row resolved: "matched", "unmatched", "ambiguous" or "duplicate".
 *
 * `status(lines)` is the status of each row of the output `lines`, for use in `where`.
 * `status()` is the status of the row being written, for use in an output's `filter`
 * and in the columns of a summary.
 * A grouped row is "unresolved" when any of its rows did not resolve.
 */
export function status(rows?: AnyOutput): Expr<'text'> {
  if (rows === undefined) return new Expr('text', {op: 'status'}, 'status()');
  const of = outputOf(rows, 'status()');
  return new Expr('text', ref(of.id, '_status'), `status(${of.id})`, of.scope);
}

/**
 * This population row's share of `quantity`, in proportion to `by`. `quantity` is read
 * through a lookup, and the rows that find the same record share it. The result is a
 * column by itself.
 */
export function allocate(quantity: Expr<'decimal'>, {by, scale, residual, among, nullWeight, unallocated}: {
  by: Expr<'decimal'> | Expr<'integer'>;
  scale: number;
  /** "largest_remainder" makes the shares add up exactly. "report" rounds each share and reports what is left. */
  residual: 'largest_remainder' | 'report';
  /** Picks the rows that take a share. */
  among?: Expr<'boolean'>;
  /** Counts a missing weight as zero instead of failing. */
  nullWeight?: 'zero';
  /** Reports a quantity nobody can take instead of failing. */
  unallocated?: 'report';
}): Expr<'decimal'> {
  if (quantity.declared.op !== 'field' || quantity.declared.path.length !== 1)
    throw new TypeError(`allocate() shares out a field read through one lookup, and ${quantity} is not one`);
  if (!(by instanceof Expr) || !isNumeric(by.kind)) throw new TypeError(`by takes a number to share by, and ${by} is not one`);
  if (among !== undefined) condition(among, 'among');
  const via = quantity.uses.at(-1)!, parts: AnyExpr[] = [quantity, by, ...(among ? [among] : [])];
  return new Expr('decimal', {op: 'allocate', quantity: {source: via.target.id, field: quantity.declared.field},
    partition: via.target.record.grain, via: via.id, weight: by.declared, scale, residual,
    recipient_filter: among?.declared, null_weight: nullWeight, unallocated},
  `allocate(${quantity})`, sameRows(...parts), parts.flatMap(part => part.uses));
}

// ---------------------------------------------------------------- records

/** A field declared in a `record()`. */
export interface Field<K extends Kind = Kind> {readonly kind: K; readonly path?: string; readonly nullable: boolean; readonly month: boolean}
export interface FieldOptions {
  /** The column or JSON pointer it is stored under, when that differs from its name. */
  path?: string;
  /** Allows missing values. */
  nullable?: boolean;
}
export type Fields = {[name: string]: Field};
const field = <K extends Kind>(kind: K, {path, nullable = false}: FieldOptions, month = false): Field<K> =>
  ({kind, ...(path !== undefined && {path}), nullable, month});
/** A text field. */
export const text = (options: FieldOptions = {}): Field<'text'> => field('text', options);
/** An exact decimal field. */
export const decimal = (options: FieldOptions = {}): Field<'decimal'> => field('decimal', options);
/** A whole-number field. */
export const integer = (options: FieldOptions = {}): Field<'integer'> => field('integer', options);
/** A true or false field. */
export const boolean = (options: FieldOptions = {}): Field<'boolean'> => field('boolean', options);
/** A calendar date field. */
export const date = (options: FieldOptions = {}): Field<'date'> => field('date', options);
/** The month of a `population` row, written `YYYY-MM`. */
export const month = (): Field<'text'> => field('text', {}, true);

type Names<F> = (keyof F & string) | readonly (keyof F & string)[];
/** Rows use these names themselves. */
type Reserved = {lookup?: never; details?: never};
/** What one row of a dataset holds. */
export interface RecordType<F extends Fields> {
  readonly fields: F; readonly identity: string[]; readonly grain: string[];
  /** The same record with more fields. */
  with<G extends Fields>(more: G & Reserved): RecordType<F & G>;
}
/**
 * What one row of a dataset holds.
 *
 * `identity` names the fields that identify one record. `grain` names the fields that say
 * what a record stands for, when those differ.
 */
export function record<F extends Fields>(fields: F & Reserved, {identity, grain = identity}: {identity: Names<F>; grain?: Names<F>}): RecordType<F> {
  for (const name of ['lookup', 'details'])
    if (Object.hasOwn(fields, name)) throw new TypeError(`rows use the name ${name} themselves; rename the field and give the original as path`);
  const type: RecordType<F> = {
    fields, identity: list<string>(identity), grain: list<string>(grain),
    with: more => record({...fields, ...more}, {identity, grain}) as RecordType<any>,
  };
  knownFields([...type.identity, ...type.grain], type, 'the record');
  return type;
}

/** Rows of any record. */
export interface AnyRows {readonly [inner]: Place}
/** The values each field of T must equal. */
export type Matching<T extends Fields> = {[N in keyof T]?: Expr<T[N]['kind']>};
/**
 * Pairs of a target's key and the value it must equal, where the target's side may be
 * calculated too: `[[prices.code.trim(), line.code.trim()]]`. A key may be a field's name.
 */
export type MatchingPairs<T extends Fields> = readonly (
  {[K in Kind]: readonly [target: Expr<K>, value: Expr<K>]}[Kind]
  | {[N in keyof T]: readonly [target: N, value: Expr<T[N]['kind']>]}[keyof T])[];
interface Match<T extends Fields> {
  /** Maps each target field to the value it must equal, or lists pairs where the target's side is calculated too. */
  on?: Matching<T> | MatchingPairs<T>;
  /** More conditions, such as `validOn`. */
  when?: When | readonly When[];
  /** What to call the relationship. It is `<from>_<to>` unless you name it, as two lookups of one target need. */
  name?: string;
}
/** Rows of a record: their fields as values, and the rows they relate to. */
export type Row<F extends Fields> = {readonly [N in keyof F]: Expr<F[N]['kind']>} & AnyRows & {
  /**
   * The one `target` row that matches this row. When no row matches, or several disagree,
   * the values read from it are null and the row's status says why; `strict` fails the run
   * instead. `oneToOne` also refuses to share a target row.
   */
  lookup<T extends Fields>(target: Row<T>, how: Match<T> & {oneToOne?: boolean; strict?: boolean}): Row<T>;
  /**
   * Every `target` row that belongs to this row. There are many for each row, so total
   * their values, such as `refund.amount.sum()`, or `count()` them. `complete` declares that
   * the data leaves nothing out, so a population row without any has a sum of zero instead of null.
   */
  details<T extends Fields>(target: Row<T>, how: Match<T> & {complete?: boolean}): Row<T>;
};
/** The rows of a record, for annotating a function: `line: RowOf<typeof InvoiceLine>`. */
export type RowOf<R> = R extends RecordType<infer F> ? Row<F> : never;

function rows(source: Source, path: Relationship[], scope: Scope): any {
  const place: Place = {source, path, scope}, at = path.at(-1)?.id ?? source.id;
  const made: Json = {};
  for (const [name, {kind}] of Object.entries<Field>(source.record.fields))
    made[name] = new Expr(kind, ref(source.id, name, path.map(step => step.id)), `${at}.${name}`, scope, path);
  made.lookup = (target: AnyRows, how: Match<any> & {oneToOne?: boolean; strict?: boolean}) => {
    const step = relate(place, target, how, how.oneToOne ? 'one_to_one' : 'many_to_one');
    return rows(step.target, [...path, step], scope);
  };
  made.details = (target: AnyRows, how: Match<any> & {complete?: boolean}) => {
    if (path.length) throw new TypeError(`${at} is a looked-up row; take details() of the rows the output is about`);
    if (how.complete && !source.recipients)
      throw new TypeError('complete applies to the rows of a population; use coalesce(total, 0) to read a missing sum as zero');
    const step = relate(place, target, how, 'one_to_many');
    return rows(step.target, [], {name: step.target.id, of: step.target, through: step, parent: scope});
  };
  Object.defineProperties(made, {
    [inner]: {value: place},
    [inspect]: {value: () => `<rows of ${at}: ${Object.keys(source.record.fields).join(', ')}>`},
  });
  return guarded(made, name => `${at} has no field "${name}"${suggest(name, Object.keys(source.record.fields))}`);
}

function placeOf(rows: AnyRows, what: string): Place {
  if (rows && typeof rows === 'object' && 'identity' in rows && 'fields' in rows && !(inner in rows))
    throw new TypeError(`${what} takes rows, not a record; pass what source() returned for it`);
  const place = rows && (rows as Partial<AnyRows>)[inner];
  if (!place || !('path' in place)) throw new TypeError(`${what} takes rows that source() returned`);
  return place;
}
const isSourceRows = ({path, scope}: Place) => !path.length && !scope.through;

function pairOf(pair: unknown): [unknown, unknown] {
  if (!Array.isArray(pair) || pair.length !== 2)
    throw new TypeError(`on as a list holds pairs, such as [[prices.code.trim(), line.code.trim()]], and ${pair} is not a pair`);
  return [pair[0], pair[1]];
}
/** `value` as a key of the rows at `place`: `field` or `lookup.field`, or how it is calculated. */
function keyOf(place: Place, value: AnyExpr, what: string): string | Json {
  if (!(value instanceof Expr)) throw new TypeError(`${what}: rows match on fields, and ${value} is not one`);
  const here = place.path.map(step => step.id), rows = `${place.path.at(-1)?.id ?? place.scope.name} rows`;
  /** `declared` with its lookups followed from these rows. */
  const read = (declared: any): any => {
    if (Array.isArray(declared)) return declared.map(read);
    if (typeof declared !== 'object' || declared === null) return declared;
    if (['aggregate', 'total', 'allocate', 'status'].includes(declared.op))
      throw new TypeError(`${what}: a key is calculated from one row's fields, and ${value} reads more than those`);
    if (declared.op === 'field') {
      if (here.some((step, i) => declared.path[i] !== step)) throw new TypeError(`${what}: ${value} is not a value of ${rows}`);
      return {...declared, path: declared.path.slice(here.length)};
    }
    return Object.fromEntries(Object.entries(declared).map(([key, part]) => [key, read(part)]));
  };
  const declared = read(value.declared);
  if (!value.scope) throw new TypeError(`${what}: rows match on fields, and ${value} reads none`);
  if (!sameScope(value.scope, place.scope)) throw new TypeError(`${what}: ${value} is not a value of ${rows}`);
  return declared.op === 'field' ? [...declared.path, declared.field].join('.') : declared;
}

function relate(ours: Place, target: AnyRows, {on = {}, when = [], name, strict, complete = false}:
  Match<any> & {strict?: boolean; complete?: boolean}, cardinality: string): Relationship {
  const theirs = placeOf(target, cardinality === 'one_to_many' ? 'details()' : 'lookup()'), {id, record: type} = theirs.source;
  if (!isSourceRows(theirs)) throw new TypeError(`${theirs.path.at(-1)?.id ?? id} are already related rows; pass what source() returned`);
  const conditions = list<When>(when);
  const matches = (Array.isArray(on) ? on.map(pairOf) : Object.entries(on)) as [string | AnyExpr, AnyExpr][];
  if (!matches.length && !conditions.length) throw new TypeError(`on must say which ${id} fields match`);
  const uses: Relationship[] = [], keys: (string | Json)[] = [], searched: (string | Json)[] = [];
  for (const [given, value] of matches) {
    if (!(given instanceof Expr)) knownFields([given], type, id);
    const what = `on.${given}`, field = given instanceof Expr ? given : (target as Json)[given] as AnyExpr;
    searched.push(keyOf(theirs, field, what));
    keys.push(keyOf(ours, value, what));
    if (value.kind !== field.kind) throw new TypeError(`${field} is ${field.kind}, but ${value} is ${value.kind}`);
    uses.push(...value.uses);
  }
  const declared = stated({id: name ?? `${ours.source.id}_${id}`, from: ours.source.id, to: id,
    from_keys: keys, to_keys: searched, cardinality, strict});
  // Two range conditions may be all that matches, and the format still wants both key lists.
  declared.from_keys = keys; declared.to_keys = searched;
  for (const condition of conditions) {
    const {name: what, key: slot, build, mine, theirs: searched} = condition[inner];
    const own = keyOf(ours, mine, what);
    if (typeof own !== 'string') throw new TypeError(`${what}: ${mine} is calculated, and this condition reads a field`);
    uses.push(...mine.uses);
    for (const value of searched)
      if (!(value instanceof Expr) || !sameScope(value.scope, theirs.scope) || value.declared.op !== 'field' || value.declared.path.length)
        throw new TypeError(`${what}: ${value} must be a field of ${id} itself, the rows being searched`);
    const part = build(own, ...searched.map(value => value.declared.field));
    if (slot === 'range_keys') (declared.range_keys ??= []).push(part);
    else if (slot in declared) throw new TypeError(`${declared.id} has ${what} twice`);
    else declared[slot] = part;
  }
  // Lookups this row itself was reached through belong to the rows, not to the keys.
  return {id: declared.id, declared, origin: ours.source, target: theirs.source, complete,
    uses: uses.filter(use => !ours.path.some(step => sameStep(step, use)))};
}

/** A condition besides equality on which rows match: see `validOn`, `inRange` and `inMonth`. */
export interface When {
  readonly [inner]: {
    name: string; key: 'validity' | 'range_keys' | 'period'; mine: AnyExpr; theirs: AnyExpr[];
    /** The format's declaration, from the names of `mine` and `theirs`. */
    build: (...fields: string[]) => Json;
  };
}
/**
 * Match rows in effect on `date`: `validFrom <= date < validTo`. A row whose `validTo` is
 * null is still in effect.
 */
export const validOn = (date: Expr<'date'>, validFrom: Expr<'date'>, validTo: Expr<'date'>): When => ({[inner]: {
  name: 'validOn()', key: 'validity', mine: date, theirs: [validFrom, validTo],
  build: (date, valid_from, valid_to) => ({date, valid_from, valid_to})}});
/**
 * Match rows whose band holds `value`: `lower <= value < upper`, unless `bounds` says which
 * ends count. A null bound is open.
 */
export const inRange = <K extends Numeric>(value: Expr<K>, lower: Expr<NoInfer<K>>, upper: Expr<NoInfer<K>>, bounds: RangeBounds = 'half_open'): When => ({[inner]: {
  name: 'inRange()', key: 'range_keys', mine: value, theirs: [lower, upper],
  build: (value, lower, upper) => ({value, lower, upper, bounds})}});
/** Match rows whose `date` falls in a population row's `month`. */
export const inMonth = (date: Expr<'date'>, month: Expr<'text'>): When => ({[inner]: {
  name: 'inMonth()', key: 'period', mine: month, theirs: [date],
  build: (key, date) => ({key, date, calendar: 'month'})}});

// ---------------------------------------------------------------- sources

/** Maps fields to the column or JSON pointer each is read from. */
export type Places<F> = {[N in keyof F]?: string};
/** Where a source's fields are stored, when not under their own names. */
export interface Layout<F extends Fields> {
  /** Points at the array of rows in a JSON document: `''` when the document is one. Leave it out for NDJSON. */
  array?: string;
  /** Fields read from the JSON document around the array. */
  header?: Places<F>;
  /** Fields stored under another name. */
  fields?: Places<F>;
  /** Arrays inside arrays, from the outermost in, each with the fields read at that level. */
  nested?: readonly (readonly [path: string, fields: Places<F>])[];
  /** Checks on business keys. Rows that share a key are kept and marked "duplicate". */
  unique?: {[check: string]: Names<F>};
}
/**
 * A named input, as rows of `record`. Files are bound to the name when the recipe runs. A
 * field is read from the column, or the JSON key, that has its name unless the layout
 * places it elsewhere.
 */
export function source<F extends Fields>(id: string, record: RecordType<F>, {array, header = {}, fields, nested = [], unique = {}}: Layout<F> = {}): Row<F> {
  if (!record?.identity) throw new TypeError('source() takes a record(), then where its fields are stored');
  const placed: {[name: string]: string | undefined} = Object.assign({}, header, fields, ...nested.map(([, level]) => level));
  knownFields(Object.keys(placed), record, 'the record');
  if (nested.length) {
    if (array !== undefined) throw new TypeError('give array or nested, not both; nested starts with the outermost array');
    array = nested[0]![0];
  }
  const own = array === undefined ? '' : '/';
  const checks = Object.entries(unique).map(([check, keys]) => ({id: check, keys: list<string>(keys as string)}));
  for (const {keys} of checks) knownFields(keys, record, 'the record');
  return sourceRows({id, record, declared: stated({id, identity: record.identity, grain: record.grain, unique: checks, projection: stated({
    array, each: nested.slice(1).map(([path], outer) => ({path, inherit: Object.keys(nested[outer]![1])})),
    fields: Object.fromEntries(Object.entries<Field>(record.fields).map(([name, {kind, path, nullable}]) => [name, stated({
      path: placed[name] ?? path ?? own + name, data_type: {kind: format[kind]}, nullable, header: Object.hasOwn(header, name)})])),
  })})});
}
const sourceRows = (made: Source) => rows(made, [], {name: made.id, of: made});

/**
 * One row for every `each` row in every month, whether or not anything happened in it.
 * `record` is the `each` record with a `month()` field: `Customer.with({month: month()})`.
 */
export function population<F extends Fields>(id: string, record: RecordType<F>, {each, months, where}: {
  each: AnyRows;
  /** Listed as `YYYY-MM`, or a field of a source that holds them. */
  months: string | readonly string[] | Expr<'text'>;
  /** Picks the `each` rows that take part. */
  where?: Expr<'boolean'>;
}): Row<F> {
  const recipients = placeOf(each, 'each');
  if (!isSourceRows(recipients) || recipients.source.recipients) throw new TypeError('each: pass what source() returned');
  const all = Object.entries<Field>(record.fields), periods = all.filter(([, field]) => field.month);
  const kinds = (fields: [string, Field][]) => JSON.stringify(fields.map(([name, {kind}]) => [name, kind]).sort());
  if (periods.length !== 1 || kinds(all.filter(([, field]) => !field.month)) !== kinds(Object.entries(recipients.source.record.fields)))
    throw new TypeError(`the record must hold the fields of ${recipients.source.id} and one month(), as in Customer.with({month: month()})`);
  if (where !== undefined) {
    if (condition(where, 'where').scope && !sameScope(where.scope, recipients.scope))
      throw new TypeError(`where reads ${where}, which is not a value of each ${recipients.scope.name} row`);
    if (where.uses.length) throw new TypeError(`where is decided before any lookup, and ${where} reads one`);
  }
  let periodSource: Source | undefined, period: Json = {values: list<string>(months as string)};
  if (months instanceof Expr) {
    const {declared, scope} = months;
    if (declared.op !== 'field' || declared.path.length || !scope || isOutput(scope.of))
      throw new TypeError(`months is ${months}; pass a field of a source, or a list such as ['2026-01']`);
    periodSource = scope.of;
    period = {from: {source: periodSource.id, field: declared.field}};
  }
  return sourceRows({id, record, recipients: recipients.source, ...(periodSource && {periods: periodSource}),
    declared: stated({id, recipients: recipients.source.id, period: {field: periods[0]![0], calendar: 'month', ...period}, filter: where?.declared})});
}

// ---------------------------------------------------------------- outputs

/** Any finished table. */
export interface AnyOutput {readonly [inner]: Finished}
export type Columns = {[name: string]: Expr<any> | string | boolean | number | bigint};
declare const named: unique symbol;
/** A column of an output. Its name is part of its type, so that a summary by it has the column too. */
export type Column<N extends PropertyKey, K extends Kind> = Expr<K> & {readonly [named]: N};
/** A finished table. Read a column as `lines.billed` to total it in another output. */
export type Output<C extends Columns> = {readonly [N in keyof C]: Column<N, KindOf<C[N]>>} & AnyOutput;
/** The columns of a summary that `oneRowPer` names. */
export type KeyColumns<P> = P extends readonly (infer E)[] ? ColumnsOf<E> : ColumnsOf<P>;
type ColumnsOf<E> = {readonly [N in E extends Column<infer N, Kind> ? N : never]: Extract<E, {readonly [named]: N}>};

function outputOf(table: AnyOutput, what: string): Finished {
  const finished = table && (table as Partial<AnyOutput>)[inner];
  if (!finished || !isOutput(finished as never)) throw new TypeError(`${what} takes what output() returned`);
  return finished;
}

/**
 * A table of results.
 *
 * `oneRowPer` says what a row stands for: the rows of a source, a population or `details()`,
 * or the distinct values of columns of an earlier output. With columns, the output is a
 * summary: those columns come first, and each of `columns` is a total or is calculated
 * from totals, such as `lines.billed.sum().minus(lines.expected.sum())`. With `[]`, the
 * summary has one row for everything.
 */
export function output<C extends Columns, P extends AnyRows | Expr<any> | readonly Expr<any>[]>(id: string, {
  oneRowPer, columns, eligible, filter, include = [],
}: {
  oneRowPer: P;
  columns: C;
  /** Picks the source rows that take part, before any lookup. */
  eligible?: Expr<'boolean'>;
  /** Picks the finished rows to keep. It changes no total and no share. */
  filter?: Expr<'boolean'>;
  /** Related rows that no column reads, so that the run still matches them and records them as evidence. */
  include?: AnyRows | readonly AnyRows[];
}): Output<C> & KeyColumns<P> {
  const values = new Map(Object.entries(columns).map(([name, value]) => [name, alone(value, name)]));
  if (eligible !== undefined) condition(eligible, 'eligible');
  if (filter !== undefined) condition(filter, 'filter');
  const keys = list<unknown>(oneRowPer), related = list<AnyRows>(include);
  if (!keys.every(key => key instanceof Expr))
    return finish(rowOutput(id, placeOf(oneRowPer as AnyRows, 'oneRowPer'), values, eligible, filter, related));
  if (eligible || related.length) throw new TypeError('a summary takes its rows from an earlier output; give eligible and include there');
  return finish(summary(id, keys as AnyExpr[], values, filter));
}

function finish(made: Omit<Finished, 'scope'>): any {
  const finished = made as Finished;
  finished.scope = {name: made.id, of: finished, parent: {name: `group of ${made.id}`, of: finished}};
  const table: Json = {}, names = [...made.columns.keys()];
  for (const [name, {kind}] of made.columns) table[name] = new Expr(kind, ref(made.id, name), `${made.id}.${name}`, finished.scope);
  Object.defineProperties(table, {
    [inner]: {value: finished},
    [inspect]: {value: () => `<output ${made.id}: ${names.join(', ')}>`},
  });
  return guarded(table, name => `output ${made.id} has no column "${name}"${suggest(name, names)}`);
}

/** `declared` with every operation that `change` answers for replaced by its answer. */
function replace(declared: any, change: (operation: Json) => Json | undefined): any {
  if (Array.isArray(declared)) return declared.map(item => replace(item, change));
  if (declared === null || typeof declared !== 'object' || !('op' in declared)) return declared;
  return change(declared) ?? Object.fromEntries(Object.entries(declared).map(([key, part]) => [key, replace(part, change)]));
}

function belongs(value: AnyExpr, scope: Scope, what: string): void {
  if (!value.scope || sameScope(value.scope, scope)) return;
  if (sameScope(value.scope.parent, scope))
    throw new TypeError(`${what}: there are many ${value} for each ${scope.name} row; total them with .sum(), .min() or .max()`);
  throw new TypeError(`${what}: ${value} is a value of each ${value.scope.name} row, and this output has one row per ${scope.name} row${
    sameScope(value.scope, scope.parent) ? `; make one row per ${scope.name} source row and lookup() ${value.scope.name}` : ''}`);
}

/**
 * One table of the rows of earlier outputs: the first output's rows, then the next's.
 *
 * Use it when sources of different layouts, such as nested JSON and a flat CSV file,
 * each have an output with the same columns, and one summary should read them all:
 *
 * ```ts
 * const lines = stack('lines', [aLines, bLines]);
 * const byCarrier = output('by_carrier', {oneRowPer: lines.carrier, columns: {charge: lines.charge.sum()}});
 * ```
 *
 * Every output has the same columns with the same types, and one row for each record of a
 * source or population: a summary, a detail output or another stack cannot be one of
 * them. No row is merged or dropped, so two rows with the
 * same keys both stay, and each names the record it came from. A value that one of them
 * repeats from a coarser record is not added up in the stack.
 */
export function stack<O extends AnyOutput>(id: string, outputs: readonly [O, AnyOutput, ...AnyOutput[]]): O {
  if (!Array.isArray(outputs) || outputs.length < 2)
    throw new TypeError(`stack takes a list of two or more outputs, such as stack('${id}', [aLines, bLines])`);
  const [first, ...rest] = outputs.map(table => outputOf(table, 'stack()'));
  const names = [...first!.columns.keys()];
  rest.forEach((part, at) => {
    if (part === first || rest.slice(0, at).includes(part)) throw new TypeError(`stack ${id}: ${part.id} is listed twice`);
    const theirs = [...part.columns.keys()];
    const different = [...new Set([...names, ...theirs])].filter(name => !names.includes(name) || !theirs.includes(name)).sort();
    if (different.length)
      throw new TypeError(`stack ${id}: ${first!.id} and ${part.id} must have the same columns; only one of them has ${different.join(', ')}`);
  });
  const read = (name: string): AnyExpr =>
    new Expr(first!.columns.get(name)!.kind, ref(first!.id, name), `${first!.id}.${name}`, first!.scope);
  return finish({id, anchor: first!.anchor, uses: [first!, ...rest].flatMap(part => part.uses), summarises: first, stacked: rest,
    columns: new Map(names.map(name => [name, read(name)])),
    declared: {...stated({id, anchor: first!.id, stack: rest.map(part => part.id)}),
      columns: names.map(name => ({name, expr: ref(first!.id, name)}))}});
}

function rowOutput(id: string, {source: anchor, path, scope}: Place, columns: Map<string, AnyExpr>, eligible: Condition | undefined,
  filter: Condition | undefined, include: AnyRows[]): Omit<Finished, 'scope'> {
  if (path.length) throw new TypeError(`oneRowPer is ${path.at(-1)!.id}, a looked-up row; pass the rows it was looked up from`);
  if (eligible && anchor.recipients) throw new TypeError('a population picks its own rows; give the condition as population({where})');
  if (eligible?.uses.length) throw new TypeError(`eligible is decided before any lookup, and ${eligible} reads one; use filter`);
  const uses = scope.through ? [scope.through] : [];
  const shares: {name: string; declared: string}[] = []; // an allocated value exists only as a finished column
  const declare = (value: AnyExpr | undefined, what: string): Json | undefined => {
    if (!value) return undefined;
    belongs(value, scope, what);
    uses.push(...value.uses);
    return replace(value.declared, operation => {
      if (operation.op === 'status') {
        if (what !== 'filter') throw new TypeError(`${what}: status() describes the finished row, so only filter can read it`);
        return ref(id, '_status');
      }
      if (operation.op !== 'allocate') return undefined;
      const share = what === 'filter' && shares.find(({declared}) => declared === JSON.stringify(operation));
      if (!share) throw new TypeError(`${what}: an allocation is a column by itself; nothing but the output's filter can read it`);
      return ref(id, share.name);
    });
  };
  const plain: Json[] = [], allocations: Json[] = [];
  for (const [name, value] of columns) {
    if (value.declared.op !== 'allocate') { plain.push({name, expr: declare(value, name)}); continue; }
    belongs(value, scope, name);
    uses.push(...value.uses);
    shares.push({name, declared: JSON.stringify(value.declared)});
    const {op, ...allocation} = value.declared;
    allocations.push(stated({name, ...allocation}));
  }
  const eligibility = declare(eligible, 'eligible'), kept = declare(filter, 'filter');
  for (const related of include) {
    const {path, scope: theirs} = placeOf(related, 'include');
    if (theirs.through && sameScope(theirs.parent, scope)) uses.push(theirs.through);
    else if (path.length && sameScope(theirs, scope)) uses.push(...path);
    else throw new TypeError(`include: ${path.at(-1)?.id ?? theirs.name} were not reached from ${scope.name}`);
  }
  relationshipsOf(uses);
  const complete = [...new Set(uses.filter(step => step.complete && step.origin === anchor).map(step => step.id))].sort();
  const declared = stated({id, anchor: anchor.id, eligibility, filter: kept, detail: !!scope.through, complete, allocations});
  return {id, columns, declared: {...declared, columns: plain}, anchor, uses};
}

/** A readable name for a total that is not a column, such as "sum(billed)". */
function totalName({function: fn, value, where, context}: Json): string {
  const name = context ? 'single' : fn === 'count_records' || fn === 'count_non_null' ? 'count' : fn;
  return `${name}(${value ? value.op === 'field' ? value.field : 'value' : ''}${where ? ' where' : ''})`;
}

function unused(name: string, taken: Set<string>): string {
  let found = name;
  for (let n = 2; taken.has(found); n++) found = `${name} ${n}`;
  taken.add(found);
  return found;
}

function summary(id: string, keys: AnyExpr[], columns: Map<string, AnyExpr>, filter: Condition | undefined): Omit<Finished, 'scope'> {
  // Without keys, the totals say which output this is a summary of.
  const first = keys.length ? keys[0] : [...columns.values(), filter].find(value => value?.scope);
  if (!first) throw new TypeError(`${id} totals nothing; give it a column such as count(lines), where lines is an earlier output`);
  const lines = first.scope?.of;
  if (!lines || !isOutput(lines) || keys.some(key => !sameScope(key.scope, lines.scope) || !lines.columns.has(key.declared.field)))
    throw new TypeError('oneRowPer takes the rows of a source, population or details(), or columns of one earlier output, such as [lines.supplier]');
  // A summary of every row of a source reads the source itself. Any other reads the finished rows.
  const fromSource = !lines.summarises && !lines.anchor.recipients && !lines.declared.detail && !lines.declared.filter;
  const names = keys.map(key => key.declared.field as string), group = lines.scope.parent!;
  for (const name of names) if (columns.has(name)) throw new TypeError(`${name} is already a column, from oneRowPer`);
  const lineValue = (value?: Json) => replace(value, operation =>
    operation.op === 'field' && operation.source === lines.id && (fromSource || operation.field === '_status') ? ref(id, operation.field) : undefined);
  const aggregates: Json[] = [], taken = new Set([...names, ...columns.keys()]);
  const known = new Map<string, string>(); // each total, and the measure that holds it
  const measure = (declared: Json, name: string, hidden = false): string => {
    const {function: fn, value, where, context} = declared;
    aggregates.push(stated({name, function: fn, expr: value ? lineValue(value) : names.length ? ref(id, names[0]!) : literal('integer', 1).declared, filter: lineValue(where), context, hidden}));
    known.set(JSON.stringify(declared), name);
    return name;
  };
  /** `value` read from the finished group row. A total that is not a column becomes a hidden measure. */
  const groupValue = (value: AnyExpr, what: string): Json => {
    if (value.scope && !sameScope(value.scope, lines.scope) && !sameScope(value.scope, group))
      throw new TypeError(`${what}: ${value} is not read from ${lines.id}`);
    return replace(value.declared, operation => {
      if (operation.op === 'status') return ref(id, '_status');
      if (operation.op === 'total')
        return ref(id, known.get(JSON.stringify(operation)) ?? measure(operation, unused(totalName(operation), taken), true));
      if (operation.op !== 'field') return undefined;
      if (operation.source === lines.id && names.includes(operation.field)) return ref(id, operation.field);
      throw new TypeError(`${what}: ${value} has many values for each row; total it, such as with .sum(), or read a column named in oneRowPer`);
    });
  };
  const isTotal = (value: AnyExpr) => value.declared.op === 'total' && sameScope(value.scope, group);
  for (const [name, value] of columns) if (isTotal(value)) measure(value.declared, name);
  const computed = [...columns].filter(([, value]) => !isTotal(value)).map(([name, value]) => ({name, expr: groupValue(value, name)}));
  const kept = filter && groupValue(filter, 'filter');
  if (!aggregates.length) throw new TypeError(`${id} totals nothing; give it a column such as count(${lines.id})`);
  return {id, anchor: lines.anchor, uses: lines.uses, summarises: lines,
    columns: new Map([...names.map((name, at) => [name, keys[at]!] as const), ...columns]),
    declared: {
      ...stated({id, anchor: fromSource ? lines.declared.anchor : lines.id, filter: kept, group_by: names, aggregates, computed,
        eligibility: fromSource && lines.declared.eligibility}),
      // Every line column is kept, so that a row resolves here exactly when it does in the earlier output.
      columns: fromSource ? lines.declared.columns : keys.map(key => ({name: key.declared.field, expr: key.declared})),
    }};
}

// ---------------------------------------------------------------- recipes

/** `uses` and the lookups their own keys are read through, by id. */
function relationshipsOf(uses: Relationship[]): Map<string, Relationship> {
  const found = new Map<string, Relationship>();
  const follow = (step: Relationship): void => {
    const known = found.get(step.id);
    if (known && !sameStep(known, step))
      throw new TypeError(`two different relationships are called "${step.id}"; give one of them another name with name`);
    if (known) return;
    found.set(step.id, step);
    step.uses.forEach(follow);
  };
  uses.forEach(follow);
  return found;
}

/** The outputs whose rows the engine reads for this one, which the recipe then has to hold. */
const readBy = ({summarises: lines, declared, stacked = []}: Finished): Finished[] =>
  [...(lines && declared.anchor === lines.id ? [lines] : []), ...stacked];

/** `outputs` as given, except that one that reads another comes after it. */
function inOrder(name: string, outputs: Finished[]): Finished[] {
  const waiting: Finished[] = [], ordered: Finished[] = [];
  let missing: [Finished, Finished] | undefined;
  /** Put each output that `table` reads, and the recipe does not give, before it. */
  const held = (table: Finished): void => {
    for (const read of readBy(table)) {
      if (outputs.includes(read) || waiting.includes(read)) continue;
      if (outputs.some(({id}) => id === read.id)) throw new TypeError(`${table.id} summarises another output called "${read.id}" than this recipe has`);
      missing ??= [table, read];
      waiting.splice(waiting.indexOf(table), 0, read);
      held(read);
    }
  };
  for (const table of outputs) {
    waiting.push(table);
    held(table);
  }
  while (waiting.length) {
    // Each output reads ones that were made before it, so there is always one to take.
    const ready = waiting.findIndex(table => !readBy(table).some(read => waiting.includes(read)));
    ordered.push(...waiting.splice(ready, 1));
  }
  if (missing)
    throw new TypeError(`${missing[0].id} summarises the rows of ${missing[1].id}, which the recipe does not make; write recipe('${name}', [${ordered.map(({id}) => id).join(', ')}])`);
  return ordered;
}

/**
 * A validated recipe that produces `outputs`. One that reads another output's rows is made
 * after it. Sources, relationships and required
 * capabilities are collected from what the outputs use.
 */
export function recipe(name: string, outputs: AnyOutput | readonly AnyOutput[], {annotations}: {
  /** Notes that do not change the recipe's hash. */
  annotations?: {[name: string]: unknown};
} = {}): Recipe {
  const tables = inOrder(name, list<AnyOutput>(outputs).map(table => outputOf(table, 'recipe()')));
  const relationships = [...relationshipsOf(tables.flatMap(table => table.uses)).values()];
  const sources = new Map<string, Source>();
  const add = (source?: Source): void => {
    if (!source) return;
    if ((sources.get(source.id) ?? source) !== source) throw new TypeError(`two different sources are called "${source.id}"`);
    sources.set(source.id, source);
    add(source.recipients); add(source.periods);
  };
  for (const {anchor} of tables) add(anchor);
  for (const {origin, target} of relationships) { add(origin); add(target); }
  const all = [...sources.values()], populations = all.filter(source => source.recipients);
  return new Recipe({
    format_version: '0.1', name, sources: all.filter(source => !source.recipients).map(source => source.declared),
    outputs: tables.map(table => table.declared), relationships: relationships.map(step => step.declared),
    ...stated({populations: populations.map(source => source.declared), annotations, required_capabilities: [
      ...(populations.length ? ['population'] : []), ...(tables.some(table => table.declared.allocations) ? ['allocation'] : [])]}),
  } as RecipeDocument);
}
