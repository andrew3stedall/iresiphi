//! The types of a run's inputs: the recipe document (format 0.1), the bindings
//! that say which file each source is read from, and the policy with its limits.
//! [`Error`], the one diagnostic type everything returns, is here too.
//!
//! The recipe types are the document format. A renamed or added field changes what
//! a saved `.iresiphi` file may say, so an added field is left out of the canonical
//! JSON when it is unused and older recipes keep their hashes.
use crate::names::names;
pub use crate::text::RegexPattern;
use serde::{Deserialize, Serialize};
use smol_str::SmolStr;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Type {
    Boolean,
    Int64,
    String,
    Decimal,
    Date,
    Timestamp,
}
impl Type {
    /// The word this type is written as.
    pub const fn word(&self) -> &'static str {
        match self {
            Type::Boolean => "boolean",
            Type::Int64 => "int64",
            Type::String => "string",
            Type::Decimal => "decimal",
            Type::Date => "date",
            Type::Timestamp => "timestamp",
        }
    }
}
impl<'de> Deserialize<'de> for Type {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Kind {
            Boolean,
            Int64,
            String,
            Decimal,
            Date,
            Timestamp,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawType {
            kind: Kind,
        }
        let raw = RawType::deserialize(deserializer)?;
        Ok(match raw.kind {
            Kind::Boolean => Type::Boolean,
            Kind::Int64 => Type::Int64,
            Kind::String => Type::String,
            Kind::Decimal => Type::Decimal,
            Kind::Date => Type::Date,
            Kind::Timestamp => Type::Timestamp,
        })
    }
}
/// One value of a record. Numbers, dates and timestamps are exact text. A run holds
/// millions of them, and [`SmolStr`] keeps up to 23 bytes of text without memory of its own.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Value {
    Null,
    Boolean { value: bool },
    Int64 { value: SmolStr },
    String { value: SmolStr },
    Decimal { value: SmolStr },
    Date { value: SmolStr },
    Timestamp { value: SmolStr },
}
/// A [`Value`] read where its text stands, so that reading it takes no memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueRef<'a> {
    Null,
    Boolean(bool),
    Int64(&'a str),
    String(&'a str),
    Decimal(&'a str),
    Date(&'a str),
    Timestamp(&'a str),
}
impl ValueRef<'_> {
    pub(crate) fn to_value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Boolean(value) => Value::Boolean { value },
            Self::Int64(text) => Value::Int64 { value: text.into() },
            Self::String(text) => Value::String { value: text.into() },
            Self::Decimal(text) => Value::Decimal { value: text.into() },
            Self::Date(text) => Value::Date { value: text.into() },
            Self::Timestamp(text) => Value::Timestamp { value: text.into() },
        }
    }
}
impl<'a> From<&'a Value> for ValueRef<'a> {
    fn from(value: &'a Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Boolean { value } => Self::Boolean(*value),
            Value::Int64 { value } => Self::Int64(value),
            Value::String { value } => Self::String(value),
            Value::Decimal { value } => Self::Decimal(value),
            Value::Date { value } => Self::Date(value),
            Value::Timestamp { value } => Self::Timestamp(value),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub format_version: String,
    pub name: String,
    pub sources: Vec<Source>,
    #[serde(default)]
    pub relationships: Vec<Relationship>,
    #[serde(default)]
    pub features: Vec<Feature>,
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default)]
    pub bundled_definitions: BTreeMap<String, BundledDefinition>,
    #[serde(default)]
    pub annotations: BTreeMap<String, serde_json::Value>,
    /// Explicit output populations. Omitted when empty, so recipes that declare
    /// none keep their canonical JSON and hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub populations: Vec<Population>,
}
/// Find a declaration by its ID.
impl Recipe {
    pub(crate) fn source(&self, id: &str) -> Option<&Source> {
        self.sources.iter().find(|source| source.id == id)
    }
    pub(crate) fn relationship(&self, id: &str) -> Option<&Relationship> {
        self.relationships
            .iter()
            .find(|relationship| relationship.id == id)
    }
    pub(crate) fn feature(&self, id: &str) -> Option<&Feature> {
        self.features.iter().find(|feature| feature.id == id)
    }
    pub(crate) fn output(&self, id: &str) -> Option<&Output> {
        self.outputs.iter().find(|output| output.id == id)
    }
    pub(crate) fn population(&self, id: &str) -> Option<&Population> {
        self.populations
            .iter()
            .find(|population| population.id == id)
    }
    /// The populations in the order of their IDs. The order they are listed in is not
    /// part of what a recipe means, so whatever goes through them, and may stop at the
    /// first that fails, uses this one.
    pub(crate) fn populations_by_id(&self) -> Vec<&Population> {
        let mut populations: Vec<_> = self.populations.iter().collect();
        populations.sort_by(|a, b| a.id.cmp(&b.id));
        populations
    }
}
/// A declared business-key uniqueness check on a [`Source`]. Every record
/// sharing a non-null key tuple with another record of the same source is
/// flagged per line with status `duplicate`, and each clashing group is recorded
/// once as evidence, without failing the run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UniqueKey {
    pub id: String,
    pub keys: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub projection: Projection,
    pub identity: Vec<String>,
    pub grain: Vec<String>,
    /// Declared business-key uniqueness checks. Omitted when empty so recipes
    /// that declare none keep their canonical JSON and hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unique: Vec<UniqueKey>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Projection {
    #[serde(default)]
    pub array: Option<String>,
    /// Child arrays in traversal order, starting at an element of array.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub each: Vec<ChildArray>,
    pub fields: BTreeMap<String, Field>,
}
impl Projection {
    /// Whether `field` is read outside the array whose elements are the records, so
    /// that its value is the same on several of them.
    pub(crate) fn repeats(&self, field: &str) -> bool {
        let of_document = || self.fields.get(field).is_some_and(|f| f.header);
        self.array.is_some() && of_document()
            || self
                .each
                .iter()
                .any(|step| step.inherit.iter().any(|f| f == field))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildArray {
    pub path: String,
    /// Fields whose pointers resolve against the parent of this array. Order is not
    /// significant; the canonical JSON sorts it.
    #[serde(default)]
    pub inherit: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub path: String,
    pub data_type: Type,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub header: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub id: String,
    pub from: String,
    pub to: String,
    pub from_keys: Vec<Key>,
    pub to_keys: Vec<Key>,
    pub cardinality: Cardinality,
    #[serde(default)]
    pub validity: Option<Validity>,
    #[serde(default)]
    pub strict: bool,
    /// Period derivation: a population's period key matches a period derived
    /// from a date of the target record. Only on relationships from a population.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<PeriodMatch>,
    /// Numeric range keys (for example weight breaks and price bands). Omitted
    /// when empty so recipes that declare none keep their canonical JSON and hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub range_keys: Vec<RangeKey>,
}
impl Relationship {
    /// Equality keys and the values compared with the searched records' bounds.
    pub(crate) fn matching_inputs(&self) -> impl Iterator<Item = &Key> {
        self.from_keys
            .iter()
            .chain(self.range_keys.iter().map(|range| &range.value))
            .chain(self.validity.iter().map(|validity| &validity.date))
    }
}
/// One value that the records of a relationship are matched by. A document writes a
/// field as its name, and a calculation over the record's fields as an expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    /// The field, which may follow another lookup as `relationship.field`. For a
    /// calculation, its formula: what a message or a drawing calls it.
    pub name: String,
    pub calculation: Option<Expr>,
}
impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}
impl From<String> for Key {
    fn from(name: String) -> Self {
        Self {
            name,
            calculation: None,
        }
    }
}
impl From<&str> for Key {
    fn from(name: &str) -> Self {
        name.to_owned().into()
    }
}
impl From<Expr> for Key {
    fn from(calculation: Expr) -> Self {
        Self {
            name: crate::validation::formula(&calculation),
            calculation: Some(calculation),
        }
    }
}
impl Serialize for Key {
    fn serialize<S: serde::Serializer>(&self, to: S) -> std::result::Result<S::Ok, S::Error> {
        match &self.calculation {
            Some(calculation) => calculation.serialize(to),
            None => self.name.serialize(to),
        }
    }
}
impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;
        match serde_json::Value::deserialize(from)? {
            serde_json::Value::String(name) => Ok(name.into()),
            written @ serde_json::Value::Object(_) => serde_json::from_value::<Expr>(written)
                .map(Into::into)
                .map_err(D::Error::custom),
            _ => Err(D::Error::custom(
                "a key is the name of a field, or an expression",
            )),
        }
    }
}
/// Bound inclusivity for a numeric [`RangeKey`].
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RangeBounds {
    /// `lower <= value < upper` (default, matching [`Validity`]).
    #[default]
    HalfOpen,
    /// `lower <= value <= upper`.
    Inclusive,
    /// `lower < value <= upper`.
    UpperInclusive,
    /// `lower < value < upper`.
    Exclusive,
}
/// Numeric range qualification on a relationship: matches target rows whose
/// `[lower, upper]` interval contains `value` under `bounds`. Null `lower` or
/// `upper` on a target row is an open bound; null `value` never matches.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RangeKey {
    pub value: Key,
    pub lower: String,
    pub upper: String,
    #[serde(default)]
    pub bounds: RangeBounds,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Cardinality {
    OneToOne,
    ManyToOne,
    OneToMany,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validity {
    pub date: Key,
    pub valid_from: String,
    pub valid_to: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feature {
    pub id: String,
    pub expr: Expr,
}
/// What dividing by zero gives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnZero {
    /// The run fails with `DIVISION_BY_ZERO`.
    #[default]
    Error,
    /// The quotient is null.
    Null,
}
fn half_even() -> crate::scalar::Rounding {
    crate::scalar::Rounding::HalfEven
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expr {
    Literal {
        value: Value,
    },
    Field {
        source: String,
        field: String,
        #[serde(default)]
        path: Vec<String>,
    },
    Feature {
        id: String,
    },
    Add {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Subtract {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Multiply {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// The exact quotient of two numbers, rounded once to a declared number of
    /// decimal places. The result is always a decimal. A declaration without a
    /// scale is malformed, because most quotients do not terminate.
    Divide {
        left: Box<Expr>,
        right: Box<Expr>,
        scale: u8,
        #[serde(default = "half_even")]
        rounding: crate::scalar::Rounding,
        #[serde(default)]
        on_zero: OnZero,
    },
    Equal {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Less {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    LessEqual {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    And {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Or {
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Not {
        expr: Box<Expr>,
    },
    IsNull {
        expr: Box<Expr>,
    },
    /// Rate-validity predicate: `valid_from <= date < valid_to`, where a null
    /// `valid_to` is an explicit open-ended upper bound.
    ValidOn {
        date: Box<Expr>,
        valid_from: Box<Expr>,
        valid_to: Box<Expr>,
    },
    Coalesce {
        values: Vec<Expr>,
    },
    Case {
        condition: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        data_type: Type,
    },
    Quantize {
        expr: Box<Expr>,
        scale: u8,
        rounding: crate::scalar::Rounding,
    },
    /// The text without the white space at either end.
    Trim {
        expr: Box<Expr>,
    },
    Upper {
        expr: Box<Expr>,
    },
    Lower {
        expr: Box<Expr>,
    },
    /// The values one after another, with the separator between them. Null when any of
    /// them is.
    JoinText {
        values: Vec<Expr>,
        #[serde(default)]
        separator: String,
    },
    /// The characters from `start` up to but not including `end`. Both count from 0,
    /// or back from the end of the text when negative.
    Slice {
        expr: Box<Expr>,
        start: i64,
        #[serde(default)]
        end: Option<i64>,
    },
    /// One of the parts between separators, counted from 0, or back from the last when
    /// negative. Null when the text has no such part.
    Part {
        expr: Box<Expr>,
        separator: String,
        index: i64,
    },
    /// Every `old` in the text replaced by `new`. `old` is text and not a pattern.
    Replace {
        expr: Box<Expr>,
        old: String,
        new: String,
    },
    /// Whether a literal regular expression matches any part of the text.
    RegexMatch {
        expr: Box<Expr>,
        pattern: RegexPattern,
    },
    /// The first match or one of its capture groups.
    RegexExtract {
        expr: Box<Expr>,
        pattern: RegexPattern,
        group: usize,
    },
    /// Replace the first match with literal text.
    RegexReplace {
        expr: Box<Expr>,
        pattern: RegexPattern,
        replacement: String,
    },
    /// The text made `length` characters long with the character `fill`. A longer text
    /// is unchanged.
    Pad {
        expr: Box<Expr>,
        length: u32,
        fill: String,
        side: PadSide,
    },
    /// The date `days` later, or earlier when `days` is negative.
    AddDays {
        expr: Box<Expr>,
        days: Box<Expr>,
    },
    /// The same day of the month `months` later, or earlier when `months` is negative.
    /// A month too short to have that day gives its last day.
    AddMonths {
        expr: Box<Expr>,
        months: Box<Expr>,
    },
    /// How many days `end` is after `start`. Negative when it is before.
    DaysBetween {
        start: Box<Expr>,
        end: Box<Expr>,
    },
    /// Convert a UTC timestamp to its business-local calendar date in `timezone`
    /// (an IANA zone name or fixed offset such as `+10:00`).
    ToDate {
        expr: Box<Expr>,
        timezone: String,
    },
    /// Convert a business-local calendar date (at `00:00:00`) or local ISO timestamp
    /// string into an exact UTC timestamp using the declared `timezone`.
    ToTimestamp {
        expr: Box<Expr>,
        timezone: String,
    },
    /// Calendar year of a date, or of a timestamp in `timezone` (UTC when omitted).
    Year {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Calendar quarter (1 to 4) of a date, or of a timestamp in `timezone` (UTC when omitted).
    Quarter {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Calendar month (1 to 12) of a date, or of a timestamp in `timezone` (UTC when omitted).
    Month {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// ISO 8601 week number (1 to 53) of a date, or of a timestamp in `timezone` (UTC when omitted).
    Week {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Day of month (1 to 31) of a date, or of a timestamp in `timezone` (UTC when omitted).
    Day {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// ISO 8601 day of week (1 = Monday to 7 = Sunday) of a date, or of a timestamp
    /// in `timezone` (UTC when omitted).
    DayOfWeek {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Hour of day (0 to 23) of a timestamp in `timezone` (UTC when omitted).
    Hour {
        expr: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Truncate a date or timestamp down to the start of `unit`. For timestamps,
    /// `timezone` defaults to UTC when omitted.
    Truncate {
        expr: Box<Expr>,
        unit: TruncateUnit,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// The UTC timestamp `seconds` later, or earlier when `seconds` is negative.
    AddSeconds {
        expr: Box<Expr>,
        seconds: Box<Expr>,
    },
    /// How many whole seconds `end` is after `start`. Negative when it is before.
    SecondsBetween {
        start: Box<Expr>,
        end: Box<Expr>,
    },
    Aggregate {
        relationship: String,
        function: AggregateFunction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        order_statistic: Option<Box<OrderStatistic>>,
        #[serde(default)]
        field: Option<String>,
        /// Reduced instead of `field`: a calculation over the detail record's own
        /// fields. Omitted when absent, so documents without one are unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expr: Option<Box<Expr>>,
        #[serde(default)]
        filter: Option<Box<Expr>>,
    },
}
names! {
    /// Where padding goes.
    pub enum PadSide {
        Start = "start",
        End = "end",
    }
}
names! {
    /// Calendar or clock unit for `truncate`.
    pub enum TruncateUnit {
        Year = "year",
        Quarter = "quarter",
        Month = "month",
        Week = "week",
        Day = "day",
        Hour = "hour",
        Minute = "minute",
        Second = "second",
    }
}
names! {
    /// How an aggregate reduces many values to one. Format 0.1 has no others: an
    /// average is a sum divided by a count, and an allocation is refused when the
    /// recipe loads.
    pub enum AggregateFunction {
        /// Every record, also one whose value is null.
        CountRecords = "count_records",
        CountNonNull = "count_non_null",
        /// How many different values there are, not counting null. Decimals that
        /// differ only in trailing zeros, such as 10.5 and 10.50, are one value.
        CountDistinct = "count_distinct",
        Sum = "sum",
        Min = "min",
        Max = "max",
        Median = "median",
        Percentile = "percentile",
    }
}
/// Exact rank and interpolation choices for a median or percentile.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct OrderStatistic {
    /// Exact fraction in [0, 1]. Median always uses 0.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fraction: Option<Value>,
    pub interpolation: Interpolation,
    pub scale: u8,
    pub rounding: crate::scalar::Rounding,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Interpolation {
    Lower,
    Higher,
    Linear,
}

impl AggregateFunction {
    /// Whether the result is made from the values themselves, so that skipping a
    /// null input leaves it incomplete. A count says what it counted.
    pub(crate) fn reads_value(self) -> bool {
        match self {
            Self::Sum | Self::Min | Self::Max | Self::Median | Self::Percentile => true,
            Self::CountRecords | Self::CountNonNull | Self::CountDistinct => false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub id: String,
    pub anchor: String,
    pub columns: Vec<Column>,
    #[serde(default)]
    pub eligibility: Option<Expr>,
    #[serde(default)]
    pub filter: Option<Expr>,
    #[serde(default)]
    pub group_by: Vec<String>,
    #[serde(default)]
    pub detail: bool,
    /// The relationship that gives detail rows their parent. Older documents may
    /// omit it when only one one-to-many relationship reaches the anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_relationship: Option<String>,
    #[serde(default)]
    pub aggregates: Vec<GroupAggregate>,
    /// Columns of a grouped output calculated after grouping, from its group
    /// keys, measures and `_status`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub computed: Vec<Column>,
    /// Visible measures and calculations in the order the author supplied them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_order: Option<Vec<String>>,
    /// One-to-many relationships from the anchor population whose activity is
    /// declared complete: a member with no records sums to zero instead of null.
    /// Order is not significant; the canonical JSON sorts it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub complete: Vec<String>,
    /// Allocations of a coarse quantity onto the anchor population.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allocations: Vec<Allocation>,
    /// Earlier outputs whose rows follow the anchor output's rows, as if they were
    /// one output: each source keeps its own layout and projection, and their rows
    /// are appended, none merged or dropped. Every one has the same columns, types
    /// and grain as the anchor. Omitted when empty, so recipes that stack nothing
    /// keep their canonical JSON and hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stack: Vec<String>,
    /// Window measures over the finished rows of the anchor output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowColumn>,
    /// Marginal charges over a looked-up schedule of bands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graduated: Vec<GraduatedColumn>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraduatedColumn {
    pub name: String,
    pub quantity: String,
    pub relationship: String,
    pub lower: String,
    pub upper: String,
    pub rate: String,
    pub bounds: RangeBounds,
    pub scale: u8,
    pub rounding: crate::scalar::Rounding,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowColumn {
    pub name: String,
    pub function: WindowFunction,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partition_by: Vec<String>,
    pub order_by: Vec<WindowOrder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WindowOrder {
    pub field: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub descending: bool,
}

names! {
    pub enum WindowFunction {
        RowNumber = "row_number",
        Rank = "rank",
        DenseRank = "dense_rank",
        Lag = "lag",
        Lead = "lead",
        RunningSum = "running_sum",
        RunningMin = "running_min",
        RunningMax = "running_max",
        RunningCount = "running_count",
    }
}

impl Output {
    pub(crate) fn detail_relationships<'r>(
        &'r self,
        recipe: &'r Recipe,
    ) -> impl Iterator<Item = &'r Relationship> {
        recipe.relationships.iter().filter(|rel| {
            self.detail
                && rel.to == self.anchor
                && rel.cardinality == Cardinality::OneToMany
                && self
                    .detail_relationship
                    .as_ref()
                    .is_none_or(|id| *id == rel.id)
        })
    }

    /// The outputs whose rows this one reads: its anchor, when that is an output,
    /// then each output it stacks.
    pub(crate) fn read_outputs<'r>(
        &'r self,
        recipe: &Recipe,
    ) -> impl Iterator<Item = &'r str> + use<'r> {
        let anchor = recipe.output(&self.anchor).map(|_| self.anchor.as_str());
        anchor
            .into_iter()
            .chain(self.stack.iter().map(String::as_str))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Column {
    pub name: String,
    pub expr: Expr,
}
names! {
    /// The kind of file or remote source a binding reads from.
    pub enum Adapter {
        Json = "json",
        Ndjson = "ndjson",
        Parquet = "parquet",
        Arrow = "arrow",
        Csv = "csv",
        Xlsx = "xlsx",
        Pdf = "pdf",
        Sqlite = "sqlite",
        Postgres = "postgres",
        Snowflake = "snowflake",
    }
}
impl Adapter {
    /// Whether records are read from JSON, where a pointer names one value.
    pub(crate) fn reads_json(self) -> bool {
        matches!(self, Adapter::Json | Adapter::Ndjson)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub path: SourceFiles,
    pub adapter: Adapter,
    #[serde(default)]
    pub settings: BTreeMap<String, serde_json::Value>,
}
pub type Bindings = BTreeMap<String, Binding>;

/// JSON held in memory that a source is read from in place of a file. Clones share the
/// bytes, which do not change after it is made.
#[derive(Clone)]
pub struct Document {
    bytes: std::sync::Arc<Vec<u8>>,
    fingerprint: std::sync::Arc<str>,
    name: PathBuf,
    listed: bool,
}
impl Document {
    pub fn new(bytes: Vec<u8>) -> Self {
        let fingerprint = crate::digest::sha256_hex(&bytes);
        Self {
            name: format!("memory:{fingerprint}").into(),
            fingerprint: fingerprint.into(),
            bytes: std::sync::Arc::new(bytes),
            listed: false,
        }
    }
    /// Mark an element of a parsed list, given by itself. The list may have been meant as
    /// one document, and an error about its shape then says so.
    pub(crate) fn listed(self, listed: bool) -> Self {
        Self { listed, ..self }
    }
    pub(crate) fn is_listed(&self) -> bool {
        self.listed
    }
    pub(crate) fn bytes(&self) -> &std::sync::Arc<Vec<u8>> {
        &self.bytes
    }
    /// SHA-256 of the bytes, as a file's fingerprint is.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}
/// Without the bytes, which are data.
impl std::fmt::Debug for Document {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Document").field(&self.fingerprint).finish()
    }
}

/// One of the inputs a source is read from.
#[derive(Debug, Clone)]
pub enum SourceFile {
    /// A local path, or the URI of a remote object or database.
    Path(PathBuf),
    Document(Document),
}
impl SourceFile {
    /// What tells this input apart from others: its path, or for a document in memory a
    /// name made from its contents. That name cannot be opened.
    pub fn name(&self) -> &PathBuf {
        match self {
            Self::Path(path) => path,
            Self::Document(document) => &document.name,
        }
    }
    /// The path to open, unless the input is held in memory.
    pub fn path(&self) -> Option<&std::path::Path> {
        match self {
            Self::Path(path) => Some(path),
            Self::Document(_) => None,
        }
    }
    /// What a person calls this input: a file's name without its folder.
    pub(crate) fn short_name(&self) -> String {
        match self {
            Self::Path(path) => {
                let name = path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            Self::Document(_) => "JSON in memory".into(),
        }
    }
    pub fn document(&self) -> Option<&Document> {
        match self {
            Self::Path(_) => None,
            Self::Document(document) => Some(document),
        }
    }
}
impl PartialEq for SourceFile {
    fn eq(&self, other: &Self) -> bool {
        self.path().is_some() == other.path().is_some() && self.name() == other.name()
    }
}
impl Eq for SourceFile {}
impl From<PathBuf> for SourceFile {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}
impl From<Document> for SourceFile {
    fn from(document: Document) -> Self {
        Self::Document(document)
    }
}

/// The files one source is read from, in the order their records are taken. There is
/// always a first. A document gives one path, or a list of them. Contents held in memory
/// are not part of the written form, so only paths can be serialized.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "OneOrMore")]
pub struct SourceFiles {
    first: SourceFile,
    rest: Vec<SourceFile>,
}
#[derive(Deserialize)]
#[serde(untagged, expecting = "path must be a file, or a list of files")]
enum OneOrMore {
    One(PathBuf),
    More(Vec<PathBuf>),
}
impl SourceFiles {
    /// The path of the first, or for a document in memory its [`SourceFile::name`].
    pub fn first(&self) -> &PathBuf {
        self.first.name()
    }
    pub fn iter(&self) -> impl Iterator<Item = &SourceFile> {
        std::iter::once(&self.first).chain(&self.rest)
    }
    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut SourceFile> {
        std::iter::once(&mut self.first).chain(&mut self.rest)
    }
    /// How many files there are.
    pub fn count(&self) -> usize {
        1 + self.rest.len()
    }
}
impl From<PathBuf> for SourceFiles {
    fn from(first: PathBuf) -> Self {
        SourceFile::from(first).into()
    }
}
impl From<Document> for SourceFiles {
    fn from(first: Document) -> Self {
        SourceFile::from(first).into()
    }
}
impl From<SourceFile> for SourceFiles {
    fn from(first: SourceFile) -> Self {
        let rest = Vec::new();
        Self { first, rest }
    }
}
impl<P: AsRef<std::path::Path> + ?Sized> From<&P> for SourceFiles {
    fn from(first: &P) -> Self {
        first.as_ref().to_owned().into()
    }
}
impl TryFrom<Vec<SourceFile>> for SourceFiles {
    type Error = &'static str;
    fn try_from(files: Vec<SourceFile>) -> std::result::Result<Self, Self::Error> {
        let mut files = files.into_iter();
        match files.next() {
            Some(first) => Ok(Self {
                first,
                rest: files.collect(),
            }),
            None => Err("the list of files is empty"),
        }
    }
}
impl TryFrom<Vec<PathBuf>> for SourceFiles {
    type Error = &'static str;
    fn try_from(files: Vec<PathBuf>) -> std::result::Result<Self, Self::Error> {
        let files: Vec<SourceFile> = files.into_iter().map(SourceFile::from).collect();
        files.try_into()
    }
}
impl TryFrom<OneOrMore> for SourceFiles {
    type Error = &'static str;
    fn try_from(files: OneOrMore) -> std::result::Result<Self, Self::Error> {
        match files {
            OneOrMore::One(path) => Ok(path.into()),
            OneOrMore::More(paths) => paths.try_into(),
        }
    }
}
impl Serialize for SourceFiles {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let in_memory = "contents held in memory are not part of a written binding";
        let paths = self
            .iter()
            .map(SourceFile::path)
            .collect::<Option<Vec<_>>>();
        match paths
            .ok_or_else(|| serde::ser::Error::custom(in_memory))?
            .as_slice()
        {
            [path] => path.serialize(serializer),
            paths => paths.serialize(serializer),
        }
    }
}
/// Where one record came from. `source`, `binding` and `fingerprint` are the
/// same for every record of a file, so records share them. When the source has several
/// files, `location` starts with the one the record is in, as `file:2 `.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceReference {
    pub source: std::sync::Arc<str>,
    pub binding: std::sync::Arc<str>,
    pub fingerprint: std::sync::Arc<str>,
    pub location: String,
}
impl SourceReference {
    /// Where the record is, as a reader says it: `record 2`, `Sheet row 2` or a
    /// JSON pointer, after `file 2, ` when the source has several. Empty when the source
    /// gives no position.
    pub(crate) fn place(&self) -> String {
        let (file, at) = match self.location.strip_prefix(Self::FILE) {
            Some(rest) => rest.split_once(' ').unwrap_or((rest, "")),
            None => ("", self.location.as_str()),
        };
        let at = if at.starts_with('/') {
            at.into()
        } else if let Some((sheet, row)) = at.rsplit_once('!') {
            format!("{sheet} row {row}")
        } else if at.starts_with("page:") {
            at.replace(' ', ", ").replace(':', " ")
        } else {
            at.replacen(':', " ", 1)
        };
        match file {
            "" => at,
            file if at.is_empty() => format!("file {file}"),
            file => format!("file {file}, {at}"),
        }
    }
    /// What a location in one of several files starts with. No sheet name has a colon.
    const FILE: &str = "file:";
    /// The start of every location in file `number`, counted from 1, of a source.
    pub(crate) fn start_in_file(files: &SourceFiles, number: usize) -> String {
        match files.count() {
            1 => String::new(),
            _ => format!("{}{number} ", Self::FILE),
        }
    }
}
names! {
    /// How a value of a document with pages was read.
    pub enum TextOrigin {
        /// From text that the file itself has.
        Native = "native",
    }
}
/// Where on a page of a document a value comes from. Its fields are in the order of their
/// names, as in all evidence, so that every format of a bundle has the same text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FieldLocation {
    /// The left, top, right and bottom edges, from the top left of the visible page,
    /// in the units that the binding asks for.
    pub bbox: [String; 4],
    /// How sure the reader was, from 0 to 1. None for text that was not recognized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<String>,
    pub origin: TextOrigin,
    /// The number of the page, counted from 1.
    pub page: u32,
}
/// The places that each field of a record comes from, in reading order.
pub type FieldLocations = crate::record::FieldMap<std::sync::Arc<[FieldLocation]>>;
/// One source record: typed values and the original projected values, keyed by
/// field name. Records of one source share their field names
/// ([`crate::record::FieldMap`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub fields: crate::record::FieldMap<Value>,
    pub reference: SourceReference,
    pub raw: crate::record::FieldMap<serde_json::Value>,
    /// Only for a record of a document with pages, whose binding keeps them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_locations: Option<FieldLocations>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub engine_bytes: usize,
    pub file_bytes: usize,
    pub input_bytes: usize,
    pub xlsx_bytes: usize,
    pub worksheet_cells: usize,
    pub field_bytes: usize,
    pub json_depth: usize,
    pub anchor_rows: usize,
    pub component_rows: usize,
    pub lookup_rows: usize,
    pub candidate_pairs: usize,
    pub output_bytes: usize,
    pub retained_bytes: usize,
    pub batch_rows: usize,
    pub batch_bytes: usize,
    /// Key values one transfer may send to a source.
    pub transfer_keys: usize,
    /// Connection timeout in seconds for networked database and cloud connectors.
    /// Omitted from serialized JSON when unset so the default profile is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_secs: Option<u64>,
    /// Statement timeout in seconds for networked database connectors.
    /// Omitted from serialized JSON when unset so the default profile is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_timeout_secs: Option<u64>,
    /// Pages of one PDF file. Left out of serialized JSON when unset, like the two below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_pages: Option<usize>,
    /// Bytes that the tables of one PDF file unpack to, and those that one page of it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_stream_bytes: Option<usize>,
    /// Bytes of text that one page of a PDF shows, as its content has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_tokens: Option<usize>,
}
impl Limits {
    /// Effective number of pages of one PDF file.
    pub fn pdf_pages(&self) -> usize {
        self.pdf_pages.unwrap_or(100_000)
    }
    /// Effective number of unpacked bytes for the tables, and for each page, of a PDF file.
    pub fn pdf_stream_bytes(&self) -> usize {
        self.pdf_stream_bytes.unwrap_or(256 << 20)
    }
    /// Effective number of bytes of shown text for each page of a PDF file.
    pub fn pdf_tokens(&self) -> usize {
        self.pdf_tokens.unwrap_or(250_000)
    }
    /// Effective connection timeout for networked connectors.
    pub fn connect_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.connect_timeout_secs.unwrap_or(15).max(1))
    }
    /// Effective statement timeout for networked database connectors.
    pub fn statement_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.statement_timeout_secs.unwrap_or(60).max(1))
    }
}
/// Base admission on the memory available to the process. Source bytes, retained data
/// and engine reservations can coexist, so each budget gets a quarter of that memory.
impl Default for Limits {
    fn default() -> Self {
        const BASE_BYTES: usize = 256 << 20;
        let bytes = crate::available_memory::at_start().map_or(BASE_BYTES, |available| {
            (available / 4).clamp(16 << 20, usize::MAX / 2)
        });
        let rows = 1_000_000_usize
            .saturating_mul(1 + (bytes.saturating_sub(BASE_BYTES) >> 27))
            .min(u32::MAX as usize - 1);
        Self {
            engine_bytes: bytes,
            file_bytes: bytes,
            input_bytes: bytes,
            xlsx_bytes: BASE_BYTES,
            worksheet_cells: 10_000_000,
            field_bytes: 1 << 20,
            json_depth: 64,
            anchor_rows: rows,
            component_rows: rows.saturating_mul(10),
            lookup_rows: rows,
            candidate_pairs: rows.saturating_mul(10),
            output_bytes: bytes * 2,
            retained_bytes: bytes,
            batch_rows: 8192,
            batch_bytes: 16 << 20,
            transfer_keys: 10_000,
            connect_timeout_secs: None,
            statement_timeout_secs: None,
            pdf_pages: None,
            pdf_stream_bytes: None,
            pdf_tokens: None,
        }
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub allowed_read_roots: Vec<PathBuf>,
    pub allowed_output_roots: Vec<PathBuf>,
    /// Explicit cloud object-storage URI prefixes a run may read from
    /// (`az://`, `abfss://`, `s3://`, `gs://`). Empty means deny-all for cloud reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_read_uris: Vec<String>,
    /// Explicit cloud object-storage URI prefixes a run may write bundles to.
    /// Empty means deny-all for cloud writes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_output_uris: Vec<String>,
    /// Explicit networked database targets a run may connect to, formatted as
    /// `host`, `host:port`, `host/database`, `host:port/database`, or
    /// `<scheme>://host[:port][/database]`. Empty means deny-all for TCP databases.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_database_targets: Vec<String>,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub diagnostic_values: bool,
    /// Where operations may run. Local unless stated.
    #[serde(default)]
    pub placement: Placement,
    /// What may move between environments. None unless stated.
    #[serde(default)]
    pub transfers: Transfers,
    /// Which lines a run records evidence for. Lines that did not resolve
    /// unless stated.
    #[serde(default)]
    pub evidence: Evidence,
}
/// How much per-line evidence a run records. It is run policy, never recipe
/// meaning: output rows, counts, totals and diagnostics are the same either way.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    /// Primary, candidate and detail evidence for lines whose status is not
    /// `matched`. Resolved lines are counted, not recorded.
    #[default]
    Problems,
    /// Evidence for every selected line.
    Full,
    /// Full evidence with primary lookup candidates represented by references.
    FullCompact,
}

impl Evidence {
    pub(crate) fn includes_resolved(self) -> bool {
        self != Self::Problems
    }
}

/// Data movement the policy permits. It is run policy, never recipe meaning.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Transfers {
    /// Nothing moves from one source to another.
    #[default]
    None,
    /// The executor may send lookup key values of delivered records to the
    /// lookup target's source, to reduce what that source returns.
    Keys,
}
/// Execution placement policy. It is run policy, never recipe meaning.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    /// Every operation runs in the local executor.
    #[default]
    Local,
    /// An operation runs at its source where the contract allows, else locally.
    PreferSource,
    /// Eligibility on a source that can filter must run there, or planning fails.
    RequireSource,
}
names! {
    /// The part of the work that reported a diagnostic.
    pub enum Phase {
        /// Reserving memory for the run.
        Admission = "admission",
        Aggregate = "aggregate",
        Allocation = "allocation",
        /// Reading which file each source is bound to.
        Binding = "binding",
        /// Asking a run to stop.
        Cancellation = "cancellation",
        /// Reading a catalog.
        Catalog = "catalog",
        /// Removing temporary files.
        Cleanup = "cleanup",
        /// Checking the records that were read.
        Data = "data",
        /// Writing the results.
        Delivery = "delivery",
        Evidence = "evidence",
        /// Calculating the outputs.
        Execution = "execution",
        Explain = "explain",
        /// Matching records along a relationship.
        Lookup = "lookup",
        /// The Node binding.
        Node = "node",
        /// Deciding what runs at a source.
        Planning = "planning",
        Policy = "policy",
        Population = "population",
        /// Turning host values into portable data.
        Portability = "portability",
        /// The Python binding.
        Python = "python",
        Report = "report",
        Result = "result",
        /// Opening and decoding files.
        Source = "source",
        /// Checking the recipe before anything is read.
        Validation = "validation",
    }
}
names! {
    /// Whether a diagnostic stops the run.
    #[derive(Default)]
    pub enum Severity {
        /// The run fails.
        #[default]
        Error = "error",
        /// It is recorded, and the run continues.
        Warning = "warning",
    }
}
names! {
    /// Whether the `affected_count` of a diagnostic is the complete count.
    #[derive(Default)]
    pub enum CountStatus {
        Exact = "exact",
        #[default]
        Unknown = "unknown",
    }
}
/// A structured diagnostic record. `code`, `phase` and `message` are always
/// present; the remaining fields locate and bound the problem. Values are
/// omitted unless `Policy::diagnostic_values` opts in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Error {
    /// Stable machine-readable code.
    pub code: String,
    pub phase: Phase,
    /// Human message. Never contains source data values.
    pub message: String,
    pub context: Option<String>,
    #[serde(default)]
    pub severity: Severity,
    /// Stable declaration ID the problem belongs to, such as `source:rates`,
    /// `relationship:a_rate`, `output:a_review` or `output:a_review/column:charge`.
    #[serde(default)]
    pub subject: Option<String>,
    /// ID of the check that established the problem, such as `data.identity`.
    #[serde(default)]
    pub check: Option<String>,
    /// Outputs whose population or values the problem affects.
    #[serde(default)]
    pub affected_outputs: Vec<String>,
    /// Number of affected records when known.
    #[serde(default)]
    pub affected_count: Option<u64>,
    #[serde(default)]
    pub count_status: CountStatus,
    /// At most [`Error::SAMPLE_CAP`] source references of affected records.
    #[serde(default)]
    pub samples: Vec<SourceReference>,
    /// True when more affected records exist than `samples` lists.
    #[serde(default)]
    pub samples_truncated: bool,
    /// How to correct it.
    #[serde(default)]
    pub remediation: Option<String>,
    /// Another way to make the problem go away, which corrects nothing: the recipe or
    /// the policy then accepts what it refused.
    #[serde(default)]
    pub loosens: Option<String>,
    /// Further faults that do not follow from this one. Only the first of the faults
    /// found together has any, and they have none of their own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<Error>,
    /// Offending values, present only when the policy opted in to diagnostic values.
    #[serde(default)]
    pub values: Option<Vec<serde_json::Value>>,
    /// The value a source record holds, kept beside its error until the policy
    /// is known. It is never serialized: [`Error::with_values`] publishes it.
    #[serde(skip)]
    pub(crate) found: Option<serde_json::Value>,
}
impl Error {
    /// Default cap on source-reference samples per diagnostic.
    pub const SAMPLE_CAP: usize = 20;
    pub fn new(code: &str, phase: Phase, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            phase,
            message: message.into(),
            context: None,
            severity: Severity::default(),
            subject: None,
            check: None,
            affected_outputs: Vec::new(),
            affected_count: None,
            count_status: CountStatus::default(),
            samples: Vec::new(),
            samples_truncated: false,
            remediation: None,
            loosens: None,
            others: Vec::new(),
            values: None,
            found: None,
        }
    }
    pub fn warning(mut self) -> Self {
        self.severity = Severity::Warning;
        self
    }
    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }
    pub fn with_check(mut self, check: impl Into<String>) -> Self {
        self.check = Some(check.into());
        self
    }
    pub fn with_outputs(mut self, outputs: Vec<String>) -> Self {
        self.affected_outputs = outputs;
        self
    }
    /// Record an exact affected count and its first [`Error::SAMPLE_CAP`] references.
    pub fn with_affected<R: std::borrow::Borrow<SourceReference>>(
        mut self,
        count: usize,
        references: impl IntoIterator<Item = R>,
    ) -> Self {
        self.affected_count = Some(count as u64);
        self.count_status = CountStatus::Exact;
        self.samples = references
            .into_iter()
            .take(Self::SAMPLE_CAP)
            .map(|reference| reference.borrow().clone())
            .collect();
        self.samples_truncated = count > self.samples.len();
        self
    }
    pub fn with_remediation(mut self, remediation: impl Into<String>) -> Self {
        self.remediation = Some(remediation.into());
        self
    }
    pub fn with_loosening(mut self, loosens: impl Into<String>) -> Self {
        self.loosens = Some(loosens.into());
        self
    }
    /// One error for all of `faults`: the first, which holds the others.
    pub(crate) fn first_of(faults: impl IntoIterator<Item = Error>) -> Option<Error> {
        let mut faults = faults.into_iter();
        let mut first = faults.next()?;
        for mut fault in faults {
            let nested = std::mem::take(&mut fault.others);
            first.others.push(fault);
            first.others.extend(nested);
        }
        Some(first)
    }
    /// Attach values only when `enabled` (the policy's explicit opt-in).
    pub fn with_values(mut self, enabled: bool, values: Vec<serde_json::Value>) -> Self {
        if enabled {
            self.values = Some(values);
        }
        self
    }
    /// Fill the check ID and remediation from the stable code when a producer
    /// did not set them, so every published diagnostic is a complete record.
    pub fn completed(mut self) -> Self {
        if self.check.is_none() {
            self.check = Some(default_check(&self.code, self.phase));
        }
        if self.remediation.is_none() {
            self.remediation = Some(default_remediation(&self.code).into());
        }
        if self.loosens.is_none() {
            self.loosens = default_loosening(&self.code).map(str::to_owned);
        }
        if self.samples.len() > Self::SAMPLE_CAP {
            self.samples.truncate(Self::SAMPLE_CAP);
            self.samples_truncated = true;
        }
        self
    }
}
/// The check that establishes a failure with this code.
pub fn default_check(code: &str, phase: Phase) -> String {
    match code {
        "INVALID_VALUE"
        | "INVALID_DECIMAL"
        | "INVALID_DATE"
        | "INVALID_TIMESTAMP"
        | "TYPE_MISMATCH"
        | "NULL_REQUIRED"
        | "UNKNOWN_PATH"
        | "INVALID_JSON"
        | "DUPLICATE_JSON_KEY"
        | "INVALID_CSV"
        | "INVALID_PARQUET"
        | "INVALID_ARROW"
        | "INVALID_XLSX"
        | "INVALID_PDF"
        | "XLSX_QUANTIZATION_REQUIRED"
        | "XLSX_CELL_ERROR"
        | "XLSX_MERGED_CELL"
        | "FORMULA_CACHE_MISSING"
        | "FORMULA_CACHE_UNCERTAIN"
        | "PRECISION_OVERFLOW"
        | "ARITHMETIC_OVERFLOW" => "data.types".into(),
        "NULL_IDENTITY" | "DUPLICATE_IDENTITY" => "data.identity".into(),
        "DUPLICATE_BUSINESS_KEY" => "source.uniqueness".into(),
        "CARDINALITY_VIOLATION" => "data.relationships".into(),
        "INVALID_INTERVAL" => "data.rate_validity".into(),
        "LOOKUP_AMBIGUOUS" | "LOOKUP_DUPLICATE_CANDIDATES" => "lookup.cardinality".into(),
        "LOOKUP_UNMATCHED" => "lookup.coverage".into(),
        "DETAIL_MULTIPLE_PARENTS" if phase == Phase::Aggregate => "aggregate.detail_parent".into(),
        "ORPHAN_DETAIL" | "DETAIL_MULTIPLE_PARENTS" => "detail.parent".into(),
        "ALLOCATION_NULL_WEIGHT" | "ALLOCATION_NEGATIVE_WEIGHT" => "allocation.weights".into(),
        "ALLOCATION_ZERO_WEIGHT" | "ALLOCATION_NO_RECIPIENTS" => "allocation.partitions".into(),
        "ALLOCATION_MISSING_QUANTITY" => "allocation.coverage".into(),
        "ALLOCATION_CONSERVATION" => "allocation.conservation".into(),
        "POPULATION_UNMATCHED" => "population.coverage".into(),
        "INVALID_PERIOD" => "population.periods".into(),
        "CONTEXT_NOT_CONSTANT" => "aggregate.context".into(),
        "INVALID_PROJECTION" | "INVALID_BINDING" => "source_schema".into(),
        "POLICY_DENIED" | "SOURCE_ACCESS" | "MISSING_BINDING" | "UNKNOWN_SOURCE"
        | "SOURCE_CHANGED" => "access".into(),
        "RESOURCE_LIMIT" => "budget".into(),
        "CANCELLED" => "cancellation".into(),
        _ => phase.as_str().into(),
    }
}
/// Generic remediation for a stable code.
pub fn default_remediation(code: &str) -> &'static str {
    match code {
        "UNSUPPORTED_OPERATION"
        | "UNSUPPORTED_TYPE"
        | "UNSUPPORTED_VERSION"
        | "UNSUPPORTED_CAPABILITY"
        | "UNSUPPORTED_ADAPTER" => {
            "Remove or replace the unsupported declaration; this build does not implement it."
        }
        "INVALID_PATH" => {
            "Name the relationship path from the output anchor to the field explicitly; competing routes are never chosen implicitly."
        }
        "GRAIN_VIOLATION" => {
            "Use an explicit aggregate or a separate detail output for finer-grained records."
        }
        "FORWARD_REFERENCE" => "Move the output after the one it reads.",
        "MISSING_REFERENCE" => "Declare the referenced source, field, feature or relationship.",
        "TYPE_MISMATCH" => "Declare matching types or add an explicit cast.",
        "PRECISION_OVERFLOW" | "ARITHMETIC_OVERFLOW" => {
            "Values exceeded the 38-digit exact decimal limit; quantize intermediate results explicitly or narrow inputs."
        }
        "DIVISION_BY_ZERO" => "Correct the zero divisor.",
        "DATE_OUT_OF_RANGE" => "Correct the date or timestamp, or the offset added to it.",
        "INVALID_TIMESTAMP" => {
            "Supply an ISO 8601 timestamp with an explicit UTC offset (such as Z or +10:00), or declare an explicit IANA time zone / fixed offset where local times are converted."
        }
        "INVALID_TIMEZONE" => {
            "Declare a valid IANA time zone (such as \"UTC\" or \"America/New_York\") or a fixed offset (such as \"+10:00\" or \"-05:00\")."
        }
        "TEXT_TOO_LONG" => "Join shorter values, or replace with a shorter text.",
        "NULL_IDENTITY" | "DUPLICATE_IDENTITY" => {
            "Correct the source records so every declared identity is present and unique."
        }
        "DUPLICATE_BUSINESS_KEY" => {
            "Inspect the duplicate evidence to find the clashing lines sharing the same business key; remove or correct duplicate lines and run again."
        }
        "INVALID_UNIQUE_KEY" => {
            "Declare a non-empty list of distinct projected fields on the source for each unique check."
        }
        "INVALID_INTERVAL" => {
            "Correct the validity interval so valid_from is before valid_to, or leave valid_to null for an open upper bound."
        }
        "CARDINALITY_VIOLATION" => "Remove the duplicate or overlapping candidates.",
        "LOOKUP_AMBIGUOUS" => {
            "Inspect the candidate evidence and remove duplicate or overlapping lookup records; affected lines keep null dependent values."
        }
        "LOOKUP_DUPLICATE_CANDIDATES" => {
            "Inspect the candidate evidence and deduplicate the lookup source if repeated candidates are unintended; affected lines resolved because every candidate agreed on all read fields."
        }
        "LOOKUP_UNMATCHED" => {
            "Add the missing lookup records or correct the key values; affected lines keep null dependent values."
        }
        "DETAIL_MULTIPLE_PARENTS" => {
            "Inspect the parent keys and assign each contributing detail record to a single parent."
        }
        "ORPHAN_DETAIL" => "Correct the detail parent keys or supply the missing parent lines.",
        "CONTEXT_NOT_CONSTANT" => {
            "Group by the dimension that owns the broadcast value, or aggregate it from its original source; a context reduction requires equal values."
        }
        "INVALID_PROJECTION" | "INVALID_BINDING" => {
            "Align the declared projection and binding settings with the source's actual headers, sheets and paths."
        }
        "POLICY_DENIED" => "Move the file under an allowed root.",
        "UNDECLARED_CAPABILITY" => {
            "List the capability the declaration needs in required_capabilities."
        }
        "INVALID_POPULATION" | "INVALID_PERIOD" => {
            "Declare the population's recipients and a finite set of calendar months (YYYY-MM) explicitly; nothing infers them."
        }
        "POPULATION_UNMATCHED" => {
            "Correct the keys or dates of the unmatched records, or extend the declared recipients or periods; the population is never widened implicitly."
        }
        "INVALID_ALLOCATION" => {
            "Declare the quantity, its source grain as the partition, a many_to_one relationship from the population to that source, the weight, scale and residual policy."
        }
        "ALLOCATION_NULL_WEIGHT" => "Supply the missing weights.",
        "ALLOCATION_NEGATIVE_WEIGHT" => {
            "Correct the weights; allocation weights are never negative."
        }
        "ALLOCATION_ZERO_WEIGHT" | "ALLOCATION_NO_RECIPIENTS" => {
            "Supply recipients with positive weight."
        }
        "ALLOCATION_MISSING_QUANTITY" => {
            "Add the missing quantity records; affected recipients keep a null allocation and are unresolved."
        }
        "RESOURCE_LIMIT" => "Reduce the selected population; results are never truncated.",
        "CANCELLED" => "Re-run when cancellation is no longer requested.",
        "UNKNOWN_SOURCE" => {
            "Give each file the name that its source has in the recipe, and leave out files the recipe does not read."
        }
        "MISSING_BINDING" | "SOURCE_ACCESS" | "SOURCE_CHANGED" => {
            "Bind every source to a readable, stable local file and run again."
        }
        _ => "Correct the declaration or source data identified by this diagnostic and run again.",
    }
}
/// How a recipe or policy can accept what a stable code refuses. Someone who reviews a
/// change that does this is asked to accept a weaker check, not a correction.
fn default_loosening(code: &str) -> Option<&'static str> {
    Some(match code {
        "DIVISION_BY_ZERO" => {
            "Declare on_zero \"null\" (onZero: 'null' in TypeScript) so that dividing by zero gives null."
        }
        "NULL_IDENTITY" | "DUPLICATE_IDENTITY" => "Declare a different identity.",
        "CARDINALITY_VIOLATION" => "Drop `strict` to quarantine affected lines as ambiguous.",
        "ALLOCATION_NULL_WEIGHT" => {
            "Declare null_weight \"zero\" to treat missing weights as weight 0."
        }
        "ALLOCATION_ZERO_WEIGHT" | "ALLOCATION_NO_RECIPIENTS" => {
            "Declare unallocated \"report\" to report the whole quantity as residual."
        }
        "RESOURCE_LIMIT" => "Raise the named policy limit explicitly.",
        "POLICY_DENIED" => "Extend the policy explicitly to allow the file.",
        _ => return None,
    })
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

/// A measure of a grouped output. `expr` and `filter` are evaluated at the
/// anchor (line) grain and may reference the output's own line columns,
/// including `_status`, as `{"op":"field","source":<output
/// id>,"field":<name>}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupAggregate {
    pub name: String,
    pub function: AggregateFunction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_statistic: Option<Box<OrderStatistic>>,
    pub expr: Expr,
    /// Aggregate input predicate: applied to each line before grouping; an input it
    /// leaves out cannot fail the run. It excludes lines from this measure only and
    /// never changes the group population.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Expr>,
    /// Named context reduction: a `min`/`max` of a value broadcast along a to-one
    /// path, valid only when every non-null value in each group is equal.
    #[serde(default, skip_serializing_if = "is_false")]
    pub context: bool,
    /// Charge this value once per input line, even when it uses a broadcast value.
    #[serde(default, skip_serializing_if = "is_false")]
    pub per_line: bool,
    /// Read by computed columns and the final filter only; not a result column.
    /// It counts toward the group's status and evidence like any other measure.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hidden: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundledDefinition {
    pub content: serde_json::Value,
    pub content_hash: String,
    #[serde(default)]
    pub provenance: Option<String>,
}

/// In-memory catalog of reusable declarations. Bundling copies a declaration
/// into a recipe so the saved document never refers back to the catalog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub name: String,
    #[serde(default)]
    pub revision: Option<String>,
    #[serde(default)]
    pub sources: Vec<Source>,
    #[serde(default)]
    pub relationships: Vec<Relationship>,
    #[serde(default)]
    pub features: Vec<Feature>,
}

// ---------------------------------------------------------------------------
// Explicit populations and allocation.

/// The calendar a period set and a period derivation share.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Calendar {
    Month,
    Day,
    Quarter,
    Custom,
    Week { start: Weekday },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

/// An explicit output population: every record of `recipients` that passes
/// `filter`, crossed with a finite, declared period set. Outputs anchor at its ID.
/// Members carry the recipient's fields plus the period field.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Population {
    pub id: String,
    pub recipients: String,
    /// Recipient subset, applied to recipient records before crossing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Expr>,
    pub period: PeriodSet,
}

/// A finite period set: listed `values`, or the distinct values of a named field
/// of a named source (`from`). Exactly one of the two is declared.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeriodSet {
    /// Name of the period field on each member.
    pub field: String,
    pub calendar: Calendar,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundaries: Option<PeriodBoundaries>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<FieldRef>,
}

/// Half-open date intervals read from the same source as the period key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct PeriodBoundaries {
    pub start: String,
    pub end: String,
}

/// A field of a named source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FieldRef {
    pub source: String,
    pub field: String,
}

/// Period key of a relationship from a population: the member's period `key`
/// equals the `calendar` period of the target's `date` field. Dates are
/// business-local; there is no time zone conversion.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeriodMatch {
    pub key: String,
    pub date: String,
    pub calendar: Calendar,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResidualPolicy {
    /// Quantize toward zero, then hand the remaining last-place units one each to
    /// recipients by descending remainder, ties by ascending recipient identity.
    LargestRemainder,
    /// Quantize half-even and report quantity minus assigned sum per partition.
    Report,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NullWeight {
    Error,
    Zero,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Unallocated {
    Error,
    Report,
}

/// Allocation of a coarse quantity onto the members of an output's population
/// (the contract is in docs/spec/slice-2.md). It is never derived from a join
/// or a broadcast.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    /// Output column that receives each recipient's assigned amount.
    pub name: String,
    /// The quantity: a decimal field of the coarse source.
    pub quantity: FieldRef,
    /// The source partition: the coarse source's grain keys.
    pub partition: Vec<String>,
    /// Many-to-one relationship from the population to the coarse source whose
    /// target keys are the partition keys; it assigns each recipient its partition.
    pub via: String,
    /// Weight at recipient grain: Int64 or decimal, never negative.
    pub weight: Expr,
    /// Recipient subset, applied before normalization; it changes shares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_filter: Option<Expr>,
    pub scale: u8,
    pub residual: ResidualPolicy,
    /// Absent means `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub null_weight: Option<NullWeight>,
    /// Absent means `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unallocated: Option<Unallocated>,
}
