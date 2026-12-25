//! Random recipes over random files, for a test that runs each in two ways. A case depends
//! on its number alone, so the test can make one that failed again.
//!
//! Every recipe is about lines. A line has a rate, which has a region, and it has parts.
//! Some recipes have a population too. What is calculated from them, how the files are
//! written and what is wrong with the records differ from case to case.
use crate::workbooks;
use arrow_array::{Array, ArrayRef, RecordBatch, StringArray};
use arrow_ipc::writer::{FileWriter, StreamWriter};
use arrow_schema::{DataType, Field as ArrowField, Schema, TimeUnit};
use parquet::{arrow::ArrowWriter, file::properties::WriterProperties};
use rusqlite::{Connection, params_from_iter, types::Value as Stored};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::Arc};

#[path = "random_populations.rs"]
mod random_populations;
#[path = "rare_recipes.rs"]
pub mod rare_recipes;

/// Numbers that look random and are the same in every run.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        let mut random = Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x2545_f491_4f6c_dd1d);
        (0..4).for_each(|_| _ = random.below(2));
        random
    }
    pub fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d);
        self.0 = self.0.wrapping_add(0x1405_7b7e_f767_814f);
        let mixed = (self.0 ^ (self.0 >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        ((mixed >> 33) % most as u64) as usize
    }
    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }
    fn pick<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// Stands for "one in so many" when it never happens.
const NEVER: usize = usize::MAX;

const KINDS: [&str; 6] = ["int64", "decimal", "string", "date", "boolean", "timestamp"];
const NUMBERS: [&str; 2] = ["int64", "decimal"];

/// How often the values of a case are unusual: one in this many.
#[derive(Clone, Copy)]
struct Style {
    missing: usize,
    /// Values that calculations can fail on.
    extreme: usize,
    /// Decimals whose sums and products take more than 64 bits.
    wide: usize,
    /// Texts that the files or the table have to write in a special way.
    special: usize,
}

/// The text of a value of `kind`, or None for one that is missing.
fn value(random: &mut Random, kind: &str, style: Style) -> Option<String> {
    if random.one_in(style.missing) {
        return None;
    }
    let extreme = random.one_in(style.extreme);
    let day = |random: &mut Random| {
        let (month, day) = (1 + random.below(6), 1 + random.below(28));
        format!("2024-{month:02}-{day:02}")
    };
    Some(match kind {
        "int64" if extreme => {
            let extremes = [
                "9223372036854775807",
                "-9223372036854775808",
                "4611686018427387904",
            ];
            random.pick(&extremes).into()
        }
        "int64" => (random.below(40) as i64 - 9).to_string(),
        "decimal" if extreme => {
            let extremes = [
                "999999999999999999",
                "-99999999999999.9999",
                "0.000000000000000001",
            ];
            random.pick(&extremes).into()
        }
        "decimal" if random.one_in(style.wide) => {
            let wide = [
                "123456789012345.678",
                "-98765432109876543.2",
                "0.123456789012345678",
            ];
            random.pick(&wide).into()
        }
        "decimal" => {
            let whole = random.below(300) as i64 - 60;
            match random.below(4) {
                0 => whole.to_string(),
                1 => format!("{whole}.{}", random.below(10)),
                2 => format!("{whole}.{:02}", random.below(100)),
                _ => random
                    .pick(&["0", "0.00", "1.50", "1.5", "-0.05", "12.345"])
                    .into(),
            }
        }
        "string" if random.one_in(style.special) => {
            let texts = [
                "ü",
                "a text of more than sixteen bytes",
                "with, a comma",
                "a \"quote\"",
                " spaced ",
                "=1+1",
                "\\N",
                "two\nlines",
                "\u{1f600}\tand\r",
            ];
            random.pick(&texts).into()
        }
        "string" => format!("{}{}", random.pick(&["a", "B", "name "]), random.below(12)),
        "date" => day(random),
        "boolean" => random.pick(&["true", "false"]).into(),
        _ => format!("{}T{:02}:04:05Z", day(random), random.below(24)),
    })
}

/// Where a source's files have the value of a field.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Record,
    /// Once, for all records of a JSON file.
    Document,
    /// In the line that has the part.
    Line,
}

#[derive(Clone)]
struct Field {
    name: String,
    kind: &'static str,
    nullable: bool,
    /// Whether each record has a value of its own, which can be added up. Of an output's
    /// column it says that no lookup gave it.
    owned: bool,
    place: Place,
}

/// A source, or an output that others read.
struct Table {
    id: &'static str,
    fields: Vec<Field>,
    /// How many of the first fields are its identity.
    keys: usize,
    rows: Vec<Vec<Option<String>>>,
    adapter: &'static str,
    /// Whether the records are in an array inside the JSON document.
    nested: bool,
    /// Whether each record is written in the line that it belongs to.
    in_lines: bool,
}

impl Table {
    fn names(&self, kinds: &[&str], owned: bool) -> Vec<(&str, &'static str)> {
        let fields = self.fields.iter();
        let fields = fields.filter(|field| kinds.contains(&field.kind) && (field.owned || !owned));
        fields
            .map(|field| (field.name.as_str(), field.kind))
            .collect()
    }
    fn has(&self, name: &str) -> bool {
        self.fields.iter().any(|field| field.name == name)
    }
    fn at(&self, name: &str) -> usize {
        let at = self.fields.iter().position(|field| field.name == name);
        at.unwrap()
    }
    fn new(id: &'static str, fields: Vec<Field>, rows: Vec<Vec<Option<String>>>) -> Self {
        Self {
            id,
            fields,
            keys: 1,
            rows,
            adapter: "json",
            nested: false,
            in_lines: false,
        }
    }
    /// An output with these columns.
    fn made(id: &'static str, columns: &[Column]) -> Self {
        let fields = columns.iter().map(|column| column.field.clone());
        Self::new(id, fields.collect(), Vec::new())
    }
    /// Read a field from elsewhere than its record. Its value is then one that others have
    /// too, so it cannot be added up.
    fn move_field(&mut self, name: &str, place: Place) {
        let at = self.at(name);
        self.fields[at].place = place;
        self.fields[at].owned = place == Place::Record;
    }
}

