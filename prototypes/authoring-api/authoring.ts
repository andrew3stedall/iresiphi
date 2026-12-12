/**
 * PROTOTYPE, throwaway: the TypeScript half of authoring.py. Same names, same
 * shape; methods stand in for the operators TypeScript cannot overload.
 */
type Kind = 'string' | 'decimal' | 'int64' | 'date' | 'boolean';
type Json = { [key: string]: any };

// ---------------------------------------------------------------- values

/** What may sit beside a value of kind K: another value, or an exact constant. */
type Constant<K extends Kind> = K extends 'boolean' ? boolean : K extends 'decimal' | 'int64' ? number | string : string;
type Operand<K extends Kind> = Expr<K> | Constant<K>;
type Numeric = 'decimal' | 'int64';
/** The detail relationship or the output a value has one value per row of. */
type Many = string | object | undefined;

/** A value computed for each row. Its kind is in its type, so editors catch mistakes. */
export class Expr<K extends Kind> {
  readonly kind: K;
  /** @internal */ readonly declared: Json;
  /** @internal */ readonly many: Many;
  constructor(kind: K, declared: Json, many?: Many) { this.kind = kind; this.declared = declared; this.many = many; }

  plus(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return this.pair('add', other, this.kind as K); }
  minus(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return this.pair('subtract', other, this.kind as K); }
  times(this: Expr<K & Numeric>, other: Operand<K & Numeric>): Expr<K> { return this.pair('multiply', other, this.kind as K); }
  round(this: Expr<K & Numeric>, scale: number, rounding = 'half_even'): Expr<'decimal'> {
    return new Expr('decimal', { op: 'quantize', expr: this.declared, scale, rounding }, this.many);
  }

  equals(other: Operand<K>): Expr<'boolean'> { return this.pair('equal', other, 'boolean'); }
  lessThan(other: Operand<K>): Expr<'boolean'> { return this.pair('less', other, 'boolean'); }
  atMost(other: Operand<K>): Expr<'boolean'> { return this.pair('less_equal', other, 'boolean'); }
  moreThan(other: Operand<K>): Expr<'boolean'> { return this.operand(other).lessThan(this); }
  atLeast(other: Operand<K>): Expr<'boolean'> { return this.operand(other).atMost(this); }
  and(this: Expr<'boolean'>, other: Expr<'boolean'>): Expr<'boolean'> { return this.pair('and', other, 'boolean'); }
  or(this: Expr<'boolean'>, other: Expr<'boolean'>): Expr<'boolean'> { return this.pair('or', other, 'boolean'); }
  not(this: Expr<'boolean'>): Expr<'boolean'> { return new Expr('boolean', { op: 'not', expr: this.declared }, this.many); }
  isNull(): Expr<'boolean'> { return new Expr('boolean', { op: 'is_null', expr: this.declared }, this.many); }

  // Totals, over the detail rows or output rows this value belongs to.
  sum(this: Expr<K & Numeric>, options: { where?: Expr<'boolean'> } = {}): Expr<K> { return this.total('sum', options) as Expr<K>; }
  min(options: { where?: Expr<'boolean'> } = {}): Expr<K> { return this.total('min', options); }
  max(options: { where?: Expr<'boolean'> } = {}): Expr<K> { return this.total('max', options); }
  /** The one value every row of the group shares. The run fails if they differ. */
  single(): Expr<K> { return this.total('min', {}, true); }

  /** @internal */ operand(other: Operand<K>): Expr<K> {
    if (other instanceof Expr) return other;
    if (typeof other === 'number' && !Number.isSafeInteger(other))
      throw new TypeError(`${other} is not exact; write it as a string, such as "${other}"`);
    return new Expr(this.kind, { op: 'literal', value: { kind: this.kind, value: typeof other === 'boolean' ? other : String(other) } });
  }
  private pair<R extends Kind>(op: string, other: Operand<any>, result: R): Expr<R> {
    const right = (this as Expr<any>).operand(other);
    return new Expr(result, { op, left: this.declared, right: right.declared }, this.many ?? right.many);
  }
  private total(fn: string, { where }: { where?: Expr<'boolean'> }, context = false): Expr<K> {
    if (!this.many) throw new TypeError('one value per row leaves nothing to total; total a field of details() rows, or a column of another output');
    return total(this.many, this.kind, fn, this, where, context);
  }
}

