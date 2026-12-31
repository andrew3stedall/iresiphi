//! Tables drawn in small PDF files, and a recipe that reads their rows. Places are in points from
//! the top left of the page, as in what is read.
#![allow(dead_code)]
use super::support::{at, field, run};
use iresiphi::adapters::{SourceRead, inspect, read_sources_observed};
use iresiphi::{Contents, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::PathBuf, sync::atomic::AtomicBool};

/// A line of this thickness.
pub fn line(from: (f64, f64), to: (f64, f64)) -> String {
    let [a, b] = [from, to].map(|(x, down)| format!("{x} {}", 792.0 - down));
    format!("{a} m {b} l S ")
}

pub fn level(down: f64, from: f64, to: f64) -> String {
    line((from, down), (to, down))
}

pub fn upright(x: f64, from: f64, to: f64) -> String {
    line((x, from), (x, to))
}

/// Every line of a table with its columns between `xs` and its rows between `downs`.
pub fn grid(xs: &[f64], downs: &[f64]) -> String {
    let (left, right) = (xs[0], xs[xs.len() - 1]);
    let (top, bottom) = (downs[0], downs[downs.len() - 1]);
    let levels = downs.iter().map(|down| level(*down, left, right));
    levels
        .chain(xs.iter().map(|x| upright(*x, top, bottom)))
        .collect()
}

/// Texts, each with the left of its first letter and its baseline.
pub fn texts(texts: &[(i32, i32, &str)]) -> String {
    texts
        .iter()
        .map(|(x, down, text)| at(*x, *down, text))
        .collect()
}

pub const XS: [f64; 4] = [50.0, 150.0, 250.0, 350.0];
pub const DOWNS: [f64; 4] = [100.0, 120.0, 140.0, 160.0];

/// The text of a table with three columns and two rows below its names.
pub fn content() -> String {
    texts(&[
        (55, 114, "Item"),
        (155, 114, "Qty"),
        (255, 114, "Amount"),
        (55, 134, "Hex bolt"),
        (155, 134, "4"),
        (255, 134, "1,250.50"),
        (55, 154, "Washer"),
        (155, 154, "10"),
        (255, 154, "3.00"),
    ])
}

pub struct Tables {
    pub dir: tempfile::TempDir,
    pub fields: Vec<(&'static str, &'static str, bool)>,
    pub binding: Binding,
    pub policy: Policy,
}

impl Tables {
    /// The texts of these columns, each of which may be missing.
    pub fn new(bytes: &[u8], columns: &[&'static str]) -> Self {
        Self::files(&[bytes.to_vec()], columns)
    }

    pub fn files(files: &[Vec<u8>], columns: &[&'static str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = files.iter().enumerate().map(|(at, bytes)| {
            let path = root.join(format!("{at}.pdf"));
            std::fs::write(&path, bytes).unwrap();
            path
        });
        let paths: Vec<PathBuf> = paths.collect();
        let settings = json!({"mode": "table", "ocr": "never"});
        Self {
            dir,
            fields: columns.iter().map(|path| (*path, "string", true)).collect(),
            binding: Binding {
                path: paths.try_into().unwrap(),
                adapter: Adapter::Pdf,
                settings: serde_json::from_value(settings).unwrap(),
            },
            policy: Policy {
                allowed_read_roots: vec![root.clone()],
                allowed_output_roots: vec![root],
                evidence: Evidence::Full,
                ..Policy::default()
            },
        }
    }

    pub fn typed(mut self, fields: &[(&'static str, &'static str, bool)]) -> Self {
        self.fields = fields.to_vec();
        self
    }

    pub fn setting(mut self, key: &str, value: Json) -> Self {
        self.binding.settings.insert(key.into(), value);
        self
    }

