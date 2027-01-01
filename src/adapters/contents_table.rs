//! Collect what one table of a file holds: its columns, whether a proposed key is unique,
//! and the rows that a recipe may have to leave out.
use super::{
    budgets::limit,
    readings::{Cell, Declared, Nearly, PLACES, Reader, Reading, Readings, Stored},
};
use crate::model::*;
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

/// One thing in a file that a source can be read from: a whole CSV file, a sheet, a
/// database table, or the records at one level of a JSON document.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TableContents {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    /// The named ranges and tables on a sheet, each of which a binding can name instead.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<String>,
    /// The arrays that lead to the records of a JSON level, from the outermost in. Each is
    /// a pointer from an element of the one before. Without any, the document is the record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arrays: Option<Vec<String>>,
    /// Where the tables of PDF files are that have these columns. Only the first 1,000.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub drawn: Vec<DrawnTable>,
    pub rows: usize,
    /// Rows that the binding says are not records. They are not counted in `rows`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_out: Option<usize>,
    pub columns: Vec<ColumnContents>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyContents>,
    pub notes: Vec<Note>,
}

/// A table that is drawn on a page.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DrawnTable {
    /// The numbers of its file, of its page in that, and of the table on the page, from 1.
    pub file: usize,
    pub page: usize,
    pub table: usize,
    /// How many it has, also of those with its headings.
    pub rows: usize,
    pub columns: usize,
    /// Its left, top, right and bottom edges, in the units of the binding.
    pub bbox: [String; 4],
}

/// What one column holds.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ColumnContents {
    /// The name that a field reads it by: a column name, or a pointer from the record.
    pub name: String,
    /// The types that read every value, the likeliest first. Several can fit.
    pub reads_as: Vec<Reading>,
    /// A type that reads most values, when only text reads all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nearly: Option<Nearly>,
    /// How many values are stored each way. Every value of a CSV or PDF file is text.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stored: BTreeMap<Stored, usize>,
    /// Rows where the column holds nothing.
    pub blank: usize,
    /// How many different values there are, as they are written.
    pub distinct: usize,
    /// The first few different values, where the policy allows `diagnostic_values`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<String>>,
}

/// Whether the proposed key tells the rows of a table apart.
#[derive(Debug, Clone, serde::Serialize)]
pub struct KeyContents {
    pub columns: Vec<String>,
    pub unique: bool,
    /// Rows where a column of the key holds nothing.
    pub blank: usize,
    /// Rows whose key an earlier row has.
    pub repeated: usize,
    /// Where the first of those rows are.
    pub places: Vec<String>,
}

/// Something about a table that a run would refuse or might misread.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Note {
    pub code: &'static str,
    pub message: String,
    pub remediation: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<String>,
}

/// The most columns of one file, so that objects with a key for each record cannot take
/// all memory.
const COLUMNS: usize = 10_000;
const SAMPLES: usize = 3;
const SAMPLE_CHARACTERS: usize = 80;

/// The start of a text, as an example of what is there.
pub(super) fn sample(text: &str) -> String {
    let mut sample: String = text.chars().take(SAMPLE_CHARACTERS).collect();
    if sample.len() < text.len() {
        sample.push('…');
    }
    sample
}

struct Column {
    name: String,
    readings: Readings,
    distinct: Distinct,
    samples: Vec<String>,
    /// The last file that has the column, and how many do.
    last_file: usize,
    files: usize,
}

/// Count different values by a hash of each. Two values have the same one about once in
/// 30 million columns of a million values.
#[derive(Default)]
struct Distinct {
    hashes: Vec<u64>,
    sorted: usize,
}

impl Distinct {
    fn add(&mut self, hash: u64) {
        self.hashes.push(hash);
        if self.hashes.len() >= 2 * self.sorted + 4096 {
            self.count();
        }
    }
    fn count(&mut self) -> usize {
        self.hashes.sort_unstable();
        self.hashes.dedup();
        self.sorted = self.hashes.len();
        self.sorted
    }
}

/// A column of the proposed key, as a table can have it.
#[derive(Clone)]
pub(super) enum KeyColumn {
    Own(String),
    /// A column of the table that surrounds this one at a place in [`Table::outer`].
    Outer(usize, String),
}