/// The `keys` of a source, then two fields of each kind that any calculation can read.
fn fields(keys: &[(&str, &'static str, bool)]) -> Vec<Field> {
    let field = |name: String, kind, nullable| Field {
        name,
        kind,
        nullable,
        owned: true,
        place: Place::Record,
    };
    let keys = keys.iter();
    let keys = keys.map(|&(name, kind, nullable)| field(name.into(), kind, nullable));
    let two = |kind: &'static str| (0..2).map(move |n| (format!("{kind}_{n}"), kind));
    let others = KINDS.into_iter().flat_map(two);
    keys.chain(others.map(|(name, kind)| field(name, kind, true)))
        .collect()
}

/// `count` records. `key` gives the cells that are not just any value.
fn rows(
    random: &mut Random,
    fields: &[Field],
    count: usize,
    style: Style,
    key: &mut dyn FnMut(&mut Random, usize, &str) -> Option<Option<String>>,
) -> Vec<Vec<Option<String>>> {
    let row = |at: usize| {
        let cells = fields.iter().map(|field| {
            key(random, at, &field.name).unwrap_or_else(|| {
                let always = Style {
                    missing: NEVER,
                    ..style
                };
                let style = if field.nullable { style } else { always };
                value(random, field.kind, style)
            })
        });
        cells.collect()
    };
    (0..count).map(row).collect()
}

/// What an expression can read: the fields of a record, those of the records that its
/// lookups find, and totals over its details.
struct Scope<'a> {
    /// The source of the fields and the lookups that lead to it. The first is the record
    /// itself.
    tables: Vec<(Vec<&'a str>, &'a Table)>,
    details: Vec<(&'a str, &'a Table)>,
    features: Vec<(&'a str, &'static str)>,
    /// Whether to read only what can be added up.
    owned: bool,
    /// Of literals.
    extreme: usize,
}

impl<'a> Scope<'a> {
    /// Only the record's own fields.
    fn own(table: &'a Table, extreme: usize) -> Self {
        Self {
            tables: vec![(Vec::new(), table)],
            details: Vec::new(),
            features: Vec::new(),
            owned: true,
            extreme,
        }
    }
}

fn read(source: &str, field: &str) -> Json {
    json!({"op": "field", "source": source, "field": field})
}

fn literal(random: &mut Random, kind: &str, extreme: usize) -> Json {
    let style = Style {
        missing: 12,
        extreme,
        wide: 60,
        special: 12,
    };
    let value = match (value(random, kind, style), kind) {
        (None, _) => json!({"kind": "null"}),
        (Some(text), "boolean") => json!({"kind": kind, "value": text == "true"}),
        (Some(text), _) => json!({"kind": kind, "value": text}),
    };
    json!({"op": "literal", "value": value})
}

/// An expression of `kind`.
fn expression(random: &mut Random, scope: &Scope<'_>, kind: &str, depth: usize) -> Json {
    if depth == 0 || random.one_in(5) {
        let features = scope.features.iter().filter(|feature| feature.1 == kind);
        let features: Vec<_> = features.collect();
        if random.one_in(5) {
            return literal(random, kind, scope.extreme);
        }
        if !features.is_empty() && random.one_in(6) {
            return json!({"op": "feature", "id": random.pick(&features).0});
        }
        let nth = match random.one_in(3) {
            true => random.below(scope.tables.len()),
            false => 0,
        };
        let (path, table) = &scope.tables[nth];
        let mut field = read(table.id, random.pick(&table.names(&[kind], scope.owned)).0);
        field["path"] = json!(path);
        return field;
    }
    if NUMBERS.contains(&kind) && !scope.details.is_empty() && random.one_in(4) {
        return total(random, scope, kind, depth);
    }
    let choice = random.below(13);
    let some_kind = random.pick(&KINDS);
    let comparable = random.pick(&["int64", "decimal", "string", "date", "timestamp"]);
    let (scale, small) = (random.below(5), random.below(7) as i64 - 3);
    let rounding = ["half_even", "toward_zero", "away_from_zero", "ceiling"];
    let rounding = random.pick(&rounding);
    let on_zero = match random.one_in(scope.extreme) {
        true => "error",
        false => "null",
    };
    let moment = random.pick(&["date", "timestamp"]);
    let zone = random.pick(&["UTC", "+10:00", "Australia/Melbourne"]);
    let mut of = |kind: &str| expression(random, scope, kind, depth - 1);
    let part_of_a_day = |op: &str, expr: Json| match moment {
        "date" => json!({"op": op, "expr": expr}),
        _ => json!({"op": op, "expr": expr, "timezone": zone}),
    };
    match (kind, choice) {
        (_, 0) => {
            json!({"op": "case", "condition": of("boolean"), "then": of(kind), "otherwise": of(kind)})
        }
        (_, 1) => json!({"op": "coalesce", "values": [of(kind), of(kind)]}),
        ("int64" | "decimal", 2 | 3) => json!({"op": "add", "left": of(kind), "right": of(kind)}),
        ("int64" | "decimal", 4) => {
            json!({"op": "subtract", "left": of(kind), "right": of(kind)})
        }
        ("int64" | "decimal", 5) => {
            json!({"op": "multiply", "left": of(kind), "right": of(kind)})
        }
        ("int64", 6) => {
            let op = ["year", "quarter", "month", "week", "day", "day_of_week"][scale];
            part_of_a_day(op, of(moment))
        }
        ("int64", 7) => json!({"op": "days_between", "start": of("date"), "end": of("date")}),
        ("int64", 8) => {
            json!({"op": "seconds_between", "start": of("timestamp"), "end": of("timestamp")})
        }
        ("int64", 9) => json!({"op": "hour", "expr": of("timestamp"), "timezone": zone}),
        ("int64", _) => {
            let whole = json!({"op": "quantize", "expr": of("decimal"), "scale": 0,
                "rounding": rounding});
            json!({"op": "cast", "data_type": {"kind": "int64"}, "expr": whole})
        }
        ("decimal", 6) => {
            json!({"op": "cast", "data_type": {"kind": "decimal"}, "expr": of("int64")})
        }
        ("decimal", 7..=9) => {
            let kind = if choice == 7 { "int64" } else { "decimal" };
            json!({"op": "divide", "left": of(kind), "right": of(kind), "scale": scale,
                "rounding": rounding, "on_zero": on_zero})
        }
        ("decimal", _) => {
            json!({"op": "quantize", "expr": of("decimal"), "scale": scale, "rounding": rounding})
        }
        ("string", 2 | 3) => {
            json!({"op": "join_text", "values": [of("string"), of(kind)], "separator": "-"})
        }
        ("string", 4) => json!({"op": "trim", "expr": of("string")}),
        ("string", 5) => json!({"op": "slice", "expr": of("string"), "start": small, "end": 3}),
        ("string", 6 | 7) => {
            json!({"op": "cast", "data_type": {"kind": "string"}, "expr": of(some_kind)})
        }
        ("string", 8) => json!({"op": "lower", "expr": of("string")}),
        ("string", 9) => {
            json!({"op": "part", "expr": of("string"), "separator": " ", "index": small})
        }
        ("string", 10) => {
            json!({"op": "replace", "expr": of("string"), "old": "a", "new": "\\N"})
        }
        ("string", 11) => {
            let side = ["start", "end"][scale % 2];
            json!({"op": "pad", "expr": of("string"), "length": 4 * scale + 1, "fill": "0",
                "side": side})
        }
        ("string", _) => json!({"op": "upper", "expr": of("string")}),
        ("date", 2..=4) => {
            let unit = ["year", "quarter", "month", "week", "day"][scale];
            json!({"op": "truncate", "unit": unit, "expr": of("date")})
        }
        ("date", 5 | 6) => json!({"op": "to_date", "expr": of("timestamp"), "timezone": zone}),
        ("date", 7) => json!({"op": "add_months", "expr": of("date"), "months": of("int64")}),
        ("date", _) => json!({"op": "add_days", "expr": of("date"), "days": of("int64")}),
        ("timestamp", 2..=4) => {
            json!({"op": "to_timestamp", "expr": of("date"), "timezone": zone})
        }
        ("timestamp", 5 | 6) => {
            let unit = ["year", "month", "day", "hour", "minute"][scale];
            json!({"op": "truncate", "unit": unit, "expr": of("timestamp"), "timezone": zone})
        }
        ("timestamp", _) => {
            json!({"op": "add_seconds", "expr": of("timestamp"), "seconds": of("int64")})
        }
        (_, 2 | 3) => json!({"op": "and", "left": of("boolean"), "right": of("boolean")}),
        (_, 4 | 5) => json!({"op": "or", "left": of("boolean"), "right": of("boolean")}),
        (_, 6) => json!({"op": "not", "expr": of("boolean")}),
        (_, 7) => json!({"op": "is_null", "expr": of(some_kind)}),
        (_, 8) => {
            let from = of("date");
            let days = json!({"op": "literal", "value": {"kind": "int64", "value": "40"}});
            let to = match on_zero {
                "error" => of("date"),
                _ => json!({"op": "add_days", "expr": from, "days": days}),
            };
            json!({"op": "valid_on", "date": of("date"), "valid_from": from, "valid_to": to})
        }
        _ => {
            let op = ["equal", "less", "less_equal", "less"][choice - 9];
            json!({"op": op, "left": of(comparable), "right": of(comparable)})
        }
    }
}

/// A total of `kind` over the details of a record.
fn total(random: &mut Random, scope: &Scope<'_>, kind: &str, depth: usize) -> Json {
    let (relationship, table) = random.pick(&scope.details);
    let own = Scope::own(table, scope.extreme);
    let function = match kind {
        "int64" => random.pick(&[
            "count_records",
            "count_non_null",
            "count_distinct",
            "sum",
            "max",
        ]),
        _ => random.pick(&["sum", "sum", "min", "max", "median", "percentile"]),
    };
    let mut total = json!({"op": "aggregate", "relationship": relationship, "function": function});
    let reduced = match function {
        "count_records" => None,
        "count_non_null" | "count_distinct" => Some(random.pick(&KINDS)),
        _ => Some(kind),
    };
    match reduced {
        Some(reduced) if random.one_in(3) => {
            total["expr"] = expression(random, &own, reduced, depth.min(2) - 1);
        }
        Some(reduced) => {
            total["field"] = random.pick(&table.names(&[reduced], true)).0.into();
        }
        None => {}
    }
    if let Some(statistic) = order_statistic(random, function) {
        total["order_statistic"] = statistic;
    }
    if random.one_in(3) {
        total["filter"] = expression(random, &own, "boolean", 1);
    }
    total
}

/// Which value a median or a percentile takes.
fn order_statistic(random: &mut Random, function: &str) -> Option<Json> {
    if !["median", "percentile"].contains(&function) {
        return None;
    }
    let interpolation = random.pick(&["lower", "higher", "linear"]);
    let mut taken = json!({"interpolation": interpolation, "scale": 3, "rounding": "half_even"});
    if function == "percentile" {
        let fraction = random.pick(&["0", "0.1", "0.75", "1"]);
        taken["fraction"] = json!({"kind": "decimal", "value": fraction});
    }
    Some(taken)
}

/// A column of an output.
#[derive(Clone)]
struct Column {
    field: Field,
    expr: Json,
}

impl Column {
    fn new(name: impl Into<String>, kind: &'static str, owned: bool, expr: Json) -> Self {
        let field = Field {
            name: name.into(),
            kind,
            nullable: true,
            owned,
            place: Place::Record,
        };
        Self { field, expr }
    }
    fn written(columns: &[Self]) -> Json {
        let columns = columns.iter();
        columns
            .map(|column| json!({"name": column.field.name, "expr": column.expr}))
            .collect()
    }
    /// Some of `columns`, read by an output of the rows of `source`.
    fn passed_on(
        random: &mut Random,
        source: &str,
        columns: &[Self],
        left_out: usize,
    ) -> Vec<Self> {
        let kept = columns.iter().filter(|_| !random.one_in(left_out));
        kept.map(|column| Self {
            field: column.field.clone(),
            expr: read(source, &column.field.name),
        })
        .collect()
    }
}

/// One case: a recipe, and the files and the policy it runs with.
pub struct Case {
    recipe: Json,
    files: BTreeMap<String, SourceText>,
    policy: Json,
    /// How the results are taken: written as files of one kind, or kept in memory.
    delivery: &'static str,
}

/// The files of a source.
#[derive(Clone)]
struct SourceText {
    /// The source that the files are named after, which can be another one.
    name: &'static str,
    adapter: &'static str,
    settings: Json,
    files: Vec<Vec<u8>>,
}

/// The records of a case.
struct Data {
    lines: Table,
    rates: Table,
    regions: Table,
    parts: Table,
    /// Whether a code has one rate for each part of the year.
    by_day: bool,
}

impl Data {
    fn new(random: &mut Random, style: Style) -> Self {
        let most = random.pick(&[0, 1, 30, 200, 600, 600, 600, 1500, 5000]);
        let count = match most {
            0 | 1 => most,
            most => 1 + random.below(most),
        };
        let codes = 1 + random.below(40);
        // Texts of up to 12 bytes are compared in another way than longer ones.
        let before = random.pick(&["C", "C", "code ", "a code of more than sixteen bytes "]);
        let code = |n: usize| Some(format!("{before}{n}"));

        let unknown = random.pick(&[NEVER, 50, 400]);
        let mut key = |random: &mut Random, at: usize, name: &str| match name {
            "id" => Some(Some(at.to_string())),
            "code" if random.one_in(unknown) => {
                Some(random.pick(&[None, Some("unknown".to_owned())]))
            }
            "code" => Some(code(random.below(codes))),
            _ => None,
        };
        let known = fields(&[
            ("id", "int64", false),
            ("code", "string", true),
            ("day", "date", false),
        ]);
        let all = rows(random, &known, count, style, &mut key);
        let lines = Table::new("lines", known, all);

        let by_day = random.one_in(3);
        let per_code = if by_day { 2 } else { 1 };
        // Some have a rate too many, so that a lookup finds several.
        let twice = random.pick(&[NEVER, NEVER, 30]);
        let mut key = |random: &mut Random, at: usize, name: &str| {
            let second = at % per_code == 1;
            Some(match name {
                "rate_id" => Some(at.to_string()),
                "code" if random.one_in(twice) => code(0),
                "code" => code(at / per_code),
                "region" => Some(format!("R{}", random.below(4))),
                "from_day" if second => Some("2024-03-01".into()),
                "from_day" => Some("2024-01-01".into()),
                "to_day" if by_day && !second => Some("2024-03-01".into()),
                "to_day" => Some("2025-01-01".into()),
                _ => return None,
            })
        };
        let known = fields(&[
            ("rate_id", "int64", false),
            ("code", "string", false),
            ("region", "string", true),
            ("from_day", "date", false),
            ("to_day", "date", true),
        ]);
        let mut all = rows(random, &known, codes * per_code, style, &mut key);
        if random.one_in(2) {
            // The last rates have no end.
            let ends = known.iter().position(|field| field.name == "to_day");
            for row in all.iter_mut().skip(per_code - 1).step_by(per_code) {
                row[ends.unwrap()] = None;
            }
        }
        let rates = Table::new("rates", known, all);

        let mut key = |_: &mut Random, at: usize, name: &str| {
            (name == "region").then(|| Some(format!("R{at}")))
        };
        let known = fields(&[("region", "string", false)]);
        let regions = random.pick(&[4, 4, 4, 3]);
        let all = rows(random, &known, regions, style, &mut key);
        let regions = Table::new("regions", known, all);

        // Some parts have no line.
        let orphans = random.pick(&[0, 0, count / 9]);
        let mut key = |random: &mut Random, at: usize, name: &str| match name {
            "part_id" => Some(Some(at.to_string())),
            "line" => Some(Some(random.below(count + orphans).to_string())),
            _ => None,
        };
        let known = fields(&[("part_id", "int64", false), ("line", "int64", true)]);
        let parts = random.below(count * 2 + 1);
        let all = rows(random, &known, parts, style, &mut key);
        let parts = Table::new("parts", known, all);
        let mut data = Self {
            lines,
            rates,
            regions,
            parts,
            by_day,
        };
        data.choose_files(random);
        data
    }

    /// Decide what files the records are in, and where in them.
    fn choose_files(&mut self, random: &mut Random) {
        let tables = [
            &mut self.lines,
            &mut self.rates,
            &mut self.regions,
            &mut self.parts,
        ];
        for table in tables {
            choose_file(random, table);
        }
        let (lines, parts) = (&self.lines, &mut self.parts);
        if ["json", "ndjson"].contains(&lines.adapter) && random.one_in(3) {
            parts.in_lines = true;
            (parts.adapter, parts.nested) = (lines.adapter, lines.nested);
            parts.move_field("line", Place::Line);
            parts.move_field("string_1", lines.fields[lines.at("string_1")].place);
            let line = parts.at("line");
            let line = |row: &Vec<Option<String>>| -> usize {
                row[line].as_ref().unwrap().parse().unwrap()
            };
            parts.rows.retain(|row| line(row) < lines.rows.len());
            parts.rows.sort_by_key(line);
        }
    }

    /// The relationships, and the lookups that lead from a line to a rate.
    fn relationships(&self, random: &mut Random) -> (Vec<Json>, Vec<&'static str>) {
        let relationship = |id: &str, from: &str, to: &str, keys: [&str; 2], many: &str| {
            json!({"id": id, "from": from, "to": to, "from_keys": [keys[0]],
                "to_keys": [keys[1]], "cardinality": many})
        };
        let mut rate = relationship("line_rate", "lines", "rates", ["code"; 2], "many_to_one");
        rate["strict"] = random.one_in(30).into();
        if self.by_day {
            rate["validity"] =
                json!({"date": "day", "valid_from": "from_day", "valid_to": "to_day"});
        }
        let region = ["region"; 2];
        let mut all = vec![
            rate,
            relationship("rate_region", "rates", "regions", region, "many_to_one"),
            relationship(
                "line_parts",
                "lines",
                "parts",
                ["id", "line"],
                "one_to_many",
            ),
        ];
        let mut lookups = vec!["line_rate"];
        if random.one_in(4) {
            // One of its keys is read through another lookup, and one is calculated.
            let mut second =
                relationship("second_rate", "lines", "rates", ["code"; 2], "many_to_one");
            let upper = |source: &str| json!({"op": "upper", "expr": read(source, "code")});
            second["from_keys"] = json!([upper("lines"), "line_rate.region"]);
            second["to_keys"] = json!([upper("rates"), "region"]);
            all.push(second);
            lookups.push("second_rate");
        }
        if random.one_in(4) {
            // Its keys are of any kind. Mostly none or several rates are found.
            let mut other =
                relationship("other_rate", "lines", "rates", ["code"; 2], "many_to_one");
            let kinds = [random.pick(&KINDS), random.pick(&KINDS)];
            let kinds = &kinds[random.below(2)..];
            let keys = |nth: usize| {
                let keys = kinds.iter().map(|kind| format!("{kind}_{nth}"));
                keys.collect::<Vec<_>>()
            };
            other["from_keys"] = json!(keys(0));
            other["to_keys"] = json!(keys(random.below(2)));
            all.push(other);
            lookups.push("other_rate");
        }
        if random.one_in(5) {
            // Two lines may not share a rate.
            let key = random.pick(&["id", "int64_0"]);
            let keys = [key, "rate_id"];
            all.push(relationship(
                "own_rate",
                "lines",
                "rates",
                keys,
                "one_to_one",
            ));
            lookups.push("own_rate");
        }
        (all, lookups)
    }
}

/// Decide what files the records of `table` are in, and where in them.
fn choose_file(random: &mut Random, table: &mut Table) {
    // Only a workbook of plain texts is read by column, so mostly those are workbooks.
    let plain = table.rows.iter().flatten().all(|cell| {
        let text = cell.as_deref().unwrap_or("ü");
        text.trim() == text
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" -.:".contains(&b))
    });
    let adapters = [
        "json", "json", "json", "ndjson", "csv", "csv", "csv", "parquet", "parquet", "arrow",
        "sqlite", "sqlite",
    ];
    table.adapter = match random.one_in(if plain { 3 } else { 30 }) {
        true => "xlsx",
        false => random.pick(&adapters),
    };
    table.nested = table.adapter == "json" && random.one_in(2);
    if table.nested && random.one_in(3) {
        table.move_field("string_1", Place::Document);
    }
}

