//! The records a run holds of one source. They are whole when the run reads them from
//! memory, and only keys when it reads the records again from their file or from disk.
//!
//! A run holds the keys of every record for as long as it lasts. A map and several
//! texts for each would take more memory than the file, so a [`KeyTable`] writes them
//! one after another in shared buffers and reads a value where it stands.
use crate::model::*;
use crate::record::{FieldMap, FieldNames};
use std::borrow::Cow;

/// Key records that share one buffer. Filling buffers of this size never moves the
/// records before them, so that a table needs no room to grow in.
const BLOCK_ROWS: usize = 1024;

/// Every record the run holds of one source, in source order.
#[derive(Debug, Clone)]
pub(crate) enum HeldRows {
    Whole(Vec<Row>),
    Keys(KeyTable),
}

impl HeldRows {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Whole(rows) => rows.len(),
            Self::Keys(keys) => keys.len(),
        }
    }

    /// Record `index`.
    pub(crate) fn at(&self, index: usize) -> Held<'_> {
        match self {
            Self::Whole(rows) => Held::Whole(&rows[index]),
            Self::Keys(keys) => Held::Keys(keys.at(index)),
        }
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = Held<'_>> {
        (0..self.len()).map(|index| self.at(index))
    }

    /// The fields `names`, to read together from many records.
    pub(crate) fn fields<'n>(&self, names: impl IntoIterator<Item = &'n str>) -> Fields<'n> {
        let names: Vec<&str> = names.into_iter().collect();
        let mut stored = Vec::new();
        if let Self::Keys(keys) = self {
            for (nth, name) in names.iter().enumerate() {
                stored.extend(keys.position(name).map(|position| (position, nth)));
            }
            stored.sort_unstable();
        }
        Fields { names, stored }
    }

    /// The records of a source that is held whole.
    pub(crate) fn whole(&self) -> &[Row] {
        match self {
            Self::Whole(rows) => rows,
            Self::Keys(_) => panic!("only the keys of these records are held"),
        }
    }

    pub(crate) fn into_whole(self) -> Vec<Row> {
        match self {
            Self::Whole(rows) => rows,
            Self::Keys(keys) => (0..keys.len()).map(|i| keys.at(i).to_row()).collect(),
        }
    }
}

/// Fields that are read together, in the order they were asked for.
pub(crate) struct Fields<'n> {
    names: Vec<&'n str>,
    /// For key records, where each field is stored and which one it is. A key record is
    /// read from its start, so they are in stored order.
    stored: Vec<(usize, usize)>,
}

/// The values of some fields of one record.
pub(crate) type Values<'a> = smallvec::SmallVec<[ValueRef<'a>; 4]>;

/// One held record.
#[derive(Clone, Copy)]
pub(crate) enum Held<'a> {
    Whole(&'a Row),
    Keys(KeyRecord<'a>),
}

impl<'a> Held<'a> {
    /// The value of field `name`, null when the record does not hold it.
    pub(crate) fn value(self, name: &str) -> ValueRef<'a> {
        match self {
            Self::Whole(row) => row.fields.get(name).map_or(ValueRef::Null, ValueRef::from),
            Self::Keys(record) => record.value(name),
        }
    }

    /// The values of `fields`, which its source gave. A field the record does not hold
    /// is null.
    pub(crate) fn values(self, fields: &Fields<'_>) -> Values<'a> {
        match self {
            Self::Whole(_) => fields.names.iter().map(|name| self.value(name)).collect(),
            Self::Keys(record) => {
                let mut values = smallvec::smallvec![ValueRef::Null; fields.names.len()];
                let wanted = fields.stored.iter().map(|(position, _)| *position);
                let read = crate::spill::key_values_at(record.bytes, wanted);
                for (value, (_, nth)) in read.zip(&fields.stored) {
                    values[*nth] = value;
                }
                values
            }
        }
    }

    pub(crate) fn reference(self) -> SourceReference {
        match self {
            Self::Whole(row) => row.reference.clone(),
            Self::Keys(record) => record.reference(),
        }
    }

    /// A reference to the same file. Its location is not the record's.
    pub(crate) fn file(self) -> &'a SourceReference {
        match self {
            Self::Whole(row) => &row.reference,
            Self::Keys(record) => record.table.file_of(record.index),
        }
    }

    pub(crate) fn location(self) -> &'a str {
        match self {
            Self::Whole(row) => &row.reference.location,
            Self::Keys(record) => record.location(),
        }
    }

    /// The record as a row of its own. A key record has no original values.
    pub(crate) fn row(self) -> Cow<'a, Row> {
        match self {
            Self::Whole(row) => Cow::Borrowed(row),
            Self::Keys(record) => Cow::Owned(record.to_row()),
        }
    }

    /// What [`crate::admission::row_json_size`] gives for [`Held::row`].
    pub(crate) fn json_size(self) -> usize {
        match self {
            Self::Whole(row) => crate::admission::row_json_size(row),
            Self::Keys(record) => {
                crate::admission::key_json_size(record.fields(), self.file(), record.location())
            }
        }
    }
}