function total<K extends Kind>(of: Many, kind: K, fn: string, value?: Expr<Kind>, where?: Expr<'boolean'>, context = false): Expr<K> {
  return new Expr(kind, { op: 'total', of, function: fn, value: value?.declared, where: where?.declared, context });
}

/** The first value that is not null. */
export function coalesce<K extends Kind>(value: Expr<K>, ...others: Operand<K>[]): Expr<K> {
  return new Expr(value.kind, { op: 'coalesce', values: [value, ...others.map(o => value.operand(o))].map(v => v.declared) }, value.many);
}

/** How many rows there are: details of this row, or rows of another output. */
export function count(rows: object, { where }: { where?: Expr<'boolean'> } = {}): Expr<'int64'> {
  const many = outputs.has(rows) ? rows : origin.get(rows)?.details;
  if (!many) throw new TypeError('count() takes details() rows or another output');
  return total(many, 'int64', 'count_records', undefined, where);
}

/** Whether each row of an output resolved: "matched", "unmatched", "ambiguous" or "duplicate". */
export function status(rows: object): Expr<'string'> {
  return new Expr('string', ref(outputs.get(rows)!.declared.id, '_status'), rows);
}

/** This row's share of `quantity`, in proportion to `by`. `residual` "largest_remainder" makes
 *  the shares add up exactly. `among` limits who shares. */
export function allocate(quantity: Expr<'decimal'>, { by, scale, residual, among, nullWeight, unallocated }: {
  by: Expr<Numeric> | Expr<'decimal'> | Expr<'int64'>; scale: number; residual: 'largest_remainder' | 'report';
  among?: Expr<'boolean'>; nullWeight?: 'zero'; unallocated?: 'report';
}): Expr<'decimal'> {
  return new Expr('decimal', { op: 'allocate', quantity: quantity.declared, weight: by.declared, scale, residual,
    recipient_filter: among?.declared, null_weight: nullWeight, unallocated });
}

const ref = (source: string, field: string, path: string[] = []): Json => ({ op: 'field', source, field, path });
/** Rebuild an expression, letting `change` replace any operation inside it. */
function rewrite(value: any, change: (d: Json) => Json | undefined): any {
  if (Array.isArray(value)) return value.map(v => rewrite(v, change));
  if (value === null || typeof value !== 'object' || !('op' in value)) return value;
  return change(value) ?? Object.fromEntries(Object.entries(value).map(([k, v]) => [k, rewrite(v, change)]));
}
const defined = (d: Json): Json => Object.fromEntries(Object.entries(d).filter(([, v]) => v !== undefined));

// ---------------------------------------------------------------- records and sources

type Options = { path?: string; nullable?: boolean };
interface Field<K extends Kind> { kind: K; options: Options; month?: boolean }
type Fields = { [name: string]: Field<Kind> };
const field = <K extends Kind>(kind: K) => (options: Options = {}): Field<K> => ({ kind, options });
export const text = field('string'), decimal = field('decimal'), integer = field('int64'), boolean = field('boolean'), date = field('date');
/** The period of a population row, written YYYY-MM. */
export const month = (): Field<'string'> => ({ kind: 'string', options: {}, month: true });

type Reserved = { lookup?: never; details?: never };
interface RecordType<F extends Fields> {
  fields: F; identity: string[];
  /** The same record with more fields. */
  with<G extends Fields>(more: G & Reserved): RecordType<F & G>;
}
/** What one row of a dataset holds. */
export function record<F extends Fields>(
  fields: F & Reserved, { identity }: { identity: (keyof F & string) | (keyof F & string)[] },
): RecordType<F> {
  const made = (all: any): RecordType<any> => ({
    fields: all, identity: typeof identity === 'string' ? [identity] : identity, with: more => made({ ...all, ...more }) });
  return made(fields);
}