/// The case with this number.
pub fn case(seed: u64) -> Case {
    let random = &mut Random::new(seed);
    // Mostly what a run can calculate, and some of what it cannot.
    let style = Style {
        missing: random.pick(&[4, 15, NEVER, NEVER]),
        extreme: random.pick(&[NEVER, NEVER, NEVER, NEVER, 20_000, 1000]),
        wide: random.pick(&[NEVER, NEVER, NEVER, 4]),
        special: random.pick(&[8, 200, NEVER, NEVER]),
    };
    let data = Data::new(random, style);
    let (mut relationships, lookups) = data.relationships(random);
    let mut scope = Scope {
        tables: vec![
            (Vec::new(), &data.lines),
            (vec!["line_rate", "rate_region"], &data.regions),
        ],
        details: vec![("line_parts", &data.parts)],
        features: Vec::new(),
        owned: false,
        extreme: style.extreme,
    };
    let rates = lookups.iter().map(|lookup| (vec![*lookup], &data.rates));
    scope.tables.extend(rates);
    let mut features = Vec::new();
    if random.one_in(3) {
        let expr = expression(random, &scope, "decimal", 2);
        features.push(json!({"id": "shared", "expr": expr}));
        scope.features.push(("shared", "decimal"));
    }
    let mut outputs = outputs(random, &scope, &data);
    let mut tables = vec![&data.lines, &data.rates, &data.regions, &data.parts];
    let populated = random.one_in(2);
    let populated = populated.then(|| random_populations::populated(random, style, &data));
    let (mut populations, mut capabilities) = (Vec::new(), Vec::new());
    if let Some(populated) = &populated {
        tables.push(&populated.targets);
        populations.push(&populated.population);
        capabilities.extend(["population", "allocation"]);
        relationships.extend_from_slice(&populated.relationships);
        outputs.extend_from_slice(&populated.outputs);
    }
    let mut files = BTreeMap::new();
    let mut sources = Vec::new();
    let of_lines = written(random, &data.lines, Some(&data.parts));
    for table in tables.iter().copied() {
        let text = match table.id == "lines" || table.in_lines {
            true => of_lines.clone(),
            false => written(random, table, None),
        };
        sources.push(declared(table));
        files.insert(table.id.to_owned(), text);
    }
    // Mostly all tables of a database are in one file.
    let stored: Vec<&Table> = tables
        .iter()
        .copied()
        .filter(|table| table.adapter == "sqlite")
        .collect();
    let of_file = if random.one_in(4) {
        1
    } else {
        stored.len().max(1)
    };
    for (nth, tables) in stored.chunks(of_file).enumerate() {
        let name = ["database", "second", "third", "fourth", "fifth"][nth];
        let bytes = database(random, tables);
        for table in tables {
            let file = files.get_mut(table.id).unwrap();
            (file.name, file.files) = (name, vec![bytes.clone()]);
        }
    }
    if random.one_in(8) {
        // Records with the same values are marked, and so are the lines that read them.
        let keys = random.pick(&[vec!["code", "day"], vec!["string_0", "int64_0"]]);
        sources[0]["unique"] = json!([{"id": "once", "keys": keys}]);
    }
    let evidence = [
        "problems",
        "problems",
        "problems",
        "problems",
        "full",
        "full_compact",
    ];
    let policy = json!({
        "evidence": random.pick(&evidence),
        "diagnostic_values": random.one_in(3),
        "placement": random.pick(&["local", "local", "prefer_source"]),
        "limits": {"batch_rows": random.pick(&[8192, 8192, 100, 7])},
    });
    // Nothing reads this. Without it, what follows is drawn differently, and the expected
    // results are of other cases.
    random.below(5);
    Case {
        recipe: json!({
            "format_version": "0.1", "name": "case", "required_capabilities": capabilities,
            "sources": sources, "populations": populations, "relationships": relationships,
            "features": features, "outputs": outputs,
        }),
        files,
        policy,
        delivery: random.pick(&["csv", "csv", "csv", "csv", "memory", "parquet", "arrow"]),
    }
}

