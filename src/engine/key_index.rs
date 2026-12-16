//! Finds the right records of a relationship by their key. The index holds positions
//! and hashes only: a key is compared where its record holds it.
use super::{batches::LINE_CHUNK, check, pairs::Sides};
use crate::model::*;
use std::sync::atomic::AtomicBool;

/// The positions of the right records of each key, in source order.
pub(super) struct KeyIndex {
    hashing: ahash::RandomState,
    /// Open addressing over the keys, with at most two in three slots taken.
    slots: Vec<Slot>,
    /// For each key, where its positions start, and the end of the last.
    starts: Vec<u32>,
    /// Positions of the right records, those of one key together.
    positions: Vec<u32>,
    /// Most records that share one key.
    pub(super) largest: usize,
}

/// One key of the index, or [`EMPTY`].
#[derive(Clone, Copy)]
struct Slot {
    /// The upper half of the key's hash, so that few different keys are compared.
    tag: u32,
    key: u32,
}

const EMPTY: Slot = Slot {
    tag: 0,
    key: u32::MAX,
};

impl KeyIndex {
    /// Index the right side of `sides` by its keys. A record with a null key is left
    /// out, because nothing matches it.
    pub(super) fn build(sides: &Sides<'_>, cancel: &AtomicBool) -> Result<Self> {
        let records = sides.right.len();
        if u32::try_from(records).is_err() {
            return Err(Error::new(
                "RESOURCE_LIMIT",
                Phase::Lookup,
                format!("{} has more records than a lookup can index", sides.rel.to),
            ));
        }
        let hashing = ahash::RandomState::new();
        let mut slots = vec![EMPTY; (records + records / 2 + 1).next_power_of_two()];
        // The first record of each key, and how many have it.
        let mut keys: Vec<(u32, u32)> = Vec::new();
        // The key of each record.
        let mut key_of = vec![EMPTY.key; records];
        for (i, key_of) in key_of.iter_mut().enumerate() {
            if i % LINE_CHUNK == 0 {
                check(cancel)?;
            }
            let right = sides.right_key(i);
            let Some(hash) = crate::scalar::key_hash(&hashing, &right)? else {
                continue;
            };
            let (at, found) = probe(&slots, hash, |key| {
                crate::scalar::same_key(&right, &sides.right_key(keys[key].0 as usize))
            })?;
            *key_of = match found {
                Some(key) => {
                    keys[key].1 += 1;
                    key as u32
                }
                None => {
                    let key = keys.len() as u32;
                    slots[at] = Slot {
                        tag: tag(hash),
                        key,
                    };
                    keys.push((i as u32, 1));
                    key
                }
            };
        }
        let mut starts = Vec::with_capacity(keys.len() + 1);
        let mut end = 0;
        starts.push(0);
        for &(_, count) in &keys {
            end += count;
            starts.push(end);
        }
        let largest = keys.iter().map(|(_, count)| *count).max().unwrap_or(0) as usize;
        // Where the next position of each key goes.
        let mut next: Vec<u32> = starts[..keys.len()].to_vec();
        drop(keys);
        let mut positions = vec![0; end as usize];
        for (i, &key) in key_of
            .iter()
            .enumerate()
            .filter(|(_, key)| **key != EMPTY.key)
        {
            let next = &mut next[key as usize];
            positions[*next as usize] = i as u32;
            *next += 1;
        }
        Ok(Self {
            hashing,
            slots,
            starts,
            positions,
            largest,
        })
    }

    /// The right records whose key equals that of left record `i`, if any. `sides` has
    /// the right side and the right keys that the index was built from.
    pub(super) fn equal(&self, sides: &Sides<'_>, i: usize) -> Result<Option<&[u32]>> {
        let left = sides.left_key(i);
        let Some(hash) = crate::scalar::key_hash(&self.hashing, &left)? else {
            return Ok(None);
        };
        let (_, found) = probe(&self.slots, hash, |key| {
            let first = self.positions[self.starts[key] as usize];
            crate::scalar::same_key(&left, &sides.right_key(first as usize))
        })?;
        Ok(found.map(|key| {
            let range = self.starts[key] as usize..self.starts[key + 1] as usize;
            &self.positions[range]
        }))
    }