    /// Fields `f0`, `f1` and so on, which read the columns, and `file`, `page`, `table` and `row`.
    pub fn recipe(&self) -> Recipe {
        let mut fields = serde_json::Map::new();
        let own = ["file", "page", "table", "row"];
        for name in own {
            fields.insert(name.into(), field(name, "int64", false));
        }
        let mut columns = Vec::new();
        for (at, (path, kind, nullable)) in self.fields.iter().enumerate() {
            fields.insert(format!("f{at}"), field(path, kind, *nullable));
            columns.push(json!({"name": format!("f{at}"),
                "expr": {"op":"field","source":"rows","field":format!("f{at}"),"path":[]}}));
        }
        columns.push(json!({"name": "row",
            "expr": {"op":"field","source":"rows","field":"row","path":[]}}));
        super::support::recipe(json!({
            "format_version":"0.1","name":"tables",
            "sources":[{"id":"rows","projection":{"fields":fields},"identity":own,"grain":own}],
            "outputs":[{"id":"out","anchor":"rows","columns":columns}]
        }))
    }

    pub fn bindings(&self) -> Bindings {
        BTreeMap::from([("rows".into(), self.binding.clone())])
    }

    pub fn run(&self) -> RunReport {
        run(&self.recipe(), &self.bindings(), &self.policy)
    }

    pub fn observed(&self) -> Result<(Vec<Row>, SourceRead)> {
        let never = AtomicBool::new(false);
        let (mut rows, mut reads) =
            read_sources_observed(&self.recipe(), &self.bindings(), &self.policy, &never)?;
        Ok((rows.remove("rows").unwrap(), reads.remove("rows").unwrap()))
    }

    pub fn read(&self) -> Result<Vec<Row>> {
        self.observed().map(|(rows, _)| rows)
    }

    /// The fields of each record as texts, with `-` for one that is missing.
    pub fn rows(&self) -> Vec<Vec<String>> {
        let rows = self.read().unwrap_or_else(|error| panic!("{error:?}"));
        let text = |row: &Row, at: usize| match &row.fields[format!("f{at}").as_str()] {
            Value::Null => "-".to_owned(),
            Value::String { value }
            | Value::Decimal { value }
            | Value::Int64 { value }
            | Value::Date { value } => value.to_string(),
            other => panic!("{other:?}"),
        };
        let fields = |row: &Row| (0..self.fields.len()).map(|at| text(row, at)).collect();
        rows.iter().map(fields).collect()
    }

    pub fn error(&self) -> Error {
        self.read().map(drop).expect_err("the read fails")
    }

    pub fn inspect(&self, key: &[&str]) -> Contents {
        let key: Vec<_> = key.iter().map(|name| (*name).to_owned()).collect();
        inspect(&self.binding, &key, &self.policy).unwrap()
    }
}

pub fn said(rows: &[&[&str]]) -> Vec<Vec<String>> {
    let owned = |row: &&[&str]| row.iter().map(|text| (*text).to_owned()).collect();
    rows.iter().map(owned).collect()
}

/// A table with merged cells. Order covers two rows of names, and Price two columns. A1 covers two
/// rows below them.
pub fn merged_content() -> String {
    let lines = [
        level(100.0, 50.0, 350.0),
        level(120.0, 150.0, 350.0),
        level(140.0, 50.0, 350.0),
        level(160.0, 150.0, 350.0),
        level(180.0, 50.0, 350.0),
        level(200.0, 50.0, 350.0),
        upright(50.0, 100.0, 200.0),
        upright(150.0, 100.0, 180.0),
        upright(250.0, 120.0, 200.0),
        upright(350.0, 100.0, 200.0),
    ];
    let texts = texts(&[
        (55, 124, "Order"),
        (155, 114, "Price"),
        (155, 134, "Unit"),
        (255, 134, "Total"),
        (55, 164, "A1"),
        (155, 154, "2.00"),
        (255, 154, "10.00"),
        (155, 174, "1.00"),
        (255, 174, "5.00"),
        (55, 194, "Subtotal A1"),
        (255, 194, "15.00"),
    ]);
    lines.concat() + &texts
}

pub fn merged() -> Vec<u8> {
    super::support::page(&merged_content())
}