/// Lines, summaries of them and of their summary, windows over them, and parts.
fn outputs(random: &mut Random, scope: &Scope<'_>, data: &Data) -> Vec<Json> {
    let mut outputs = Vec::new();
    let depth = 1 + random.below(3);
    let mut columns = vec![
        Column::new("id", "int64", true, read("lines", "id")),
        Column::new("code", "string", true, read("lines", "code")),
    ];
    for kind in KINDS {
        let expr = expression(random, scope, kind, depth);
        columns.push(Column::new(format!("any_{kind}"), kind, false, expr));
    }
    let mut amount = read("rates", "decimal_0");
    amount["path"] = json!(["line_rate"]);
    columns.push(Column::new(RATE_AMOUNT, "decimal", false, amount));
    // What a line has of its own can be added up.
    let own = Scope {
        details: vec![("line_parts", &data.parts)],
        ..Scope::own(&data.lines, scope.extreme)
    };
    for kind in ["int64", "decimal", "date", "string"] {
        let expr = expression(random, &own, kind, depth);
        let expr = json!({"op": "coalesce", "values": [read("lines", &format!("{kind}_0")), expr]});
        columns.push(Column::new(format!("own_{kind}"), kind, true, expr));
    }
    let eligibility = random
        .one_in(3)
        .then(|| expression(random, scope, "boolean", 2));
    let mut lines =
        json!({"id": "details", "anchor": "lines", "columns": Column::written(&columns)});
    let selects = |output: &mut Json| {
        if let Some(eligibility) = &eligibility {
            output["eligibility"] = eligibility.clone();
        }
    };
    selects(&mut lines);
    if random.one_in(4) {
        lines["filter"] = final_filter(random, "details");
    }
    outputs.push(lines);

    if random.one_in(2) {
        // A summary of the source, whose lines can be those of the output before it.
        let mut own = columns.clone();
        if random.one_in(3) {
            own.remove(2 + random.below(7));
        }
        let mut groups =
            json!({"id": "groups", "anchor": "lines", "columns": Column::written(&own)});
        selects(&mut groups);
        let made = summarise(random, &mut groups, &own, &data.lines);
        outputs.push(groups);
        if random.one_in(2) && !made.is_empty() {
            let own = Column::passed_on(random, "groups", &made, NEVER);
            let anchor = Table::made("groups", &made);
            let mut again =
                json!({"id": "again", "anchor": "groups", "columns": Column::written(&own)});
            summarise(random, &mut again, &own, &anchor);
            outputs.push(again);
        }
    }

    let made = Table::made("details", &columns);
    if random.one_in(2) {
        let own = Column::passed_on(random, "details", &columns, 6);
        let mut summary =
            json!({"id": "summary", "anchor": "details", "columns": Column::written(&own)});
        if !own.is_empty() {
            summarise(random, &mut summary, &own, &made);
            outputs.push(summary);
        }
    }
    if random.one_in(2) {
        let own = Column::passed_on(random, "details", &columns, 3);
        let (output, columns) = windowed(random, "windowed", &made, own);
        outputs.push(output);
        // What reads the windows: other windows, or groups.
        let made = Table::made("windowed", &columns);
        let own = Column::passed_on(random, "windowed", &columns, 4);
        if random.one_in(3) {
            outputs.push(windowed(random, "again_windowed", &made, own).0);
        } else if random.one_in(2) && !own.is_empty() {
            let mut last = json!({"id": "last", "anchor": "windowed",
                "columns": Column::written(&own)});
            summarise(random, &mut last, &own, &made);
            outputs.push(last);
        }
    }
    if random.one_in(6) {
        // The rates themselves.
        let of_rates = Scope {
            tables: vec![
                (Vec::new(), &data.rates),
                (vec!["rate_region"], &data.regions),
            ],
            details: Vec::new(),
            features: Vec::new(),
            owned: false,
            extreme: scope.extreme,
        };
        let id = read("rates", "rate_id");
        let mut columns = vec![Column::new("rate_id", "int64", true, id)];
        for kind in KINDS {
            let expr = expression(random, &of_rates, kind, 2);
            columns.push(Column::new(format!("rate_{kind}"), kind, false, expr));
        }
        outputs.push(
            json!({"id": "of_rates", "anchor": "rates", "columns": Column::written(&columns)}),
        );
    }
    if random.one_in(5) {
        // The rows of two outputs, one after another.
        let parts = Scope::own(&data.parts, scope.extreme);
        let kinds = ["int64", "string", "decimal"];
        for id in ["first_parts", "second_parts"] {
            let columns = kinds.map(|kind| {
                let expr = expression(random, &parts, kind, 2);
                // The first says of what type the column is.
                let own = read("parts", &format!("{kind}_0"));
                let expr = json!({"op": "coalesce", "values": [own, expr]});
                Column::new(format!("part_{kind}"), kind, true, expr)
            });
            outputs
                .push(json!({"id": id, "anchor": "parts", "columns": Column::written(&columns)}));
        }
        let columns = kinds.map(|kind| {
            let name = format!("part_{kind}");
            let expr = read("first_parts", &name);
            Column::new(name, kind, true, expr)
        });
        outputs.push(json!({"id": "stacked", "anchor": "first_parts",
            "stack": ["second_parts"], "columns": Column::written(&columns)}));
    }
    outputs
}

