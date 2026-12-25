//! Check that every record of a source has an identity of its own.
use super::{check_cancel, err, tag_source, values::identity_values};
use crate::held::HeldRows;
use crate::model::*;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;

/// Fail when a record's identity is null or the same as another's.
pub(super) fn check_identities(
    source: &Source,
    rows: &HeldRows,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    let subject = |e: Error| tag_source(e, &source.id);
    // A hash of each identity. Equal hashes are looked into below.
    let hashing = ahash::RandomState::new();
    let mut seen = HashSet::with_capacity(rows.len());
    let mut repeated = false;
    let mut nulls = Vec::new();
    let identity = rows.fields(source.identity.iter().map(String::as_str));
    for (i, row) in rows.iter().enumerate() {
        check_cancel(cancel).map_err(subject)?;
        match crate::scalar::key_hash(&hashing, &row.values(&identity)).map_err(subject)? {
            None => nulls.push(i),
            Some(hash) => repeated |= !seen.insert(hash),
        }
    }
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
