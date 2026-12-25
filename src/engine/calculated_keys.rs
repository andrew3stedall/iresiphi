//! Calculate the keys of a relationship that are not fields of its records, one value
//! for each record of a side.
use super::{
    at_record,
    batches::LINE_CHUNK,
    check,
    lookups::{EachReads, KeyReads},
    pairs::PARALLEL_LEFT,
};
use crate::columns::Vector;
use crate::held::HeldView;
use crate::model::*;
use crate::parallel;
use std::sync::atomic::AtomicBool;

/// The value of `calculation` for each of `rows`. `read` gives what field `name` at the
/// end of `path` is worth for the row at a position, and what the lookups on that path
/// came to. The calculation reads only the fields it needs, so the reads returned for a
/// row are of those alone.
pub(super) fn calculate<'a: 'r, 'r>(
    recipe: &Recipe,
    rel: &Relationship,
    calculation: &Expr,
    rows: &HeldView<'_>,
    read: impl Fn(usize, &str, &[String]) -> (Value, Option<&'r KeyReads<'a>>) + Sync,
    cancel: &AtomicBool,
) -> Result<(Vec<Value>, EachReads<'a>)> {
    let value = |i: usize| {
        let mut reads: Option<Box<KeyReads<'a>>> = None;
        crate::eval::eval_validated(calculation, recipe, &mut |_, name, path| {
            let (value, met) = read(i, name, path);
            if let Some(met) = met {
                reads.get_or_insert_default().add(met);
            }
            Ok(value)
        })
        .map(|value| (value, reads))
        .map_err(|e| {
            at_record(e, &rows.at(i).reference()).with_subject(format!("relationship:{}", rel.id))
        })
    };
    let threads = if rows.len() > PARALLEL_LEFT {
        parallel::workers()
    } else {
        1
    };
    let mut values = Vec::with_capacity(rows.len());
    let mut each = EachReads::new();
    parallel::ordered(
        threads,
        |chunk: std::ops::Range<usize>| {
            check(cancel)?;
            chunk.map(value).collect::<Result<Vec<_>>>()
        },
        |submit| {
            (0..rows.len())
                .step_by(LINE_CHUNK)
                .try_for_each(|i| submit(i..(i + LINE_CHUNK).min(rows.len())))
        },
        |chunk| {
            for (value, reads) in chunk? {
                if reads.is_some() {
                    each.resize_with(rows.len(), || None);
                    each[values.len()] = reads;
                }
                values.push(value);
            }
            Ok(())
        },
    )?;
    Ok((values, each))
}

/// The keys of the searched side that are calculated, by name.
pub(super) fn searched_keys<'r>(
    recipe: &Recipe,
    rel: &'r Relationship,
    right: &HeldView<'_>,
    cancel: &AtomicBool,
) -> Result<CalculatedKeys<'r>> {
    let mut keys = CalculatedKeys::new();
    for key in &rel.to_keys {
        let Some(calculation) = &key.calculation else {
            continue;
        };
        if keys.contains_key(key.name.as_str()) {
            continue;
        }
        let read = |i: usize, name: &str, _: &[String]| (right.at(i).value(name).to_value(), None);
        let (values, _) = calculate(recipe, rel, calculation, right, read, cancel)?;
        keys.insert(key.name.as_str(), KeyValues::Each(values));
    }
    Ok(keys)
}

/// Calculated keys by name.
pub(super) type CalculatedKeys<'a> = std::collections::BTreeMap<&'a str, KeyValues>;

/// The values of a calculated key, one for each record of a side.
pub(super) enum KeyValues {
    Each(Vec<Value>),
    /// Held by column, and how much memory a list of them would hold.
    Columns(Vector, usize),
}

impl KeyValues {
    /// The value of record `i`.
    pub(super) fn value(&self, i: usize) -> ValueRef<'_> {
        match self {
            Self::Each(values) => (&values[i]).into(),
            Self::Columns(values, _) => values.value(i),
        }
    }

    /// The memory that they count as.
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Each(values) => {
                let text = |value: &Value| match value {
                    Value::String { value } | Value::Decimal { value } => text_bytes(value),
                    _ => 0,
                };
                list_bytes(values.capacity(), values.iter().map(text).sum())
            }
            Self::Columns(_, bytes) => *bytes,
        }
    }
}

/// The memory that a list of values holds with room for `capacity` of them, whose texts
/// hold `texts` besides.
pub(super) fn list_bytes(capacity: usize, texts: usize) -> usize {
    capacity
        .saturating_mul(size_of::<Value>())
        .saturating_add(texts)
}

/// The memory a text holds outside its value.
pub(super) fn text_bytes(text: &smol_str::SmolStr) -> usize {
    if text.is_heap_allocated() {
        text.len()
    } else {
        0
    }
}