/// A final filter of the output `id`, which reads what a line has become.
fn final_filter(random: &mut Random, id: &str) -> Json {
    let column = random.pick(&["own_decimal", "any_boolean", "_status"]);
    let missing = json!({"op": "is_null", "expr": read(id, column)});
    match column {
        "own_decimal" => json!({"op": "not", "expr": missing}),
        "any_boolean" => read(id, column),
        _ => {
            let matched = json!({"op": "literal", "value": {"kind": "string", "value": "matched"}});
            json!({"op": "equal", "left": read(id, column), "right": matched})
        }
    }
}

/// A column that all lines of a code mostly have the same value in.
const RATE_AMOUNT: &str = "rate_amount";

/// An output that passes on the columns `own` of `read` and adds windows, and the columns it
/// has then.
fn windowed(
    random: &mut Random,
    id: &str,
    read: &Table,
    mut own: Vec<Column>,
) -> (Json, Vec<Column>) {
    let columns = Column::written(&own);
    let windows: Vec<Json> = (0..1 + random.below(4))
        .map(|nth| {
            let (window, kind) = window(random, format!("{id}_{nth}"), read);
            own.push(Column::new(format!("{id}_{nth}"), kind, false, Json::Null));
            window
        })
        .collect();
    let output = json!({"id": id, "anchor": read.id, "columns": columns, "windows": windows});
    (output, own)
}

