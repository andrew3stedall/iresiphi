//! Evidence records borrow source values until the destination serializes them.
//! Fields are declared in lexical order to preserve the JSON previously emitted
//! from sorted JSON objects, including inside CSV cells.
use crate::{
    engine::RowStatus,
    held::Held,
    model::{Cardinality, FieldLocations, Row, SourceReference, Value},
    record::FieldMap,
};
use serde::Serialize;
use serde_json::Value as Json;
use std::borrow::Cow;
use std::collections::BTreeMap;

#[derive(Clone, Serialize)]
pub(crate) struct Reference<'a> {
    binding: &'a str,
    fingerprint: &'a str,
    location: Cow<'a, str>,
    source: &'a str,
}

impl<'a> From<&'a SourceReference> for Reference<'a> {
    fn from(reference: &'a SourceReference) -> Self {
        Self {
            binding: &reference.binding,
            fingerprint: &reference.fingerprint,
            location: Cow::Borrowed(&reference.location),
            source: &reference.source,
        }
    }
}

impl<'a> Reference<'a> {
    /// The reference of a stored record. A population member has none of its own.
    pub(crate) fn stored(record: Held<'a>) -> Self {
        Self {
            location: record.location(),
            ..record.file().into()
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Observation<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    field_locations: Option<&'a FieldLocations>,
    fields: &'a FieldMap<Value>,
    raw: &'a FieldMap<Json>,
    reference: Reference<'a>,
}

impl<'a> From<&'a Row> for Observation<'a> {
    fn from(row: &'a Row) -> Self {
        Self {
            field_locations: row.field_locations.as_ref(),
            fields: &row.fields,
            raw: &row.raw,
            reference: (&row.reference).into(),
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum CandidateObservation<'a> {
    Inline(Observation<'a>),
    Reference(Reference<'a>),
}

#[derive(Serialize)]
pub(crate) struct Candidate<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agreed: Option<bool>,
    pub(crate) anchor: Reference<'a>,
    pub(crate) candidate: Reference<'a>,
    pub(crate) candidate_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) field_locations: Option<&'a FieldLocations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fields: Option<&'a FieldMap<Value>>,
    pub(crate) original: &'a FieldMap<Json>,
    pub(crate) output: &'a str,
    pub(crate) relationship: &'a str,
    pub(crate) selected: bool,
    pub(crate) status: RowStatus,
}

#[derive(Serialize)]
pub(crate) struct Detail<'a> {
    pub(crate) detail: Reference<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) field_locations: Option<&'a FieldLocations>,
    pub(crate) original: &'a FieldMap<Json>,
    pub(crate) output: &'a str,
    pub(crate) parent: Reference<'a>,
    pub(crate) relationship: &'a str,
}

/// Records that share a key of a uniqueness check. Each group is recorded once, so
/// that evidence grows with the number of records and not with its square.
#[derive(Serialize)]
pub(crate) struct DuplicateGroup<'a> {
    pub(crate) check: &'a str,
    pub(crate) group: usize,
    pub(crate) group_size: usize,
    /// The key as the group's first record has it.
    pub(crate) key: Json,
    pub(crate) keys: &'a [String],
    pub(crate) records: Vec<DuplicateMember<'a>>,
    pub(crate) source: &'a str,
}

#[derive(Serialize)]
pub(crate) struct DuplicateMember<'a> {
    pub(crate) identity: Json,
    pub(crate) reference: Reference<'a>,
}

/// The [`DuplicateGroup`] that a line's record is in, by its number.
#[derive(Serialize)]
pub(crate) struct DuplicateLink<'a> {
    pub(crate) check: &'a str,
    pub(crate) group: usize,
    pub(crate) group_size: usize,
}

#[derive(Serialize)]
pub(crate) struct Lookup<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agreed_references: Option<Vec<Reference<'a>>>,
    pub(crate) ambiguous_references: Vec<Reference<'a>>,
    pub(crate) candidate_count: usize,
    #[serde(serialize_with = "observations")]
    pub(crate) candidates: smallvec::SmallVec<[CandidateObservation<'a>; 3]>,
    pub(crate) cardinality: &'a Cardinality,
    pub(crate) reason: Option<&'a str>,
    pub(crate) relationship: &'a str,
    pub(crate) selected: Option<Reference<'a>>,
    pub(crate) status: RowStatus,
}

#[derive(Serialize)]
pub(crate) struct Primary<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) aggregate_inputs: Option<BTreeMap<&'a str, bool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) allocations: Option<BTreeMap<&'a str, Json>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) duplicates: Vec<DuplicateLink<'a>>,
    /// The output's final filter left this line out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) excluded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) field_locations: Option<&'a FieldLocations>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) group: Option<BTreeMap<String, Json>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) member: Option<Json>,
    pub(crate) original: &'a FieldMap<Json>,
    pub(crate) output: &'a str,
    // Detail rows include the field even when there is no parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parent: Option<Option<Reference<'a>>>,
    pub(crate) reason: Value,
    #[serde(serialize_with = "lookups")]
    pub(crate) relationships: smallvec::SmallVec<[Lookup<'a>; 4]>,
    pub(crate) source: Reference<'a>,
    pub(crate) status: RowStatus,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) tiers: BTreeMap<String, Json>,
}

fn observations<S: serde::Serializer>(
    values: &[CandidateObservation<'_>],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    values.serialize(serializer)
}

fn lookups<S: serde::Serializer>(values: &[Lookup<'_>], serializer: S) -> Result<S::Ok, S::Error> {
    values.serialize(serializer)
}

/// Append an evidence record as a line of its CSV file. Every record has names of fields, so
/// its only cell always stands in quotes. Gives the size of its JSON by itself, which counts
/// toward a limit of its own.
pub(crate) fn write_csv_record(
    output: &mut Vec<u8>,
    record: &impl Serialize,
) -> Result<usize, serde_json::Error> {
    let size = crate::json_cells::push_cell(output, record)?;
    output.push(b'\n');
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_evidence_csv_matches_compact_json_written_by_csv() {
        let raw: Json = serde_json::from_str(
            r#"{"amount":123456789012345678901234.00000,"label":"a,\"b\r\n\\\u0002é","nested":{"a":[true,null],"x":"x"}}"#,
        )
        .unwrap();
        let reference = SourceReference {
            binding: "binding:one".into(),
            fingerprint: "xyz".into(),
            location: "row:1".into(),
            source: "example".into(),
        };
        let row = Row {
            fields: BTreeMap::from([(
                "amount".into(),
                Value::Decimal {
                    value: "1.500".into(),
                },
            )])
            .into(),
            reference,
            raw: serde_json::from_value(raw).unwrap(),
            field_locations: None,
        };
        let compact = serde_json::json!({
            "candidate": row, "output": "test",
        })
        .to_string();
        let mut legacy = csv::WriterBuilder::new()
            .terminator(csv::Terminator::Any(b'\n'))
            .from_writer(Vec::new());
        legacy.write_record([compact.as_str()]).unwrap();
        #[derive(Serialize)]
        struct Entry<'a> {
            candidate: Observation<'a>,
            output: &'static str,
        }
        let mut direct = Vec::new();
        let size = write_csv_record(
            &mut direct,
            &Entry {
                candidate: (&row).into(),
                output: "test",
            },
        )
        .unwrap();
        assert_eq!(size, compact.len());
        assert_eq!(direct, legacy.into_inner().unwrap());
    }
}
