//! Rows of an output that later outputs read, by column: their values, what the few that
//! have something to say of themselves say, and what they were made from.
use super::super::{finished_rows::FinishedRows, status::RowStatus};
use super::details::line_at;
use super::notes::{Note, Notes};
use crate::admission::string_size;
use crate::columns::{At, Cell, Cells, Vector, csv};
use crate::held::HeldView;
use crate::model::*;
use crate::record::{FieldMap, FieldNames};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(in crate::engine) struct FinishedColumns<'a> {
    names: FieldNames,
    /// One for each name.
    columns: Vec<Vector>,
    rows: usize,
    notes: Notes,
    origin: Origin<'a>,
    /// What they count toward `limits.retained_bytes`: as much as the same rows held one
    /// after another.
    bytes: usize,
}

/// What rows were made from, which their references name.
pub(in crate::engine) enum Origin<'a> {
    /// Records of a source, at these positions.
    Records {
        source: Arc<str>,
        held: HeldView<'a>,
        records: At,
    },
    /// Groups of lines with these keys, in the order of their names.
    Groups {
        output: Arc<str>,
        keys: Vec<(String, Vector)>,
    },
    /// Rows of an output, from this one on.
    Rows {
        source: Arc<str>,
        rows: Arc<FinishedRows<'a>>,
        first: usize,
    },
}

impl Origin<'_> {
    /// The size that the locations of the first `rows` rows have as JSON strings together.
    fn location_sizes(&self, rows: usize) -> usize {
        match self {
            Self::Records { held, records, .. } => match (held.columns(), records) {
                (Some(table), At::From(first)) => {
                    table.places().location_sizes(*first..first + rows)
                }
                _ => {
                    let of = |row| held.at(line_at(records, row)).location_size();
                    (0..rows).map(of).sum()
                }
            },
            Self::Groups { keys, .. } => {
                // The keys are a JSON object, whose text stands in a JSON string.
                let fixed = 2 + 2 + keys.len().saturating_sub(1);
                let names = keys.iter().map(|(name, _)| text_in_text(name) + 1);
                let values = keys.iter().map(|(_, values)| plain_sizes(values, rows));
                rows * (fixed + names.sum::<usize>()) + values.sum::<usize>()
            }
            Self::Rows {
                rows: all, first, ..
            } => all.location_sizes(*first..first + rows),
        }
    }

    fn location(&self, row: usize) -> String {
        match self {
            Self::Records { held, records, .. } => {
                held.at(line_at(records, row)).location().into_owned()
            }
            Self::Groups { keys, .. } => {
                let keys = keys.iter().map(|(name, values)| {
                    let value = crate::adapters::plain_value(&values.cell(row).to_value());
                    (name.as_str(), value)
                });
                let keys: BTreeMap<&str, serde_json::Value> = keys.collect();
                serde_json::to_string(&keys).expect("a map of texts is JSON")
            }
            Self::Rows { rows, first, .. } => rows.at(first + row).location(),
        }
    }

    fn reference(&self, row: usize) -> SourceReference {
        match self {
            Self::Records {
                source,
                held,
                records,
            } => SourceReference {
                source: Arc::clone(source),
                ..held.at(line_at(records, row)).reference()
            },
            Self::Groups { output, .. } => SourceReference {
                source: Arc::clone(output),
                binding: Arc::clone(output),
                fingerprint: "".into(),
                location: self.location(row),
            },
            Self::Rows {
                source,
                rows,
                first,
            } => SourceReference {
                source: Arc::clone(source),
                ..rows.at(first + row).reference()
            },
        }
    }
}

/// The size that `text`, as a JSON string, has inside another JSON string.
fn text_in_text(text: &str) -> usize {
    let size = string_size(text) as usize;
    if size == text.len() + 2 {
        return size + 2;
    }
    let text = serde_json::to_string(text).expect("a text is JSON");
    string_size(&text) as usize - 2
}