/// The proposed key of every row so far, as it is written. Which type reads a column is
/// known only after the last row, and decides which keys are equal.
#[derive(Default)]
struct Keys {
    /// The columns as they were asked for.
    names: Vec<String>,
    /// For each column of the key, where it may be. The first that exists is meant.
    columns: Vec<Vec<KeyColumn>>,
    text: String,
    /// The end in `text` of each row's place and then of each of its values.
    ends: Vec<usize>,
    stored: Vec<Option<Stored>>,
}

impl Keys {
    fn value(&self, at: usize) -> &str {
        let start = at.checked_sub(1).map_or(0, |before| self.ends[before]);
        &self.text[start..self.ends[at]]
    }
}

/// What is known of a table while its rows are read.
pub(super) struct Table {
    adapter: Adapter,
    pub(super) found: TableContents,
    columns: Vec<Column>,
    index: HashMap<String, usize>,
    keys: Keys,
    /// The tables that surround this one in a JSON document, from the outermost in.
    pub(super) outer: Vec<usize>,
    /// How many records of the table around this one have its array.
    pub(super) parents: usize,
    samples: bool,
    hasher: RandomState,
    totals: BTreeMap<(usize, String), Totals>,
    last: Option<LastRow>,
}

/// Rows that start with a word for a total in one column.
#[derive(Default)]
struct Totals {
    count: usize,
    places: Vec<String>,
    /// Whether the word is all that the cell holds.
    exact: bool,
}

/// The latest row, which is often a total.
struct LastRow {
    place: String,
    blank: Vec<usize>,
    total: bool,
}

/// One value of a row, with the column it is in. None is a column that holds nothing.
pub(super) type Cells<'a> = [(usize, Option<Cell<'a>>)];

impl Table {
    pub(super) fn new(
        found: TableContents,
        adapter: Adapter,
        policy: &Policy,
        names: &[String],
        key: Vec<Vec<KeyColumn>>,
    ) -> Self {
        Self {
            adapter,
            found,
            columns: Vec::new(),
            index: HashMap::new(),
            keys: Keys {
                names: names.to_vec(),
                columns: key,
                ..Keys::default()
            },
            outer: Vec::new(),
            parents: 0,
            samples: policy.diagnostic_values,
            hasher: RandomState::new(),
            totals: BTreeMap::new(),
            last: None,
        }
    }

    /// The position of the column `name`, which file `file` has.
    pub(super) fn column(&mut self, name: &str, file: usize, declared: &Declared) -> Result<usize> {
        let at = match self.index.get(name) {
            Some(at) => *at,
            None => {
                let at = self.columns.len();
                limit(at < COLUMNS, "columns of a file")?;
                self.index.insert(name.to_owned(), at);
                self.columns.push(Column {
                    name: name.to_owned(),
                    readings: Readings::new(self.adapter, declared, name),
                    distinct: Distinct::default(),
                    samples: Vec::new(),
                    last_file: 0,
                    files: 0,
                });
                at
            }
        };
        let column = &mut self.columns[at];
        if column.last_file != file {
            column.last_file = file;
            column.files += 1;
        }
        Ok(at)
    }

    pub(super) fn has_key(&self) -> bool {
        !self.keys.columns.is_empty()
    }

