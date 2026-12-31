//! Leave out the rows of a file that are not records, such as totals, as its binding
//! declares.
use super::err;
use crate::model::*;
use serde_json::Value as Json;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The setting that names the rows, in the bindings of files that have columns.
pub(super) const LEAVE_OUT: &str = "leave_out";
/// The setting that names the row where a table ends.
pub(super) const STOP_AT: &str = "stop_at";

/// What the cells of one column hold in the rows to leave out.
#[derive(Default)]
struct Texts {
    equals: Vec<String>,
    starts_with: Vec<String>,
}

/// The declared rows to leave out: any row whose cell, in one of the columns of the
/// file named here, holds one of its texts.
#[derive(Default)]
pub(super) struct LeaveOut {
    columns: Vec<(String, Texts)>,
}

impl LeaveOut {
    /// A column maps to a text, to a list of them, or to `{"equals": ..., "starts_with":
    /// ...}` with either or both.
    pub(super) fn from_binding(binding: &Binding) -> Result<Self> {
        Self::from_setting(binding, LEAVE_OUT)
    }

    /// The rows where a table ends, which are said the same way. A blank cell says nothing of
    /// that, as every table has some.
    pub(super) fn stops(binding: &Binding) -> Result<Self> {
        let stops = Self::from_setting(binding, STOP_AT)?;
        let mut texts = stops.columns.iter().flat_map(|(_, texts)| &texts.equals);
        match texts.any(String::is_empty) {
            true => Err(err(
                "INVALID_BINDING",
                format!("{STOP_AT} needs texts that are not empty"),
            )),
            false => Ok(stops),
        }
    }

    fn from_setting(binding: &Binding, key: &str) -> Result<Self> {
        let invalid = |why: String| err("INVALID_BINDING", format!("{key}{why}"));
        let Some(declared) = binding.settings.get(key) else {
            return Ok(Self::default());
        };
        let declared = declared.as_object().ok_or_else(|| {
            invalid(" must map columns to texts, such as {\"Invoice\": \"Total\"}".into())
        })?;
        let mut columns = Vec::new();
        for (column, rule) in declared {
            let texts = |declared: &Json| {
                let texts = match declared {
                    Json::String(text) => vec![text.clone()],
                    Json::Array(texts) => {
                        let texts = texts.iter().map(|t| t.as_str().map(str::to_owned));
                        texts.collect::<Option<_>>().unwrap_or_default()
                    }
                    _ => vec![],
                };
                match texts.is_empty() {
                    true => Err(invalid(format!(
                        " of {column}: expected a text such as \"Total\", or a list of them"
                    ))),
                    false => Ok(texts),
                }
            };
            let mut found = Texts::default();
            match rule.as_object() {
                None => found.equals = texts(rule)?,
                Some(rules) => {
                    for (rule, declared) in rules {
                        match rule.as_str() {
                            "equals" => found.equals = texts(declared)?,
                            "starts_with" => found.starts_with = texts(declared)?,
                            _ => {
                                return Err(invalid(format!(
                                    " of {column}: there is no rule {rule}; the rules are equals and starts_with"
                                )));
                            }
                        }
                    }
                }
            }
            // Every text starts with the empty one.
            if found.starts_with.iter().any(String::is_empty) {
                return Err(invalid(format!(
                    " of {column}: starts_with needs a text that is not empty; to leave out rows where the cell is blank, use equals \"\""
                )));
            }
            columns.push((column.clone(), found));
        }
        Ok(Self { columns })
    }

    /// Whether there are no rules.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// The columns that the rules are about.
    pub(super) fn columns(&self) -> impl Iterator<Item = &str> {
        self.columns.iter().map(|(name, _)| name.as_str())
    }

    /// These rows in a file where `position` finds a column by its name.
    pub(super) fn locate(
        &self,
        position: impl Fn(&str) -> Option<usize>,
    ) -> Result<NotRecords<'_>> {
        let columns = self.columns.iter().map(|(name, texts)| {
            let position = position(name).ok_or_else(|| {
                err(
                    "INVALID_BINDING",
                    format!("{LEAVE_OUT} names {name}, which is not a column of the file"),
                )
                .with_remediation(
                    "Name the column as the file's header does. This can differ from the name of the field read from it.",
                )
            })?;
            Ok((position, texts))
        });
        Ok(NotRecords {
            columns: columns.collect::<Result<_>>()?,
            found: AtomicUsize::new(0),
        })
    }

    /// The rows in a sentence, for a person to read. None when there are none.
    pub(super) fn in_words(&self) -> Option<String> {
        let listed = |texts: &[String]| {
            let texts = texts.iter().map(|text| match text.as_str() {
                "" => "blank".to_owned(),
                text => format!("{text:?}"),
            });
            texts.collect::<Vec<_>>().join(" or ")
        };
        let columns = self.columns.iter().flat_map(|(name, texts)| {
            [("is", &texts.equals), ("starts with", &texts.starts_with)]
                .into_iter()
                .filter(|(_, texts)| !texts.is_empty())
                .map(move |(verb, texts)| format!("{name} {verb} {}", listed(texts)))
        });
        let columns = columns.collect::<Vec<_>>();
        (!columns.is_empty()).then(|| format!("Rows where {}", columns.join(", or ")))
    }
}

/// [`LeaveOut`] in one file, and how many such rows were found. Workers that decode
/// parts of the file share it.
pub(super) struct NotRecords<'a> {
    columns: Vec<(usize, &'a Texts)>,
    found: AtomicUsize,
}

impl NotRecords<'_> {
    /// Whether to leave out the row whose cells are `cell`, counting it if so. A cell the
    /// row does not have holds nothing, not even the empty text.
    pub(super) fn has<'c>(&self, cell: impl Fn(usize) -> Option<&'c str>) -> bool {
        let found = self.is_one(cell);
        if found {
            self.found.fetch_add(1, Ordering::Relaxed);
        }
        found
    }

    /// The same, without counting it.
    pub(super) fn is_one<'c>(&self, cell: impl Fn(usize) -> Option<&'c str>) -> bool {
        self.columns.iter().any(|(position, texts)| {
            cell(*position).is_some_and(|cell| {
                texts.equals.iter().any(|text| text == cell)
                    || texts.starts_with.iter().any(|text| cell.starts_with(text))
            })
        })
    }

    /// Whether one of the cells has a text that says so, and is not only blank. This counts
    /// nothing.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn has_text(&self, cell: impl Fn(usize) -> Option<String>) -> bool {
        self.columns.iter().any(|(position, texts)| {
            let mut own = texts.equals.iter().chain(&texts.starts_with);
            own.any(|text| !text.is_empty())
                && cell(*position).is_some_and(|cell| {
                    !cell.is_empty()
                        && (texts.equals.contains(&cell)
                            || texts.starts_with.iter().any(|text| cell.starts_with(text)))
                })
        })
    }

    /// The positions of the columns that say which rows these are.
    pub(super) fn positions(&self) -> impl Iterator<Item = usize> {
        self.columns.iter().map(|(position, _)| *position)
    }

    pub(super) fn found(self) -> usize {
        self.found.into_inner()
    }
}