/// Group `output`, which has the columns `own`, and give the columns its rows have.
fn summarise(
    random: &mut Random,
    output: &mut Json,
    own: &[Column],
    anchor: &Table,
) -> Vec<Column> {
    let id = output["id"].as_str().unwrap().to_owned();
    let table = Table::made("own", own);
    let count = random.pick(&[0, 1, 1, 2, 3, 6]);
    let mut by: Vec<&str> = Vec::new();
    if random.one_in(2) && table.has("code") {
        by.push("code");
    } else {
        for _ in 0..count {
            let field = &own[random.below(own.len())].field.name;
            if !by.contains(&field.as_str()) {
                by.push(field);
            }
        }
    }
    let keys = own
        .iter()
        .filter(|column| by.contains(&column.field.name.as_str()));
    let mut made: Vec<Column> = keys.cloned().collect();
    let mut measures = Vec::new();
    for nth in 0..1 + random.below(4) {
        let function = random.pick(&[
            "sum",
            "sum",
            "sum",
            "min",
            "max",
            "median",
            "percentile",
            "count_records",
            "count_non_null",
            "count_distinct",
        ]);
        let (kinds, owned): (&[&str], bool) = match function {
            "sum" | "median" | "percentile" => (&NUMBERS, true),
            "min" | "max" => (&["int64", "decimal", "date", "string"], true),
            _ => (&KINDS, false),
        };
        // A field of the record that the row is for, a column, or a calculation over one.
        let known = table.names(kinds, owned);
        let from_anchor = anchor.names(kinds, true);
        let (expr, kind) = match random.below(4) {
            0 if !from_anchor.is_empty() => {
                let (name, kind) = random.pick(&from_anchor);
                (read(anchor.id, name), kind)
            }
            _ if known.is_empty() => continue,
            1 => {
                let (name, kind) = random.pick(&known);
                let other = literal(random, kind, NEVER);
                let expr = match NUMBERS.contains(&kind) {
                    true => json!({"op": "add", "left": read(&id, name), "right": other}),
                    false => json!({"op": "coalesce", "values": [read(&id, name), other]}),
                };
                (expr, kind)
            }
            _ => {
                let (name, kind) = random.pick(&known);
                (read(&id, name), kind)
            }
        };
        let kind = match function {
            "median" | "percentile" => "decimal",
            "sum" | "min" | "max" => kind,
            _ => "int64",
        };
        let name = format!("{id}_{nth}");
        let mut measure = json!({"name": name, "function": function, "expr": expr});
        if let Some(statistic) = order_statistic(random, function) {
            measure["order_statistic"] = statistic;
        }
        let conditions = table.names(&["boolean"], false);
        if !conditions.is_empty() && random.one_in(4) {
            measure["filter"] = read(&id, random.pick(&conditions).0);
        }
        if !measures.is_empty() && random.one_in(6) {
            // Only the group's own columns read it.
            measure["hidden"] = true.into();
        } else {
            made.push(Column::new(name, kind, true, Json::Null));
        }
        measures.push(measure);
    }
    if by == ["code"] && table.has(RATE_AMOUNT) && random.one_in(3) {
        let name = format!("{id}_{RATE_AMOUNT}");
        let function = random.pick(&["min", "max"]);
        measures.push(json!({"name": name, "function": function, "context": true,
            "expr": read(&id, RATE_AMOUNT)}));
        made.push(Column::new(name, "decimal", false, Json::Null));
    }
    if measures.is_empty() {
        let expr = read(&id, &own[0].field.name);
        let name = format!("{id}_rows");
        measures.push(json!({"name": name, "function": "count_records", "expr": expr}));
        made.push(Column::new(name, "int64", true, Json::Null));
    }
    if random.one_in(3) {
        // It reads a measure of the group, and may decide whether the group stays.
        let measure = random.pick(&measures);
        let measure = read(&id, measure["name"].as_str().unwrap());
        let missing = json!({"op": "is_null", "expr": measure});
        output["computed"] = json!([{"name": "missing", "expr": missing}]);
        if random.one_in(2) {
            output["filter"] = json!({"op": "not", "expr": read(&id, "missing")});
        }
    }
    output["group_by"] = json!(by);
    output["aggregates"] = measures.into();
    made
}

/// A window over the rows of `made`, and the kind of its values.
fn window(random: &mut Random, name: String, made: &Table) -> (Json, &'static str) {
    let any = |random: &mut Random| random.pick(&made.fields).name;
    let function = random.pick(&[
        "row_number",
        "rank",
        "dense_rank",
        "lag",
        "lead",
        "running_sum",
        "running_min",
        "running_max",
        "running_count",
    ]);
    let mut order_by = vec![json!({"field": any(random), "descending": random.one_in(3)})];
    for another in ["id", "own_decimal", "any_date"] {
        if made.has(another) && order_by[0]["field"] != another && random.one_in(2) {
            order_by.push(json!({"field": another}));
        }
    }
    let mut window = json!({"name": name, "function": function, "order_by": order_by});
    let code = made.has("code").then_some("code".to_owned());
    match (random.below(4), code) {
        (0, _) => {}
        (1, Some(code)) => window["partition_by"] = json!([any(random), code]),
        (2, Some(code)) => window["partition_by"] = json!([code]),
        _ => window["partition_by"] = json!([any(random)]),
    }
    let numbers = made.names(&NUMBERS, false);
    let any = made.names(&KINDS, false);
    let value = match function {
        "running_sum" if !numbers.is_empty() => Some(random.pick(&numbers)),
        "lag" | "lead" | "running_min" | "running_max" => Some(random.pick(&any)),
        "running_count" if random.one_in(2) => Some(random.pick(&any)),
        "running_sum" => {
            window["function"] = "running_count".into();
            None
        }
        _ => None,
    };
    if let Some((name, _)) = value {
        window["value"] = name.into();
    }
    if ["lag", "lead"].contains(&function) && random.one_in(2) {
        window["offset"] = (1 + random.below(3)).into();
    }
    let kind = match (function, value) {
        ("running_count", _) | (_, None) => "int64",
        (_, Some((_, kind))) => kind,
    };
    (window, kind)
}

/// How the source of `table` is declared.
fn declared(table: &Table) -> Json {
    let mut projected = serde_json::Map::new();
    for field in &table.fields {
        let path = match (table.adapter, field.place) {
            ("csv" | "xlsx" | "sqlite", _) => field.name.clone(),
            (_, Place::Record) => format!("/{}", field.name),
            (_, Place::Document) => "/title".into(),
            (_, Place::Line) => "/id".into(),
        };
        let kind = json!({"kind": field.kind});
        let mut known = json!({"path": path, "data_type": kind, "nullable": field.nullable});
        if field.place == Place::Document {
            known["header"] = true.into();
        }
        projected.insert(field.name.clone(), known);
    }
    let keys = table.fields[..table.keys].iter().map(|field| &field.name);
    let keys: Vec<&String> = keys.collect();
    let mut source = json!({"id": table.id, "identity": keys, "grain": keys,
        "projection": {"fields": projected}});
    if ["json", "ndjson"].contains(&table.adapter) {
        source["projection"]["array"] = if table.nested { "/of/rows" } else { "" }.into();
    }
    if table.in_lines {
        source["projection"]["each"] = json!([{"path": "/parts", "inherit": ["line"]}]);
    }
    source
}

