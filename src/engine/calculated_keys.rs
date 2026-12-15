//! Calculate the keys of a relationship that are not fields of its records, one value
//! for each record of a side.
use super::{at_record, batches::LINE_CHUNK, check, pairs::PARALLEL_LEFT};
use crate::model::*;
use crate::parallel;
use std::sync::atomic::AtomicBool;

/// The value of `calculation` for each of `rows`. `read` gives what field `name` at the
/// end of `path` is worth for the row at a position.
pub(super) fn calculate(
    recipe: &Recipe,
    rel: &Relationship,
    calculation: &Expr,
    rows: &[Row],
    read: impl Fn(usize, &str, &[String]) -> Value + Sync,
    cancel: &AtomicBool,
) -> Result<Vec<Value>> {
    let value = |i: usize| {
        crate::eval::eval_validated(calculation, recipe, &mut |_, name, path| {
            Ok(read(i, name, path))
        })
        .map_err(|e| {
            at_record(e, &rows[i].reference).with_subject(format!("relationship:{}", rel.id))
        })
    };
    let threads = if rows.len() > PARALLEL_LEFT {
        parallel::workers()
    } else {
        1
    };
    let mut values = Vec::with_capacity(rows.len());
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
            values.extend(chunk?);
            Ok(())
        },
    )?;
    Ok(values)
}

/// The keys of the searched side that are calculated, by name.
pub(super) fn searched_keys<'r>(
    recipe: &Recipe,
    rel: &'r Relationship,
    right: &[Row],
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
        let read = |i: usize, name: &str, _: &[String]| {
            right[i].fields.get(name).cloned().unwrap_or(Value::Null)
        };
        let values = calculate(recipe, rel, calculation, right, read, cancel)?;
        keys.insert(key.name.as_str(), values);
    }
    Ok(keys)
}

/// Calculated keys by name, with a value for each record.
pub(super) type CalculatedKeys<'a> = std::collections::BTreeMap<&'a str, Vec<Value>>;

/// Memory that calculated values hold.
pub(super) fn bytes<'v>(columns: impl Iterator<Item = &'v Vec<Value>>) -> usize {
    let text = |value: &Value| match value {
        Value::String { value } | Value::Decimal { value } if value.is_heap_allocated() => {
            value.len()
        }
        _ => 0,
    };
    columns
        .map(|values| {
            let held = values
                .capacity()
                .saturating_mul(std::mem::size_of::<Value>());
            held.saturating_add(values.iter().map(text).sum::<usize>())
        })
        .fold(0, usize::saturating_add)
}