type Matching<F extends Fields> = { [N in keyof F]?: Expr<F[N]['kind']> };
/** A condition besides equality on which a lookup or detail row matches. */
interface When { key: string; declared: any; theirs: Json[] }
/** One row: its fields as values, and the rows it relates to. */
export type Row<F extends Fields> = { readonly [N in keyof F]: Expr<F[N]['kind']> } & {
  /** The one `target` row that matches this row, or nulls when none does.
   *  `on` maps each target field to the value it must equal. */
  lookup<T extends Fields>(target: Row<T>, how: { on: Matching<T>; when?: When; name?: string; oneToOne?: boolean; strict?: boolean }): Row<T>;
  /** Every `target` row that belongs to this row. Total its fields, or count() it.
   *  `complete` says the data leaves nothing out, so no rows means a sum of zero. */
  details<T extends Fields>(target: Row<T>, how: { on: Matching<T>; when?: When; name?: string; complete?: boolean }): Row<T>;
};
/** The row type of a record, for annotating functions. */
export type RowOf<R> = R extends RecordType<infer F> ? Row<F> : never;

interface Source {
  id: string; type: RecordType<any>; declared: Json; recipients?: Source;
  relationships: Map<string, { target: Source; declared: Json }>; complete: Set<string>;
}
const origin = new WeakMap<object, { source: Source; path: string[]; details?: string }>();

function row<F extends Fields>(source: Source, path: string[] = [], details?: string): Row<F> {
  const values: { [name: string]: unknown } = {};
  for (const [name, { kind }] of Object.entries<Field<Kind>>(source.type.fields))
    values[name] = new Expr(kind, ref(source.id, name, path), details);
  type How = { on: { [name: string]: Expr<Kind> }; when?: When; name?: string; oneToOne?: boolean; strict?: boolean; complete?: boolean };
  const relate = (target: object, cardinality: string, { on, when, name, strict }: How) => {
    const to = origin.get(target)!.source, id = name ?? `${source.id}_${to.id}`;
    for (const d of when?.theirs ?? []) if (d.path.length || d.source !== to.id)
      throw new TypeError(`${[...d.path, d.field].join('.')} must be a field of ${to.id} itself, the rows being searched`);
    // The format writes a key read through a lookup as "lookup.field".
    const keys = Object.values(on).map(({ declared: d }) => [...d.path.slice(path.length), d.field].join('.'));
    const declared = { id, from: source.id, to: to.id, from_keys: keys, to_keys: Object.keys(on), cardinality,
      ...(strict && { strict }), ...(when && { [when.key]: when.declared }) };
    const known = source.relationships.get(id);
    if (known && JSON.stringify(known.declared) !== JSON.stringify(declared))
      throw new TypeError(`${source.id} already has a different relationship "${id}"; pass name`);
    source.relationships.set(id, { target: to, declared });
    return { to, id };
  };
  values.lookup = (target: object, how: How) => {
    const { to, id } = relate(target, how.oneToOne ? 'one_to_one' : 'many_to_one', how);
    return row(to, [...path, id], details);
  };
  values.details = (target: object, how: How) => {
    const { to, id } = relate(target, 'one_to_many', how);
    if (how.complete) source.complete.add(id);
    return row(to, [], id);
  };
  origin.set(values, { source, path, details });
  return values as Row<F>;
}

type Places<F> = { [N in keyof F]?: string };
/** A named input. For JSON, `array` points at the rows, `header` at values beside them, and
 *  `fields` renames. `nested` lists arrays inside arrays, outermost first, each with the fields
 *  read at that level. A field left out is read from the column or JSON key of its own name. */
export function source<F extends Fields>(id: string, type: RecordType<F>, layout: {
  array?: string; header?: Places<F>; fields?: Places<F>; nested?: [path: string, fields: Places<F>][];
} = {}): Row<F> {
  const { header = {} as Places<F>, nested } = layout;
  const placed: Json = Object.assign({}, header, layout.fields, ...(nested ?? []).map(([, level]) => level));
  const array = nested ? nested[0]![0] : layout.array, own = array === undefined ? '' : '/';
  const fields = Object.fromEntries(Object.entries<Field<Kind>>(type.fields).map(([name, { kind, options }]) => [name, {
    path: placed[name] ?? options.path ?? own + name, data_type: { kind },
    ...(options.nullable && { nullable: true }), ...(name in header && { header: true }),
  }]));
  const each = nested?.slice(1).map(([path], outer) => ({ path, inherit: Object.keys(nested[outer]![1]) }));
  const declared = { id, identity: type.identity, grain: type.identity, projection: defined({ fields, array, each }) };
  return row({ id, type, declared, relationships: new Map(), complete: new Set() });
}