/// The size that the first `rows` values have as plain JSON values inside a JSON string.
fn plain_sizes(values: &Vector, rows: usize) -> usize {
    let size = |value: Cell<'_>| match value {
        Cell::Null => 4,
        Cell::Boolean(value) => 5 - usize::from(value),
        Cell::String(text) | Cell::Timestamp(text) => text_in_text(text),
        // The other texts have nothing to escape.
        _ => usize::MAX,
    };
    let numbers = !matches!(
        values.column.cells,
        Cells::Boolean(_) | Cells::String(_) | Cells::Timestamp(_)
    );
    if numbers {
        let kind = values.kind_size();
        let missing = values
            .nulls(rows)
            .map_or(0, |nulls| nulls.iter().filter(|&&missing| missing).count());
        let typed = values.json_size(rows) - missing * csv::NULL_SIZE;
        let present = rows - missing;
        return typed - present * kind + present * 4 + missing * 4;
    }
    if values.is_one() {
        return rows * size(values.cell(0));
    }
    (0..rows).map(|row| size(values.cell(row))).sum()
}

impl<'a> FinishedColumns<'a> {
    pub(in crate::engine) fn new(
        names: &FieldNames,
        columns: Vec<Vector>,
        rows: usize,
        notes: Notes,
        origin: Origin<'a>,
    ) -> Self {
        debug_assert_eq!(names.len(), columns.len());
        // The values, the status, the reason and the location, as one JSON array for each row.
        let matched = r#"[,"matched",{"kind":"null"},]"#.len();
        let mut bytes = rows * matched
            + csv::maps_size(names.iter().map(String::as_str), rows)
            + columns.iter().map(|all| all.json_size(rows)).sum::<usize>()
            + origin.location_sizes(rows);
        let usual = RowStatus::Matched.as_str().len() + csv::NULL_SIZE;
        for (_, note) in notes.iter() {
            let reason = match &note.reason {
                Value::String { value } => {
                    r#"{"kind":"string","value":}"#.len() + string_size(value) as usize
                }
                _ => csv::NULL_SIZE,
            };
            bytes = bytes + note.status.as_str().len() + reason + note.cause_bytes() - usual;
        }
        Self {
            names: Arc::clone(names),
            columns,
            rows,
            notes,
            origin,
            bytes,
        }
    }

    pub(in crate::engine) fn len(&self) -> usize {
        self.rows
    }

    pub(in crate::engine) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(in crate::engine) fn columns(&self) -> &[Vector] {
        &self.columns
    }

    pub(in crate::engine) fn notes(&self) -> &Notes {
        &self.notes
    }

    pub(in crate::engine) fn note(&self, row: usize) -> &Note {
        self.notes.of(row)
    }

    pub(in crate::engine) fn value(&self, row: usize, name: &str) -> Value {
        let place = self.names.binary_search_by(|held| held.as_str().cmp(name));
        place.map_or(Value::Null, |at| self.columns[at].cell(row).to_value())
    }

    pub(in crate::engine) fn values(&self, row: usize) -> FieldMap<Value> {
        let values = self.columns.iter().map(|all| all.cell(row).to_value());
        FieldMap::from_values(Arc::clone(&self.names), values.collect())
    }

    pub(in crate::engine) fn reference(&self, row: usize) -> SourceReference {
        self.origin.reference(row)
    }

    pub(in crate::engine) fn location(&self, row: usize) -> String {
        self.origin.location(row)
    }

    pub(in crate::engine) fn location_sizes(&self, rows: std::ops::Range<usize>) -> usize {
        if rows == (0..self.rows) {
            return self.origin.location_sizes(self.rows);
        }
        rows.map(|row| string_size(&self.location(row)) as usize)
            .sum()
    }
}

/// The columns of every row of an output, and what the rows say.
pub(in crate::engine) struct JoinedColumns {
    pub(in crate::engine) names: FieldNames,
    pub(in crate::engine) columns: Vec<Vector>,
    pub(in crate::engine) rows: usize,
    pub(in crate::engine) notes: Notes,
}

impl JoinedColumns {
    /// The values of column `name`.
    pub(in crate::engine) fn column(&self, name: &str) -> Option<&Vector> {
        let place = self.names.binary_search_by(|held| held.as_str().cmp(name));
        place.ok().map(|at| &self.columns[at])
    }
}