    /// Add a row at `place`. `outer` finds a value of a surrounding record by the place
    /// of its table in [`Table::outer`] and its column.
    pub(super) fn row<'a>(
        &mut self,
        cells: &Cells<'a>,
        outer: &dyn Fn(usize, &str) -> Option<Cell<'a>>,
        place: &dyn Fn() -> String,
    ) {
        self.found.rows += 1;
        for (at, cell) in cells {
            let Some(cell) = cell else { continue };
            let column = &mut self.columns[*at];
            column.readings.see(*cell, place);
            let hash = self.hasher.hash_one((cell.stored, cell.text));
            column.distinct.add(hash);
            if self.samples && column.samples.len() < SAMPLES {
                let sample = sample(cell.text);
                if !column.samples.contains(&sample) {
                    column.samples.push(sample);
                }
            }
        }
        if self.has_key() {
            self.keys.text.push_str(&place());
            self.keys.ends.push(self.keys.text.len());
            self.keys.stored.push(None);
            for column in self.keys.columns.iter().flatten() {
                let cell = match column {
                    KeyColumn::Own(name) => self.index.get(name).and_then(|wanted| {
                        let (_, cell) = cells.iter().find(|(at, _)| at == wanted)?;
                        *cell
                    }),
                    KeyColumn::Outer(table, name) => outer(*table, name),
                };
                self.keys.text.push_str(cell.map_or("", |cell| cell.text));
                self.keys.ends.push(self.keys.text.len());
                self.keys.stored.push(cell.map(|cell| cell.stored));
            }
        }
    }

    /// Look for a total in the row that was just added. It names itself, and leaves another
    /// column blank.
    pub(super) fn watch_for_total(&mut self, cells: &Cells<'_>, place: &dyn Fn() -> String) {
        let blank = cells.iter().filter(|(_, cell)| cell.is_none());
        let blank: Vec<usize> = blank.map(|(at, _)| *at).collect();
        let named = cells.iter().find_map(|(at, cell)| {
            let cell = cell.filter(|cell| cell.stored == Stored::Text && !blank.is_empty())?;
            Some((*at, cell.text, total_word(cell.text)?))
        });
        if let Some((at, text, word)) = named {
            let totals = self.totals.entry((at, word.to_owned())).or_insert(Totals {
                exact: true,
                ..Totals::default()
            });
            totals.count += 1;
            totals.exact &= text == word;
            if totals.places.len() < PLACES {
                totals.places.push(place());
            }
        }
        self.last = Some(LastRow {
            place: place(),
            blank,
            total: named.is_some(),
        });
    }

    pub(super) fn note(&mut self, note: Note) {
        self.found.notes.push(note);
    }

    fn blank(&self, column: &Column) -> usize {
        self.found.rows - column.readings.values().min(self.found.rows)
    }

    /// Note the rows that may be totals, the columns whose commas have two meanings, and
    /// the columns that are not in each of `files`.
    fn add_notes(&mut self, files: usize) {
        let mut notes = Vec::new();
        for ((at, word), totals) in &self.totals {
            let name = &self.columns[*at].name;
            let rule = match totals.exact {
                true => json!({ name: word }),
                false => json!({ name: {"starts_with": word} }),
            };
            notes.push(Note {
                code: "POSSIBLE_TOTAL",
                message: format!(
                    "{}: {name} starts with {word:?}, and another column is blank",
                    match totals.count {
                        1 => "1 row may be a total and not a record".into(),
                        count => format!("{count} rows may be totals and not records"),
                    }
                ),
                remediation: format!(
                    "To leave out such rows, say so in the binding: leave_out {rule}."
                ),
                places: totals.places.clone(),
            });
        }
        if let Some(last) = self
            .last
            .take()
            .filter(|last| !last.total && self.found.rows > 2)
        {
            // A column that only this row leaves blank.
            let only_here = |at: &&usize| self.blank(&self.columns[**at]) == 1;
            let odd: Vec<_> = last.blank.iter().filter(only_here).collect();
            if let Some(first) = odd.first()
                && odd.len() * 2 >= self.columns.len()
            {
                let name = &self.columns[**first].name;
                let rule = json!({ name: "" });
                notes.push(Note {
                    code: "POSSIBLE_TOTAL",
                    message: format!(
                        "the last row may be a total and not a record: it alone leaves {name} blank"
                    ),
                    remediation: format!(
                        "To leave out such rows, say so in the binding: leave_out {rule}."
                    ),
                    places: vec![last.place],
                });
            }
        }
        for column in &self.columns {
            if column.readings.mixed_percentages() {
                notes.push(Note {
                    code: "MIXED_PERCENTAGES",
                    message: format!("{} contains numbers with and without a percent sign", column.name),
                    remediation: "Check that numbers without the sign already represent fractions. With number_format {\"percent\":\"fraction\"}, 12.5% reads as 0.125 and 0.05 stays 0.05.".into(),
                    places: Vec::new(),
                });
            }
            if let Some(comma) = column.readings.unclear_comma() {
                notes.push(Note {
                    code: "AMBIGUOUS_NUMBER",
                    message: format!(
                        "a comma in {} can mark thousands or decimals, and the two readings differ by a factor of 1000",
                        column.name
                    ),
                    remediation: format!(
                        "Ask whoever sent the file which is right, and say so in the binding for the field that reads this column: its number_format is {} for thousands or {} for decimals.",
                        comma.thousands, comma.decimals
                    ),
                    places: comma.places.to_vec(),
                });
            }
        }
        // A pointer that is missing from a JSON file is a missing value, as it is from a
        // record.
        if !self.adapter.reads_json() {
            for column in self.columns.iter().filter(|column| column.files < files) {
                notes.push(Note {
                    code: "COLUMN_NOT_IN_EVERY_FILE",
                    message: format!(
                        "{} is in {} of the {files} files",
                        column.name, column.files
                    ),
                    remediation: "A run refuses a file without a column that the recipe reads."
                        .into(),
                    places: Vec::new(),
                });
            }
        }
        self.found.notes.extend(notes);
    }
}

