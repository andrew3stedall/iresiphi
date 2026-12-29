export type WindowFunction = 'row_number' | 'rank' | 'dense_rank' | 'lag' | 'lead'
  | 'running_sum' | 'running_min' | 'running_max' | 'running_count';
export interface WindowColumn {
  name: string;
  function: WindowFunction;
  partition_by?: readonly string[];
  order_by: readonly {field: string; descending?: boolean}[];
  value?: string;
  offset?: number;
}
export type Calendar = 'month' | 'day' | 'quarter' | 'custom' | {week: {start:
  'monday' | 'tuesday' | 'wednesday' | 'thursday' | 'friday' | 'saturday' | 'sunday'}};
/**
 * The `.iresiphi` recipe document, format 0.1, as src/model.rs reads it. The functions
 * `record`, `source`, `output` and `recipe` write one; these types check one written by hand.
 */
export interface DataType {kind: 'boolean' | 'int64' | 'string' | 'decimal' | 'date' | 'timestamp'}
/** An exact value. Numbers, dates and timestamps are text, so that nothing rounds them. */
export type TaggedValue = {kind: 'null'} | {kind: 'boolean'; value: boolean}
  | {kind: 'int64' | 'string' | 'decimal' | 'date' | 'timestamp'; value: string};
export type Rounding = 'half_even' | 'toward_zero' | 'ceiling' | 'away_from_zero' | 'half_away_from_zero';
export type TruncateUnit = 'year' | 'quarter' | 'month' | 'week' | 'day' | 'hour' | 'minute' | 'second';
export type Expression =
  | {op: 'literal'; value: TaggedValue}
  | {op: 'field'; source: string; field: string; path?: string[]}
  | {op: 'feature'; id: string}
  | {op: 'add' | 'subtract' | 'multiply' | 'equal' | 'less' | 'less_equal' | 'and' | 'or'; left: Expression; right: Expression}
  | {op: 'divide'; left: Expression; right: Expression; scale: number | bigint; rounding?: Rounding; on_zero?: 'error' | 'null'}
  | {op: 'not' | 'is_null'; expr: Expression}
  | {op: 'valid_on'; date: Expression; valid_from: Expression; valid_to: Expression}
  | {op: 'coalesce'; values: Expression[]}
  | {op: 'case'; condition: Expression; then: Expression; otherwise: Expression}
  | {op: 'cast'; expr: Expression; data_type: DataType}
  | {op: 'quantize'; expr: Expression; scale: number | bigint; rounding: Rounding}
  | {op: 'trim' | 'upper' | 'lower'; expr: Expression}
  | {op: 'join_text'; values: Expression[]; separator?: string}
  | {op: 'slice'; expr: Expression; start: number | bigint; end?: number | bigint | null}
  | {op: 'part'; expr: Expression; separator: string; index: number | bigint}
  | {op: 'regex_match'; expr: Expression; pattern: string}
  | {op: 'regex_extract'; expr: Expression; pattern: string; group: number}
  | {op: 'regex_replace'; expr: Expression; pattern: string; replacement: string}
  | {op: 'replace'; expr: Expression; old: string; new: string}
  | {op: 'pad'; expr: Expression; length: number | bigint; fill: string; side: 'start' | 'end'}
  | {op: 'add_days'; expr: Expression; days: Expression}
  | {op: 'add_months'; expr: Expression; months: Expression}
  | {op: 'days_between'; start: Expression; end: Expression}
  | {op: 'to_date'; expr: Expression; timezone: string}
  | {op: 'to_timestamp'; expr: Expression; timezone: string}
  | {op: 'year' | 'quarter' | 'month' | 'week' | 'day' | 'day_of_week' | 'hour'; expr: Expression; timezone?: string}
  | {op: 'truncate'; expr: Expression; unit: TruncateUnit; timezone?: string}
  | {op: 'add_seconds'; expr: Expression; seconds: Expression}
  | {op: 'seconds_between'; start: Expression; end: Expression}
  | {op: 'aggregate'; relationship: string; function: AggregateFunction; order_statistic?: OrderStatistic; field?: string | null; expr?: Expression; filter?: Expression | null};
export type AggregateFunction = 'sum' | 'min' | 'max' | 'count_records' | 'count_non_null' | 'count_distinct' | 'median' | 'percentile';
export interface OrderStatistic {
  fraction?: {kind: 'decimal'; value: string};
  interpolation: 'lower' | 'higher' | 'linear';
  scale: number;
  rounding: Rounding;
}

export interface SourceDeclaration {
  id: string; identity: string[]; grain: string[];
  projection: {
    array?: string | null;
    each?: {path: string; inherit?: string[]}[];
    fields: {[name: string]: {path: string; data_type: DataType; nullable?: boolean; header?: boolean}};
  };
  unique?: {id: string; keys: string[]}[];
}
export type RangeBounds = 'half_open' | 'inclusive' | 'upper_inclusive' | 'exclusive';
export interface RelationshipDeclaration {
  id: string; from: string; to: string;
  /** Each key is the name of a field, or an expression over one record's fields. */
  from_keys: (string | Expression)[]; to_keys: (string | Expression)[];
  cardinality: 'one_to_one' | 'many_to_one' | 'one_to_many';
  validity?: {date: string | Expression; valid_from: string; valid_to: string} | null;
  strict?: boolean;
  period?: {key: string; date: string; calendar: Calendar} | null;
  range_keys?: {value: string | Expression; lower: string; upper: string; bounds?: RangeBounds}[];
}
export interface PopulationDeclaration {
  id: string; recipients: string; filter?: Expression | null;
  period: {field: string; calendar: Calendar; boundaries?: {start: string; end: string}; values?: string[] | null; from?: {source: string; field: string} | null};
}
export interface AllocationDeclaration {
  name: string; quantity: {source: string; field: string}; partition: string[]; via: string;
  weight: Expression; recipient_filter?: Expression | null; scale: number | bigint;
  residual: 'largest_remainder' | 'report';
  null_weight?: 'error' | 'zero' | null; unallocated?: 'error' | 'report' | null;
}
export interface OutputDeclaration {
  id: string; anchor: string; columns: {name: string; expr: Expression}[];
  eligibility?: Expression | null; filter?: Expression | null; detail?: boolean; group_by?: string[];
  detail_relationship?: string;
  column_order?: string[];
  aggregates?: {name: string; function: AggregateFunction; order_statistic?: OrderStatistic; expr: Expression; filter?: Expression | null; context?: boolean; per_line?: boolean; hidden?: boolean}[];
  computed?: {name: string; expr: Expression}[];
  complete?: string[]; allocations?: AllocationDeclaration[];
  /** Earlier outputs whose rows follow the anchor output's rows. */
  stack?: string[];
  windows?: WindowColumn[];
  graduated?: {name: string; quantity: string; relationship: string; lower: string;
    upper: string; rate: string; bounds: RangeBounds; scale: number; rounding: Rounding}[];
}
export interface RecipeDocument {
  format_version: '0.1'; name: string;
  sources: SourceDeclaration[]; outputs: OutputDeclaration[];
  relationships?: RelationshipDeclaration[]; populations?: PopulationDeclaration[];
  features?: {id: string; expr: Expression}[];
  required_capabilities?: string[];
  bundled_definitions?: {[id: string]: {content: unknown; content_hash: string; provenance?: string | null}};
  /** Notes that do not change the recipe's hash. */
  annotations?: {[name: string]: unknown};
}