/** One row for every `each` row in every month, whether or not anything happened. */
export function population<F extends Fields>(id: string, type: RecordType<F>, { each, months, where }: {
  each: object; months: string[] | Expr<'string'>; where?: Expr<'boolean'>;
}): Row<F> {
  const recipients = origin.get(each)!.source;
  const name = Object.keys(type.fields).find(n => type.fields[n]!.month)!;
  const period = { field: name, calendar: 'month',
    ...(months instanceof Expr ? { from: { source: months.declared.source, field: months.declared.field } } : { values: months }) };
  const declared = defined({ id, recipients: recipients.id, period, filter: where?.declared });
  return row({ id, type, declared, recipients, relationships: new Map(), complete: new Set() });
}

/** Rows in effect on `date`: validFrom <= date < validTo. A null end stays in effect. */
export const validOn = (date: Expr<'date'>, validFrom: Expr<'date'>, validTo: Expr<'date'>): When => ({
  key: 'validity', theirs: [validFrom.declared, validTo.declared],
  declared: { date: date.declared.field, valid_from: validFrom.declared.field, valid_to: validTo.declared.field } });
/** Rows whose `date` falls in this row's `month`. */
export const inMonth = (date: Expr<'date'>, month: Expr<'string'>): When => ({
  key: 'period', theirs: [date.declared],
  declared: { key: month.declared.field, date: date.declared.field, calendar: 'month' } });

// ---------------------------------------------------------------- outputs and recipes

type Columns = { [name: string]: Expr<any> };
/** A finished table. Its columns are values another output can total. */
export type Output<C extends Columns> = { readonly [N in keyof C]: C[N] };
const outputs = new WeakMap<object, { anchor: Source; declared: Json }>();

/** A table with one row per source or population row, or per distinct set of another output's columns.
 *  `eligible` decides which source rows take part at all, before any lookup.
 *  `filter` decides which finished rows are kept; it changes no total and no share. */
export function output<C extends Columns>(id: string, { oneRowPer, columns, eligible, filter }: {
  oneRowPer: object | Expr<any>[]; columns: C; eligible?: Expr<'boolean'>; filter?: Expr<'boolean'>;
}): Output<C> {
  const made = Array.isArray(oneRowPer) ? groups(id, oneRowPer, columns, filter)
    : lines(id, origin.get(oneRowPer)!.source, columns, eligible, filter);
  const rows: Json = {};
  for (const [name, { kind }] of Object.entries(columns)) rows[name] = new Expr(kind, ref(id, name), rows);
  outputs.set(rows, made);
  return rows as Output<C>;
}

