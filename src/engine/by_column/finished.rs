//! Rows of an output that later outputs read, by column: their values, what the few that
//! have something to say of themselves say, and what they were made from.
use super::super::{finished_rows::FinishedRows, status::RowStatus};
use super::details::line_at;
use super::notes::{Note, Notes};
use crate::admission::string_size;
use crate::columns::{At, Vector, csv};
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
    /// What they count toward `limits.retained_bytes`: the size of the rows as JSON.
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
            // A group is made from many records, so it has no file of its own.
            Self::Groups { output, keys } => {
                let keys = keys.iter().map(|(name, values)| {
                    let value = crate::adapters::plain_value(&values.cell(row).to_value());
                    (name.as_str(), value)
                });
                let keys: BTreeMap<&str, serde_json::Value> = keys.collect();
                SourceReference {
                    source: Arc::clone(output),
                    binding: Arc::clone(output),
                    fingerprint: "".into(),
                    location: serde_json::to_string(&keys).expect("a map of texts is JSON"),
                }
            }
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

impl<'a> FinishedColumns<'a> {
    pub(in crate::engine) fn new(
        names: &FieldNames,
        columns: Vec<Vector>,
        rows: usize,
        notes: Notes,
        origin: Origin<'a>,
    ) -> Self {
        debug_assert_eq!(names.len(), columns.len());
        // The values, the status and the reason, as one JSON array for each row.
        let matched = r#"[,"matched",{"kind":"null"}]"#.len();
        let mut bytes = rows * matched
            + csv::maps_size(names.iter().map(String::as_str), rows)
            + columns.iter().map(|all| all.json_size(rows)).sum::<usize>();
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

    pub(in crate::engine) fn values(&self, row: usize) -> FieldMap<Value> {
        let values = self.columns.iter().map(|all| all.cell(row).to_value());
        FieldMap::from_values(Arc::clone(&self.names), values.collect())
    }

    pub(in crate::engine) fn reference(&self, row: usize) -> SourceReference {
        self.origin.reference(row)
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
