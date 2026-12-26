//! Keep the records of a source by column when a database server gives them one after another.
//! Files are read into columns directly.
use super::{
    budgets::{check_held, limit},
    err,
    values::projected_names,
};
use crate::columns::{
    Cell, Column, FilePlaces, FileReference, Filling, Form, NOWHERE, Places, Steps, Table,
};
use crate::model::*;
use crate::record::FieldNames;
use serde_json::Value as Json;

/// How many records are added between two looks at the memory they take.
const LOOK_EVERY: usize = 1024;

/// The columns of a source that is being read.
pub(super) struct ColumnCollector<'a> {
    names: FieldNames,
    columns: Vec<Filling>,
    /// What locations start with up to their last number, and how many records after each
    /// other share that.
    starts: Vec<(SourceReference, FilePlaces)>,
    rows: usize,
    limits: &'a Limits,
}

/// A record of a kind that no reader gives.
pub(super) fn does_not_fit() -> Error {
    err(
        "INTERNAL_ERROR",
        "a decoded record does not fit its columns",
    )
}

impl<'a> ColumnCollector<'a> {
    pub(super) fn new(source: &Source, limits: &'a Limits) -> Self {
        let fields = source.projection.fields.values();
        let columns: Vec<_> = fields.map(|field| Filling::new(&field.data_type)).collect();
        Self {
            names: projected_names(source),
            columns,
            starts: Vec::new(),
            rows: 0,
            limits,
        }
    }

    /// How many records it has.
    pub(super) fn count(&self) -> usize {
        self.rows
    }

    /// Say what identifies the content of every record, when that is only known now.
    pub(super) fn set_fingerprint(&mut self, fingerprint: &str) {
        let fingerprint: std::sync::Arc<str> = fingerprint.into();
        for (start, _) in &mut self.starts {
            start.fingerprint = std::sync::Arc::clone(&fingerprint);
        }
    }

    /// Add the value of the field at `at`, which the source writes as `raw`.
    fn add(&mut self, at: usize, value: &Value, raw: &Json) -> Option<()> {
        let value = Cell::of(value)?;
        let number;
        let (text, form) = match raw {
            Json::Null => (None, Form::Null),
            Json::String(text) => (Some(text.as_str()), Form::Text),
            Json::Bool(raw) => (Some(if *raw { "true" } else { "false" }), Form::Boolean),
            Json::Number(raw) => {
                number = raw.to_string();
                let form = match value {
                    Cell::Boolean(_) => Form::Bit,
                    _ => Form::Number,
                };
                (Some(number.as_str()), form)
            }
            Json::Array(_) | Json::Object(_) => return None,
        };
        let column = &mut self.columns[at];
        match value {
            Cell::Null => column.push_missing(text),
            _ => column.push_cell(value, text?, form, None)?,
        }
        Some(())
    }

    /// Add the next record.
    pub(super) fn push(&mut self, row: Row) -> Result<()> {
        limit(self.rows < self.limits.lookup_rows, "source row count")?;
        // The position of a record has to fit in 32 bits, with one to spare for none.
        limit(self.rows < NOWHERE as usize, "more than 4294967294 records")?;
        self.add_place(&row.reference).ok_or_else(does_not_fit)?;
        let values = row.fields.values().zip(row.raw.values());
        for (at, (value, raw)) in values.enumerate() {
            self.add(at, value, raw).ok_or_else(|| match raw {
                Json::String(text) if text.len() >= 16 << 20 => {
                    err("RESOURCE_LIMIT", "a text of 16 MiB or more")
                }
                _ => does_not_fit(),
            })?;
        }
        self.rows += 1;
        if self.rows.is_multiple_of(LOOK_EVERY) {
            self.check_memory()?;
        }
        Ok(())
    }

    /// Note where the next record is.
    fn add_place(&mut self, reference: &SourceReference) -> Option<()> {
        let location = &reference.location;
        let digits = location.bytes().rev().take_while(u8::is_ascii_digit);
        let (before, number) = location.split_at(location.len() - digits.count());
        let same = self.starts.last().is_some_and(|(start, _)| {
            start.location == before && start.fingerprint == reference.fingerprint
        });
        if !same {
            let start = SourceReference {
                location: before.to_owned(),
                ..reference.clone()
            };
            let places = FilePlaces {
                file: self.starts.len(),
                ..FilePlaces::default()
            };
            self.starts.push((start, places));
        }
        let (_, places) = self.starts.last_mut()?;
        // A document that is one record has no number.
        if !number.is_empty() {
            places.numbered.push(places.rows, number.parse().ok()?);
        }
        places.rows += 1;
        Some(())
    }

    /// Fail when the records take more memory than a run may hold.
    fn check_memory(&self) -> Result<()> {
        let columns = self.columns.iter().map(Filling::held_bytes);
        let starts = self.starts.len() * size_of::<(SourceReference, FilePlaces)>();
        check_held(columns.sum::<usize>() + starts, self.limits.retained_bytes)
    }

    /// All records.
    pub(super) fn finish(self) -> Result<Table> {
        self.check_memory()?;
        let numbered = self
            .starts
            .iter()
            .any(|(_, places)| places.numbered.held_bytes() > 0);
        let (mut files, mut parts) = (Vec::new(), Vec::new());
        for (start, places) in self.starts {
            files.push(FileReference::from(start));
            parts.push(places);
        }
        let steps = Steps {
            before: if numbered {
                vec![String::new()]
            } else {
                vec![]
            },
            first: 0,
            is_signed: false,
        };
        let columns = self.columns.into_iter();
        let columns = columns.map(|column| Column::join(vec![column], Vec::new()));
        let places = Places::new(steps, files, vec![parts]);
        Ok(Table::new(self.names, columns.collect(), self.rows, places))
    }
}

/// `rows` by column as a reader would give them, for a test of what reads them. The source
/// writes every value as the text of it.
#[cfg(test)]
pub(crate) fn in_columns(rows: &[Row]) -> crate::held::HeldRows {
    let fields = rows[0].fields.keys().map(|name| {
        let values = rows.iter().map(|row| &row.fields[name]);
        let kind = values.clone().find_map(|value| match value {
            Value::Null => None,
            Value::String { .. } => Some(Type::String),
            Value::Int64 { .. } => Some(Type::Int64),
            Value::Decimal { .. } => Some(Type::Decimal),
            Value::Date { .. } => Some(Type::Date),
            Value::Timestamp { .. } => Some(Type::Timestamp),
            Value::Boolean { .. } => Some(Type::Boolean),
        });
        let columns = Filling::new(&kind.unwrap_or(Type::String));
        (name.clone(), columns)
    });
    let (names, columns): (Vec<String>, Vec<Filling>) = fields.unzip();
    let limits = Limits::default();
    let mut collector = ColumnCollector {
        names: std::sync::Arc::new(names),
        columns,
        starts: Vec::new(),
        rows: 0,
        limits: &limits,
    };
    for row in rows {
        let raw = row.fields.values().map(|value| match value {
            Value::Null => Json::Null,
            Value::Boolean { value } => (*value).into(),
            Value::String { value }
            | Value::Int64 { value }
            | Value::Decimal { value }
            | Value::Date { value }
            | Value::Timestamp { value } => value.as_str().into(),
        });
        let names = row.fields.keys().cloned();
        let raw = names.zip(raw).collect();
        let row = Row { raw, ..row.clone() };
        collector.push(row).unwrap();
    }
    let table = std::sync::Arc::new(collector.finish().unwrap());
    crate::held::HeldRows::Columns(crate::held::ColumnRows::new(table))
}
