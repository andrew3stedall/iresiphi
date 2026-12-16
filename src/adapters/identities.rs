//! Check that every record of a source has an identity of its own.
use super::{
    budgets::limit,
    check_cancel,
    decode::{CHUNK_ROWS, runs},
    err, tag_source,
    values::identity_values,
};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;

/// Fail when a record's identity is null or the same as another's. Also measure every
/// record against the batch limit, and add them to `retained` when the run keeps them.
/// `parallel` spreads the measuring over threads.
pub(super) fn check_identities(
    source: &Source,
    rows: &HeldRows,
    policy: &Policy,
    mut retained: Option<&mut usize>,
    parallel: bool,
    cancel: &AtomicBool,
) -> Result<()> {
    let subject = |e: Error| tag_source(e, &source.id);
    // Workers hand over a hash of each identity, so that its text never leaves the
    // thread that made it. Equal hashes are looked into below.
    let hashing = ahash::RandomState::new();
    let mut seen = HashSet::with_capacity(rows.len());
    let mut repeated = false;
    let mut nulls = Vec::new();
    let mut batch_bytes = 0usize;
    let identity = rows.fields(source.identity.iter().map(String::as_str));
    let measure = |i: usize| {
        check_cancel(cancel).map_err(subject)?;
        let row = rows.at(i);
        let hash = crate::scalar::key_hash(&hashing, &row.values(&identity)).map_err(subject)?;
        Ok::<_, Error>((hash, row.retained_size()))
    };
    crate::parallel::ordered(
        if parallel && rows.len() > CHUNK_ROWS {
            crate::parallel::workers()
        } else {
            1
        },
        |chunk: std::ops::Range<usize>| {
            // An error is many times the size of a measure, so one is kept beside them.
            let (first, mut ended) = (chunk.start, Ok(()));
            let mut measured = Vec::with_capacity(chunk.len());
            for i in chunk {
                match measure(i) {
                    Ok(one) => measured.push(one),
                    Err(error) => {
                        ended = Err(error);
                        break;
                    }
                }
            }
            (first, measured, ended)
        },
        |submit| runs(rows.len()).try_for_each(submit),
        |(first, measured, ended)| {
            for (i, (hash, size)) in (first..).zip(measured) {
                match hash {
                    None => nulls.push(i),
                    Some(hash) => repeated |= !seen.insert(hash),
                }
                let most = policy.limits.batch_bytes;
                limit(size <= most, "single decoded record bytes")?;
                if i % policy.limits.batch_rows.max(1) == 0 {
                    batch_bytes = 0;
                }
                batch_bytes = batch_bytes.saturating_add(size);
                limit(batch_bytes <= most, "decoded batch bytes")?;
                if let Some(retained) = retained.as_deref_mut() {
                    *retained = retained.saturating_add(size);
                    limit(
                        *retained <= policy.limits.retained_bytes,
                        "retained source materialization bytes",
                    )?;
                }
            }
            ended
        },
    )?;
    let fail = |code, affected: &[usize], what| {
        let values = affected.iter().take(Error::SAMPLE_CAP);
        let values = values.map(|&i| identity_values(rows.at(i), &source.identity));
        Err(err(
            code,
            format!(
                "{} records of {} have {what}; identity must be present and unique",
                affected.len(),
                source.id
            ),
        )
        .with_subject(format!("source:{}", source.id))
        .with_check("data.identity")
        .with_affected(
            affected.len(),
            affected.iter().map(|&i| rows.at(i).reference()),
        )
        .with_values(policy.diagnostic_values, values.collect()))
    };
    // Which records share an identity is only worked out when some may.
    let duplicates = if repeated {
        duplicates(source, rows).map_err(subject)?
    } else {
        vec![]
    };
    if !nulls.is_empty() {
        return fail("NULL_IDENTITY", &nulls, "a null identity component");
    }
    if !duplicates.is_empty() {
        return fail("DUPLICATE_IDENTITY", &duplicates, "a duplicated identity");
    }
    Ok(())
}

/// Positions of the records that share their identity with another.
fn duplicates(source: &Source, rows: &HeldRows) -> Result<Vec<usize>> {
    let mut identities: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        let identity = source.identity.iter();
        let values = identity.map(|id| row.value(id));
        if let Some(key) = crate::scalar::canonical_key(values)? {
            identities.entry(key).or_default().push(i);
        }
    }
    let shared = identities.into_values().filter(|rows| rows.len() > 1);
    Ok(shared.flatten().collect())
}