/// How the records of a JSON file are written.
struct Look {
    /// Members that no source reads, each with the number of the field it comes before.
    unread: Vec<(usize, String)>,
    /// What follows every comma.
    space: &'static str,
    /// One text in this many has escapes in it.
    escaped: usize,
    /// One record in this many has its members in another order.
    turned: usize,
}

impl Look {
    fn new(random: &mut Random, table: &Table) -> Self {
        let values = [
            "7",
            "-0.25",
            "null",
            "true",
            "\"short\"",
            "\"a, \\\"b\\\" and more than sixteen bytes\"",
            "[]",
            "{\"id\":1,\"of\":[{\"rows\":[]},2.5e3]}",
        ];
        let count = random.pick(&[0, 0, 3, 12]);
        let unread = (0..count).map(|nth| {
            let value = random.pick(&values);
            let member = format!("\"unread{nth}\":{value}");
            (random.below(table.fields.len()), member)
        });
        let unread = unread.collect();
        Self {
            unread,
            space: random.pick(&["", "", "", " "]),
            escaped: random.pick(&[NEVER, NEVER, 5]),
            turned: random.pick(&[NEVER, NEVER, NEVER, 9]),
        }
    }

    fn text(&self, random: &mut Random, text: &str) -> String {
        if !random.one_in(self.escaped) {
            return serde_json::to_string(text).unwrap();
        }
        let mut written = String::from("\"");
        for char in text.chars() {
            if random.one_in(2) {
                for unit in char.encode_utf16(&mut [0; 2]) {
                    written += &format!("\\u{unit:04x}");
                }
            } else {
                let quoted = serde_json::to_string(&char).unwrap();
                written += &quoted[1..quoted.len() - 1];
            }
        }
        written + "\""
    }

    /// A record of `table`. A missing value is null, or not there at all.
    fn record(
        &self,
        random: &mut Random,
        table: &Table,
        row: &[Option<String>],
        more: Option<String>,
    ) -> String {
        let mut members = Vec::new();
        for (at, (field, cell)) in table.fields.iter().zip(row).enumerate() {
            let unread = self.unread.iter().filter(|(before, _)| *before == at);
            members.extend(unread.map(|(_, member)| member.clone()));
            if field.place != Place::Record {
                continue;
            }
            let written = match (cell, field.kind) {
                (None, _) if random.one_in(3) => continue,
                (None, _) => "null".into(),
                (Some(text), "boolean" | "int64") => text.clone(),
                (Some(text), "decimal") if random.one_in(2) => text.clone(),
                (Some(text), _) => self.text(random, text),
            };
            members.push(format!("\"{}\":{written}", field.name));
        }
        members.extend(more);
        if random.one_in(self.turned) {
            let by = random.below(members.len());
            members.rotate_left(by);
        }
        format!("{{{}}}", members.join(&format!(",{}", self.space)))
    }
}

/// Write the records of `table` to files of its kind, and in each line the `parts` that
/// belong to it when they are in the files of the lines.
fn written(random: &mut Random, table: &Table, parts: Option<&Table>) -> SourceText {
    let parts = parts.filter(|parts| parts.in_lines);
    let mut of_line: Vec<Vec<usize>> = vec![Vec::new(); table.rows.len()];
    if let Some(parts) = parts {
        let line = parts.at("line");
        for (at, row) in parts.rows.iter().enumerate() {
            let line: usize = row[line].as_ref().unwrap().parse().unwrap();
            of_line[line].push(at);
        }
    }
    let look = Look::new(random, table);
    let look_of_parts = parts.map(|parts| Look::new(random, parts));
    let delimiter = random.pick(&[",", ",", ";"]);
    // Rows above the header of a workbook.
    let above = random.pick(&[0, 0, 2]);
    let settings = match table.adapter {
        "csv" => json!({"null_tokens": [""], "delimiter": delimiter}),
        "xlsx" => json!({"sheet": "Review", "header_row": above + 1}),
        "sqlite" => json!({"table": table.id}),
        _ => json!({}),
    };
    let count = random.pick(&[1, 1, 1, 2, 5]).min(table.rows.len().max(1));
    let mut files = Vec::new();
    for nth in 0..count {
        let at = |nth: usize| table.rows.len() * nth / count;
        let range = at(nth)..at(nth + 1);
        let rows = &table.rows[range.clone()];
        let records = |random: &mut Random, between: &str| {
            let records = rows.iter().zip(range.clone()).map(|(row, at)| {
                let more = parts.zip(look_of_parts.as_ref()).map(|(parts, look)| {
                    let inside = of_line[at].iter().map(|&part| &parts.rows[part]);
                    let inside = inside.map(|row| look.record(random, parts, row, None));
                    let inside: Vec<_> = inside.collect();
                    format!("\"parts\":[{}]", inside.join(","))
                });
                look.record(random, table, row, more)
            });
            records.collect::<Vec<_>>().join(between)
        };
        files.push(match table.adapter {
            "csv" => csv(random, table, rows, delimiter).into_bytes(),
            "xlsx" => workbook(random, table, rows, above),
            "parquet" | "arrow" => arrays(random, table, rows),
            // The database is made when all of its tables are known.
            "sqlite" => Vec::new(),
            "ndjson" => records(random, "\n").into_bytes(),
            _ if table.nested => {
                let title = random.pick(&[
                    "\"title\":\"a title\"",
                    "\"title\":\"the title of a document\"",
                    "\"title\":null",
                    "\"other\":7",
                ]);
                let rows = format!("\"of\":{{\"rows\":[{}]}}", records(random, ","));
                match random.one_in(2) {
                    true => format!("{{{title},{rows}}}"),
                    false => format!("{{{rows},{title}}}"),
                }
                .into_bytes()
            }
            _ => format!("[{}]", records(random, ",")).into_bytes(),
        });
    }
    SourceText {
        name: table.id,
        adapter: table.adapter,
        settings,
        files,
    }
}

fn csv(
    random: &mut Random,
    table: &Table,
    rows: &[Vec<Option<String>>],
    delimiter: &str,
) -> String {
    let names: Vec<_> = table.fields.iter().map(|f| f.name.as_str()).collect();
    let mut text = names.join(delimiter) + "\n";
    for row in rows {
        let cells = row.iter().map(|cell| {
            let cell = cell.as_deref().unwrap_or_default();
            let special = [delimiter, "\"", "\n", "\r"];
            let special = special.iter().any(|special| cell.contains(special));
            match special || !cell.is_empty() && random.one_in(40) {
                true => format!("\"{}\"", cell.replace('"', "\"\"")),
                false => cell.to_owned(),
            }
        });
        text += &cells.collect::<Vec<_>>().join(delimiter);
        text.push('\n');
    }
    text
}

