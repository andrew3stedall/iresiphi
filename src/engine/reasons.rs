//! Say why a row of a summary did not resolve: what the rows it summarises reported,
//! and the nulls its totals left out.
use crate::model::Value;
use std::{cmp::Reverse, collections::BTreeMap, sync::Arc};

/// Distinct causes a row names. The rest are only counted, so that a row with many
/// different causes can still be read.
const NAMED_CAUSES: usize = 5;

/// Something that kept a row from resolving. A summary of summaries counts the
/// causes of the rows it reads again, so they are kept apart from the text.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Cause {
    /// What a line reported.
    Line(Arc<str>),
    /// A total of an earlier summary left out nulls.
    Skipped { output: Arc<str>, measure: Arc<str> },
}

/// The distinct causes behind one row, each with the nulls that were left out. There
/// are none when the row matched.
pub(super) type Causes = Vec<(Cause, usize)>;

/// Those of a row that has none.
pub(super) const NO_CAUSES: &Causes = &Vec::new();

/// The bytes of text that `causes` keep.
pub(super) fn text_bytes(causes: &Causes) -> usize {
    causes
        .iter()
        .map(|(cause, _)| match cause {
            Cause::Line(text) => text.len(),
            Cause::Skipped { output, measure } => output.len() + measure.len(),
        })
        .sum()
}

/// The `_reason` of a row of `output`, and the causes a later summary counts. `read`
/// has the causes of each row it summarises, which are groups themselves when
/// `of_groups`. `skipped` has each total that left out nulls, and how many.
pub(super) fn group_reason(
    output: &str,
    read: &[&Causes],
    of_groups: bool,
    skipped: &[(&str, usize)],
) -> (Value, Causes) {
    let mut found: BTreeMap<&Cause, (usize, usize)> = BTreeMap::new();
    for (cause, nulls) in read.iter().copied().flatten() {
        let (affected, total) = found.entry(cause).or_default();
        *affected += 1;
        *total += nulls;
    }

    let of_all = |affected| {
        let unit = if of_groups { "group" } else { "row" };
        format!("{affected} of {}", counted(read.len(), unit))
    };
    let mut inherited: Vec<(Reverse<usize>, String)> = found
        .iter()
        .map(|(cause, &(affected, nulls))| {
            let text = match cause {
                Cause::Line(text) => format!("{}: {text}", of_all(affected)),
                Cause::Skipped { output, measure } => format!(
                    "{output}.{measure} skipped {} across {}",
                    counted(nulls, "null input"),
                    of_all(affected)
                ),
            };
            (Reverse(affected), text)
        })
        .collect();
    inherited.sort();
    let unnamed = inherited.len().saturating_sub(NAMED_CAUSES);
    let mut texts: Vec<String> = inherited.into_iter().map(|(_, text)| text).collect();
    if unnamed > 0 {
        texts.truncate(NAMED_CAUSES);
        texts.push(format!("and {}", counted(unnamed, "more cause")));
    }
    for &(measure, nulls) in skipped {
        texts.push(format!(
            "{measure} skipped {}",
            counted(nulls, "null input")
        ));
    }

    let mut causes: Causes = found
        .into_iter()
        .map(|(cause, (_, nulls))| (cause.clone(), nulls))
        .collect();
    causes.extend(skipped.iter().map(|&(measure, nulls)| {
        let cause = Cause::Skipped {
            output: output.into(),
            measure: measure.into(),
        };
        (cause, nulls)
    }));
    let reason = if texts.is_empty() {
        Value::Null
    } else {
        Value::String {
            value: texts.join("; ").into(),
        }
    };
    (reason, causes)
}

/// `1 row`, `2 rows`.
fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(texts: &[&str]) -> Causes {
        let cause = |text: &&str| (Cause::Line((*text).into()), 0);
        texts.iter().map(cause).collect()
    }
    fn reason(read: &[Causes], of_groups: bool, skipped: &[(&str, usize)]) -> (String, Causes) {
        let read: Vec<&Causes> = read.iter().collect();
        match group_reason("sums", &read, of_groups, skipped) {
            (Value::String { value }, causes) => (value.to_string(), causes),
            (other, _) => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_most_frequent_causes_come_first_and_the_rest_are_counted() {
        let read = [
            line(&["g", "b"]),
            line(&["f", "b"]),
            line(&["e", "d", "c", "a"]),
            line(&[]),
        ];
        let (text, causes) = reason(&read, false, &[("cost", 2), ("paid", 1)]);
        assert_eq!(
            text,
            "2 of 4 rows: b; 1 of 4 rows: a; 1 of 4 rows: c; 1 of 4 rows: d; 1 of 4 rows: e; \
             and 2 more causes; cost skipped 2 null inputs; paid skipped 1 null input"
        );
        // A later summary counts every cause, also those that were not named.
        assert_eq!(causes.len(), 9);
        let (text, _) = reason(&[line(&["1", "2", "3", "4", "5", "6"])], false, &[]);
        assert!(text.ends_with("1 of 1 row: 5; and 1 more cause"), "{text}");
    }

    #[test]
    fn a_summary_of_summaries_counts_groups_and_adds_up_their_nulls() {
        let (_, first) = reason(&[line(&["no rate"])], false, &[("cost", 2)]);
        let (_, second) = reason(&[line(&[]), line(&[])], false, &[("cost", 1)]);
        let (text, causes) = reason(&[first, second, line(&[])], true, &[]);
        assert_eq!(
            text,
            "sums.cost skipped 3 null inputs across 2 of 3 groups; 1 of 3 groups: no rate"
        );
        // Once more, and the text is no longer than it was.
        let (text, _) = reason(&[causes], true, &[]);
        assert_eq!(
            text,
            "1 of 1 group: no rate; sums.cost skipped 3 null inputs across 1 of 1 group"
        );
    }

    #[test]
    fn a_row_that_matched_has_no_reason() {
        let (text, causes) = group_reason("sums", &[&vec![]], false, &[]);
        assert_eq!(text, Value::Null);
        assert!(causes.is_empty());
    }
}