function lines(id: string, anchor: Source, columns: Columns, eligible?: Expr<'boolean'>, filter?: Expr<'boolean'>) {
  const plain: Json[] = [], allocations: Json[] = [], used = new Set<string>();
  const finished = new Map<Json, string>(); // allocations exist only as a finished column, which the filter can read
  /** Check a value belongs to this row, and write its totals as the format does. */
  const lower = (d: Json | undefined, what: string, many?: Many): Json | undefined => {
    if (many) throw new TypeError(`${what}: many rows per ${anchor.id} row; total it with sum(), min() or max()`);
    return rewrite(d, d => {
      if (finished.has(d)) return ref(id, finished.get(d)!);
      if (d.op === 'allocate') throw new TypeError(`${what}: an allocation is a column by itself; give it one, then use that column`);
      const first = d.op === 'total' ? d.of : d.op === 'field' ? d.path[0] : undefined;
      if (first ? !anchor.relationships.has(first) : d.op === 'field' && d.source !== anchor.id)
        throw new TypeError(`${what}: ${first ?? d.source} does not belong to ${anchor.id}, and this output has one row per ${anchor.id} row`);
      if (d.op !== 'total') return undefined;
      used.add(first);
      if (d.value && (d.value.op !== 'field' || d.value.path.length))
        throw new TypeError(`${what}: a total over detail rows reads one of their own fields, not a calculation`);
      return defined({ op: 'aggregate', relationship: first, function: d.function, field: d.value?.field, filter: d.where });
    });
  };
  for (const [name, { declared: d, many }] of Object.entries(columns)) {
    if (d.op !== 'allocate') { plain.push({ name, expr: lower(d, name, many) }); continue; }
    const via = d.quantity.path.at(-1), { target } = anchor.relationships.get(via)!;
    allocations.push(defined({ name, quantity: { source: target.id, field: d.quantity.field }, partition: target.type.identity, via,
      weight: lower(d.weight, name), recipient_filter: lower(d.recipient_filter, name),
      scale: d.scale, residual: d.residual, null_weight: d.null_weight, unallocated: d.unallocated }));
    finished.set(d, name);
  }
  const some = (list: unknown[]) => list.length ? list : undefined;
  const eligibility = lower(eligible?.declared, 'eligible'), kept = lower(filter?.declared, 'filter');
  return { anchor, declared: defined({ id, anchor: anchor.id, columns: plain, eligibility, filter: kept,
    complete: some([...used].filter(r => anchor.complete.has(r)).sort()), allocations: some(allocations) }) };
}

function groups(id: string, keys: Expr<Kind>[], columns: Columns, filter?: Expr<'boolean'>) {
  const from = outputs.get(keys[0]!.many as object);
  if (!from || keys.some(k => k.many !== keys[0]!.many)) throw new TypeError("oneRowPer takes a source's rows, or columns of one earlier output");
  const of = from.declared;
  if (of.filter || of.group_by) throw new TypeError(`${of.id} is filtered or grouped already; total the output it came from, with where`);
  const names: string[] = keys.map(k => k.declared.field);
  const finished = new Map(Object.entries(columns).map(([name, { declared }]) => [declared, name]));
  // The format keeps line columns and totals in one namespace, though only totals are
  // published. A line column whose name a total takes is kept under a longer one.
  const kept = (name: string) => name in columns ? `${of.id}.${name}` : name;
  /** Read the earlier output's columns as this output's own, as the format does. */
  const lower = (d: Json | undefined) => rewrite(d, d =>
    finished.has(d) ? ref(id, finished.get(d)!) : d.op === 'field' && d.source === of.id ? ref(id, kept(d.field)) : undefined);
  const aggregates = Object.entries(columns).map(([name, { declared: d }]) => {
    if (d.op !== 'total') throw new TypeError(`${name}: a grouped column is one total, such as max(); calculate per row before grouping`);
    return defined({ name, function: d.function, expr: d.value ? lower(d.value) : ref(id, names[0]!),
      filter: lower(d.where), context: d.context || undefined });
  });
  // Every line column is kept, so a line's status here is its status in the earlier output.
  return { anchor: from.anchor, declared: defined({ ...of, id, filter: lower(filter?.declared), group_by: names, aggregates,
    columns: of.columns.map((c: Json) => ({ name: kept(c.name), expr: c.expr })) }) };
}

/** Sources and relationships are collected from what the outputs use. */
export function recipe(name: string, tables: object[]): Json {
  const sources = new Map<string, Json>(), populations = new Map<string, Json>(), relationships = new Map<string, Json>();
  const visit = (from: Source) => {
    if (sources.has(from.id) || populations.has(from.id)) return;
    (from.recipients ? populations : sources).set(from.id, from.declared);
    if (from.recipients) visit(from.recipients);
    for (const [id, { target, declared }] of from.relationships) { relationships.set(id, declared); visit(target); }
  };
  const made = tables.map(t => outputs.get(t)!);
  for (const { anchor } of made) visit(anchor);
  const needs = [...(populations.size ? ['population'] : []), ...(made.some(o => o.declared.allocations) ? ['allocation'] : [])];
  return { format_version: '0.1', name, sources: [...sources.values()], relationships: [...relationships.values()],
    features: [], outputs: made.map(o => o.declared),
    ...(populations.size && { populations: [...populations.values()] }), ...(needs.length && { required_capabilities: needs }) };
}