/// A SQLite database with the records of each of `tables` in a table with its name.
fn database(random: &mut Random, tables: &[&Table]) -> Vec<u8> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("made.db");
    let conn = Connection::open(&path).unwrap();
    let size = random.pick(&[512, 4096, 4096, 65536]);
    conn.execute_batch(&format!("PRAGMA page_size = {size}; BEGIN"))
        .unwrap();
    for table in tables {
        let columns = table.fields.iter().map(|field| {
            let kinds = match field.kind {
                "int64" | "boolean" => ["INTEGER", ""],
                _ => ["TEXT", ""],
            };
            format!("\"{}\" {}", field.name, random.pick(&kinds))
        });
        let mut columns: Vec<_> = columns.collect();
        let mut ids: Vec<_> = table.rows.iter().map(|row| &row[0]).collect();
        ids.sort();
        ids.dedup();
        let has_key = table.keys == 1 && ids.len() == table.rows.len();
        if has_key && table.fields[0].kind == "int64" && random.one_in(2) {
            columns[0] = format!("\"{}\" INTEGER PRIMARY KEY", table.fields[0].name);
        }
        let create = format!("CREATE TABLE \"{}\" ({})", table.id, columns.join(", "));
        conn.execute_batch(&create).unwrap();
        let marks = vec!["?"; table.fields.len()].join(", ");
        let insert = format!("INSERT INTO \"{}\" VALUES ({marks})", table.id);
        let mut insert = conn.prepare(&insert).unwrap();
        // Whole decimals are numbers or texts.
        let numbers = random.one_in(2);
        for row in &table.rows {
            let values = row.iter().zip(&table.fields).map(|(cell, field)| {
                let Some(cell) = cell else {
                    return Stored::Null;
                };
                let number = match (field.kind, cell.as_str()) {
                    ("boolean", "false") => Some(0),
                    ("boolean", "true") => Some(1),
                    ("int64", _) => cell.parse().ok(),
                    ("decimal", _) if numbers => cell.parse().ok(),
                    _ => None,
                };
                number.map_or_else(|| Stored::Text(cell.clone()), Stored::Integer)
            });
            insert.execute(params_from_iter(values)).unwrap();
        }
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.close().unwrap();
    std::fs::read(&path).unwrap()
}

/// A Parquet or an Arrow file with the records, whose columns have types of their own or are
/// texts.
fn arrays(random: &mut Random, table: &Table, rows: &[Vec<Option<String>>]) -> Vec<u8> {
    let entries = |value| DataType::Dictionary(DataType::Int32.into(), Box::new(value));
    let columns = table.fields.iter().enumerate().map(|(at, field)| {
        let texts: StringArray = rows.iter().map(|row| row[at].as_deref()).collect();
        let kind = match field.kind {
            _ if random.one_in(4) => DataType::Utf8,
            "int64" => DataType::Int64,
            "decimal" => {
                // All values of a column have one scale.
                let texts = texts.iter().flatten();
                let digits = texts.map(|text| {
                    let (whole, part) = text.split_once('.').unwrap_or((text, ""));
                    (whole.trim_start_matches('-').len(), part.len())
                });
                let (whole, scale) = digits.fold((1, 0), |most, digits| {
                    (most.0.max(digits.0), most.1.max(digits.1))
                });
                match whole + scale {
                    precision @ ..=18 => DataType::Decimal64(precision as u8, scale as i8),
                    precision @ ..=38 => DataType::Decimal128(precision as u8, scale as i8),
                    _ => DataType::Utf8,
                }
            }
            "date" => DataType::Date32,
            "boolean" => DataType::Boolean,
            "timestamp" => DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            _ => random.pick(&[
                DataType::Utf8,
                DataType::LargeUtf8,
                DataType::Utf8View,
                entries(DataType::Utf8),
            ]),
        };
        let column = arrow_cast::cast(&texts, &kind).unwrap();
        assert_eq!(column.logical_null_count(), texts.null_count());
        let nullable = field.nullable || random.one_in(2);
        (ArrowField::new(&field.name, kind, nullable), column)
    });
    let (fields, columns): (Vec<ArrowField>, Vec<ArrayRef>) = columns.unzip();
    let schema = Arc::new(Schema::new(fields));
    let all = RecordBatch::try_new(Arc::clone(&schema), columns).unwrap();
    let step = random.pick(&[50, 300, 10_000]);
    let batches = (0..rows.len()).step_by(step);
    let batches = batches.map(|from| all.slice(from, step.min(rows.len() - from)));
    let mut file = Vec::new();
    if table.adapter == "parquet" {
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(random.pick(&[70, 1000, 10_000])))
            .set_dictionary_enabled(!random.one_in(3))
            .build();
        let mut writer = ArrowWriter::try_new(&mut file, schema, Some(properties)).unwrap();
        batches.for_each(|batch| writer.write(&batch).unwrap());
        writer.close().unwrap();
    } else if random.one_in(2) {
        let mut writer = FileWriter::try_new(&mut file, &schema).unwrap();
        batches.for_each(|batch| writer.write(&batch).unwrap());
        writer.finish().unwrap();
    } else {
        let mut writer = StreamWriter::try_new(&mut file, &schema).unwrap();
        batches.for_each(|batch| writer.write(&batch).unwrap());
        writer.finish().unwrap();
    }
    file
}

/// A workbook with the records as texts, below `above` other rows and the names. A missing
/// value has no cell.
fn workbook(
    random: &mut Random,
    table: &Table,
    rows: &[Vec<Option<String>>],
    above: usize,
) -> Vec<u8> {
    let title = vec![Some("a title".to_owned()); table.fields.len()];
    let header = table.fields.iter().map(|field| Some(field.name.clone()));
    let header: Vec<_> = header.collect();
    let before = std::iter::repeat_n(&title, above).chain([&header]);
    let mut text = String::new();
    for (number, row) in (1..).zip(before.chain(rows)) {
        text += &format!("<row r=\"{number}\">");
        for (cell, letter) in row.iter().zip('A'..='Z') {
            let Some(cell) = cell else { continue };
            let cell = cell.replace('&', "&amp;").replace('<', "&lt;");
            text +=
                &format!("<c r=\"{letter}{number}\" t=\"inlineStr\"><is><t>{cell}</t></is></c>");
        }
        text += "</row>";
    }
    let mut parts = workbooks::workbook_parts(&workbooks::sheet_xml(None, &text), false);
    if !random.one_in(10) {
        // A workbook with nothing but its sheet is read by column.
        for (_, part) in &mut parts {
            *part = part.replace("<workbookPr date1904=\"0\"/>", "");
        }
    }
    workbooks::package(&parts)
}

impl Case {
    /// A case with the usual policy, whose sources have these records in a JSON file each.
    fn of_records(recipe: Json, records: Vec<(&'static str, Vec<Json>)>) -> Self {
        let files = records.into_iter().map(|(name, records)| {
            let text = SourceText {
                name,
                adapter: "json",
                settings: json!({}),
                files: vec![Json::from(records).to_string().into_bytes()],
            };
            (name.to_owned(), text)
        });
        Self {
            recipe,
            files: files.collect(),
            policy: json!({"limits": {}}),
            delivery: "csv",
        }
    }

    /// Write the case into a folder of its own.
    pub fn write(&self, folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        let mut bindings = serde_json::Map::new();
        for (id, text) in &self.files {
            let mut paths = Vec::new();
            for (nth, bytes) in text.files.iter().enumerate() {
                let path = folder.join(format!("{}-{nth}.{}", text.name, text.adapter));
                std::fs::write(&path, bytes).unwrap();
                paths.push(path);
            }
            let binding =
                json!({"path": paths, "adapter": text.adapter, "settings": text.settings});
            bindings.insert(id.clone(), binding);
        }
        let parts = [
            ("recipe.json", &self.recipe),
            ("bindings.json", &bindings.into()),
            ("policy.json", &self.policy),
            ("delivery.json", &self.delivery.into()),
        ];
        for (name, part) in parts {
            let text = serde_json::to_vec_pretty(part).unwrap();
            std::fs::write(folder.join(name), text).unwrap();
        }
    }
}