    /// Memory the index holds.
    pub(super) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.slots.as_slice())
            + std::mem::size_of_val(self.starts.as_slice())
            + std::mem::size_of_val(self.positions.as_slice())
    }
}

fn tag(hash: u64) -> u32 {
    (hash >> 32) as u32
}

/// Look for a key of this hash that `same` accepts. Gives the slot where the search
/// ended, which is empty when there is none, and the key.
fn probe(
    slots: &[Slot],
    hash: u64,
    same: impl Fn(usize) -> Result<bool>,
) -> Result<(usize, Option<usize>)> {
    let mask = slots.len() - 1;
    let mut at = hash as usize & mask;
    loop {
        let slot = slots[at];
        if slot.key == EMPTY.key {
            return Ok((at, None));
        }
        if slot.tag == tag(hash) && same(slot.key as usize)? {
            return Ok((at, Some(slot.key as usize)));
        }
        at = (at + 1) & mask;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::held::{HeldRows, KeyTable};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    /// Records with three keys of few values each, so that many share a key. Some have
    /// a null key, and equal decimals are written in different ways.
    fn rows(count: usize, names: [&str; 3]) -> Vec<Row> {
        let row = |i: usize| {
            let code = if i % 11 == 0 {
                Value::Null
            } else {
                let value = format!("code {}", i % 5).into();
                Value::String { value }
            };
            let amount = Value::Decimal {
                value: ["1.5", "1.50", "01.5", "2", "-0.0", "0"][i % 6].into(),
            };
            let number = Value::Int64 {
                value: (i % 7).to_string().into(),
            };
            Row {
                fields: names
                    .map(String::from)
                    .into_iter()
                    .zip([code, amount, number])
                    .collect(),
                raw: Default::default(),
                reference: SourceReference {
                    source: "s".into(),
                    binding: "b".into(),
                    fingerprint: "f".into(),
                    location: format!("record:{i}"),
                },
            }
        };
        (0..count).map(row).collect()
    }

    fn packed(rows: &[Row]) -> HeldRows {
        let mut table = KeyTable::new(Arc::new(rows[0].fields.keys().cloned().collect()));
        for row in rows {
            let mut encoded = Vec::new();
            crate::spill::encode_key(&mut encoded, row, table.names());
            table.push(&encoded, &row.reference).unwrap();
        }
        HeldRows::Keys(table)
    }

    #[test]
    fn the_index_finds_every_record_with_an_equal_key_in_source_order() {
        let rel: Relationship = serde_json::from_value(serde_json::json!({
            "id": "r", "from": "a", "to": "b", "cardinality": "many_to_one",
            "from_keys": ["code", "amount", "number"], "to_keys": ["to_code", "price", "line"],
        }))
        .unwrap();
        let left = rows(300, ["code", "amount", "number"]);
        let right = rows(2000, ["to_code", "price", "line"]);
        let key = |row: &Row, names: &[Key]| {
            let values = names.iter().map(|key| &row.fields[key.name.as_str()]);
            crate::scalar::canonical_key(values).unwrap()
        };
        let mut expected: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (i, row) in right.iter().enumerate() {
            if let Some(key) = key(row, &rel.to_keys) {
                expected.entry(key).or_default().push(i as u32);
            }
        }
        let cancel = AtomicBool::new(false);
        let whole = (
            HeldRows::Whole(left.clone()),
            HeldRows::Whole(right.clone()),
        );
        for (a, b) in [&whole, &(packed(&left), packed(&right))].map(|(a, b)| (a, b)) {
            let sides = Sides::new(&rel, (a, b), BTreeMap::new(), BTreeMap::new(), false);
            let index = KeyIndex::build(&sides, &cancel).unwrap();
            let largest = expected.values().map(Vec::len).max().unwrap();
            assert_eq!(index.largest, largest);
            for (i, row) in left.iter().enumerate() {
                let wanted = key(row, &rel.from_keys).and_then(|key| expected.get(&key));
                let found = index.equal(&sides, i).unwrap();
                assert_eq!(found, wanted.map(Vec::as_slice), "record {i}");
            }
        }
    }
}