/// The key fields and the reference of each record of a source.
#[derive(Debug, Clone)]
pub(crate) struct KeyTable {
    names: FieldNames,
    /// What the references of the records of one file share, and the position of its
    /// first record.
    files: Vec<(usize, SourceReference)>,
    blocks: Vec<Block>,
}

/// Up to [`BLOCK_ROWS`] records, each in the form [`crate::spill::encode_key`] gives.
#[derive(Debug, Clone)]
struct Block {
    bytes: Vec<u8>,
    /// Where each record ends.
    ends: Vec<u32>,
}

impl KeyTable {
    /// An empty table of records that keep the fields `names`.
    pub(crate) fn new(names: FieldNames) -> Self {
        Self {
            names,
            files: Vec::new(),
            blocks: Vec::new(),
        }
    }

    pub(crate) fn names(&self) -> &FieldNames {
        &self.names
    }

    pub(crate) fn len(&self) -> usize {
        match self.blocks.split_last() {
            Some((last, full)) => full.len() * BLOCK_ROWS + last.ends.len(),
            None => 0,
        }
    }

    /// Add a record in the form [`crate::spill::encode_key`] gives. `reference` says
    /// which file it is from.
    pub(crate) fn push(&mut self, encoded: &[u8], reference: &SourceReference) -> Result<()> {
        let index = self.len();
        let same_file = self.files.last().is_some_and(|(_, file)| {
            file.fingerprint == reference.fingerprint
                && file.binding == reference.binding
                && file.source == reference.source
        });
        if !same_file {
            let shared = SourceReference {
                location: String::new(),
                ..reference.clone()
            };
            self.files.push((index, shared));
        }
        if index.is_multiple_of(BLOCK_ROWS) {
            if let Some(full) = self.blocks.last_mut() {
                full.bytes.shrink_to_fit();
            }
            self.blocks.push(Block {
                bytes: Vec::new(),
                ends: Vec::with_capacity(BLOCK_ROWS),
            });
        }
        let block = self.blocks.last_mut().expect("a block was just added");
        let end = u32::try_from(block.bytes.len() + encoded.len()).map_err(|_| {
            Error::new(
                "RESOURCE_LIMIT",
                Phase::Source,
                format!("the keys of {BLOCK_ROWS} records together exceed 4 GiB"),
            )
        })?;
        block.bytes.extend_from_slice(encoded);
        block.ends.push(end);
        Ok(())
    }

    fn position(&self, name: &str) -> Option<usize> {
        let found = self.names.binary_search_by(|held| held.as_str().cmp(name));
        found.ok()
    }

    fn at(&self, index: usize) -> KeyRecord<'_> {
        let block = &self.blocks[index / BLOCK_ROWS];
        let at = index % BLOCK_ROWS;
        let start = at.checked_sub(1).map_or(0, |before| block.ends[before]);
        KeyRecord {
            table: self,
            index,
            bytes: &block.bytes[start as usize..block.ends[at] as usize],
        }
    }

    /// What the reference of record `index` shares with the others of its file.
    fn file_of(&self, index: usize) -> &SourceReference {
        let after = self.files.partition_point(|(first, _)| *first <= index);
        &self.files[after - 1].1
    }
}