/// Finish the report on every table. `outer` positions of a table are in `tables`.
pub(super) fn finish(mut tables: Vec<Table>, files: usize) -> Result<Vec<TableContents>> {
    for table in &mut tables {
        table.add_notes(files);
        let columns = table.columns.iter().map(|column| {
            let (reads_as, nearly) = column.readings.finish();
            let stored = match table.adapter {
                Adapter::Csv | Adapter::Pdf => BTreeMap::new(),
                _ => column.readings.stored().clone(),
            };
            ColumnContents {
                name: column.name.clone(),
                reads_as,
                nearly,
                stored,
                blank: table.blank(column),
                distinct: 0,
                samples: table.samples.then(|| column.samples.clone()),
            }
        });
        table.found.columns = columns.collect();
        for (found, column) in table.found.columns.iter_mut().zip(&mut table.columns) {
            found.distinct = column.distinct.count();
        }
    }
    for at in 0..tables.len() {
        let key = check_key(&tables, &tables[at])?;
        tables[at].found.key = key;
    }
    Ok(tables.into_iter().map(|table| table.found).collect())
}

/// Whether the proposed key is unique in `table`. None when it does not have every column
/// of it, or has none of its own.
fn check_key(tables: &[Table], table: &Table) -> Result<Option<KeyContents>> {
    let keys = &table.keys;
    if !table.has_key() {
        return Ok(None);
    }
    let mut columns = Vec::new();
    let mut own = false;
    let mut first = 1;
    for places in &keys.columns {
        let found = (first..).zip(places).find_map(|(at, place)| {
            let (of, name) = match place {
                KeyColumn::Own(name) => (table, name),
                KeyColumn::Outer(outer, name) => (&tables[table.outer[*outer]], name),
            };
            let column = &of.found.columns[*of.index.get(name)?];
            own |= matches!(place, KeyColumn::Own(_));
            // The columns of a key with no reading hold nothing, or nothing to compare.
            let reading = column.reads_as.first();
            Some((at, reading.map(|r| Reader::new(of.adapter, r))))
        });
        let Some(found) = found else { return Ok(None) };
        columns.push(found);
        first += places.len();
    }
    if !own {
        return Ok(None);
    }
    let width = first;
    let mut key = KeyContents {
        columns: keys.names.clone(),
        unique: false,
        blank: 0,
        repeated: 0,
        places: Vec::new(),
    };
    let mut seen = HashSet::new();
    for row in (0..keys.ends.len()).step_by(width) {
        let values = columns.iter().map(|(at, reader)| {
            let stored = keys.stored[row + at]?;
            let text = keys.value(row + at);
            let cell = Cell { stored, text };
            Some(match reader {
                Some(reader) => reader.value(cell),
                None => Value::String { value: text.into() },
            })
        });
        let Some(values) = values.collect::<Option<Vec<_>>>() else {
            key.blank += 1;
            continue;
        };
        let Some(text) = crate::scalar::canonical_key(&values)? else {
            key.blank += 1;
            continue;
        };
        if !seen.insert(text) {
            key.repeated += 1;
            if key.places.len() < PLACES {
                key.places.push(keys.value(row).to_owned());
            }
        }
    }
    key.unique = key.blank == 0 && key.repeated == 0;
    Ok(Some(key))
}

pub(super) fn rows(count: usize) -> String {
    match count {
        1 => "1 row".into(),
        _ => format!("{count} rows"),
    }
}

/// The word for a total that `text` starts with, with any space before it.
fn total_word(text: &str) -> Option<&str> {
    const WORDS: [&str; 7] = [
        "grand totals",
        "grand total",
        "sub-total",
        "sub total",
        "subtotal",
        "totals",
        "total",
    ];
    let word = text.trim_start();
    let before = text.len() - word.len();
    WORDS.iter().find_map(|known| {
        let (start, rest) = word.split_at_checked(known.len())?;
        let whole = !rest.starts_with(|c: char| c.is_alphanumeric());
        (whole && start.eq_ignore_ascii_case(known)).then(|| &text[..before + known.len()])
    })
}