/// One record of a [`KeyTable`].
#[derive(Clone, Copy)]
pub(crate) struct KeyRecord<'a> {
    table: &'a KeyTable,
    index: usize,
    bytes: &'a [u8],
}

impl<'a> KeyRecord<'a> {
    fn value(self, name: &str) -> ValueRef<'a> {
        let position = self.table.position(name);
        let read = |position| crate::spill::key_values_at(self.bytes, [position]).next();
        position.and_then(read).unwrap_or(ValueRef::Null)
    }

    fn fields(self) -> impl ExactSizeIterator<Item = (&'a String, ValueRef<'a>)> {
        let names = self.table.names.iter();
        names.zip(crate::spill::key_values(self.bytes, self.table.names.len()))
    }

    fn location(self) -> &'a str {
        crate::spill::key_location(self.bytes, self.table.names.len())
    }

    fn reference(self) -> SourceReference {
        SourceReference {
            location: self.location().to_owned(),
            ..self.table.file_of(self.index).clone()
        }
    }

    fn to_row(self) -> Row {
        let names = self.table.names.clone();
        let values = self.fields().map(|(_, value)| value.to_value()).collect();
        Row {
            raw: FieldMap::empty(names.clone()),
            fields: FieldMap::from_values(names, values),
            reference: self.reference(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn row(number: usize, file: usize) -> Row {
        let names: FieldNames = Arc::new(["amount", "id", "note", "open"].map(String::from).into());
        Row {
            fields: FieldMap::from_values(
                names.clone(),
                vec![
                    Value::Decimal {
                        value: format!("{number}.50").into(),
                    },
                    Value::Int64 {
                        value: number.to_string().into(),
                    },
                    // Longer than a value holds without memory of its own.
                    Value::String {
                        value: "Ünïcödé \"quoted\" ".repeat(number % 40).into(),
                    },
                    if number % 3 == 0 {
                        Value::Null
                    } else {
                        Value::Boolean {
                            value: number % 2 == 0,
                        }
                    },
                ],
            ),
            raw: FieldMap::from_values(names, vec![serde_json::json!(number); 4]),
            reference: SourceReference {
                source: "orders".into(),
                binding: "binding".into(),
                fingerprint: format!("file {file}").into(),
                location: format!("file:{file} record:{number}"),
            },
        }
    }

    /// Over several blocks and files, a key record reads as the row it was made from.
    #[test]
    fn a_key_record_reads_as_the_record_it_was_made_from() {
        let keep: FieldNames = Arc::new(["amount", "note", "open"].map(String::from).into());
        let rows: Vec<Row> = (0..2 * BLOCK_ROWS + 7)
            .map(|number| row(number, 1 + number / 1500))
            .collect();
        let mut keys = KeyTable::new(keep.clone());
        let mut encoded = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(keys.len(), i);
            encoded.clear();
            let size = crate::spill::encode_key(&mut encoded, row, &keep);
            let kept: BTreeMap<_, _> = keep.iter().map(|name| (name, &row.fields[name])).collect();
            let written =
                serde_json::json!({"fields": kept, "raw": {}, "reference": row.reference});
            assert_eq!(size, written.to_string().len());
            keys.push(&encoded, &row.reference).unwrap();
        }
        assert_eq!(keys.files.len(), 2);
        let held = HeldRows::Keys(keys);
        assert_eq!(held.len(), rows.len());
        for (record, row) in held.iter().zip(&rows) {
            for name in keep.iter() {
                assert_eq!(record.value(name).to_value(), row.fields[name]);
            }
            assert_eq!(record.value("id"), ValueRef::Null);
            // In the order asked for, with a field twice and one that is not held.
            let asked = ["open", "id", "amount", "open"];
            let values = record.values(&held.fields(asked));
            assert!(
                values
                    .iter()
                    .copied()
                    .eq(asked.map(|name| record.value(name)))
            );
            assert_eq!(record.location(), row.reference.location);
            assert_eq!(record.reference(), row.reference);
            let kept = record.row();
            assert!(kept.raw.is_empty());
            assert!(kept.fields.keys().eq(keep.iter()));
            let written = serde_json::to_vec(kept.as_ref()).unwrap();
            assert_eq!(record.json_size(), written.len());
        }
    }
}
