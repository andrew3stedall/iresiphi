//! A grouped output often repeats the columns of the output before it, to group the
//! same lines. One pass then calculates the lines of both. What the grouped output
//! made is kept until its turn, so that rows, evidence and errors come out in the
//! order of the recipe. Whatever the pass could not finish for it, it calculates in a
//! pass of its own.
use super::{
    batches::Part,
    lines::{LinePlan, Lines, calculation_reads},
    records::CalculationReads,
    unwritten::Unwritten,
};
use crate::model::*;
use crate::results::{Encoded, Encoder};
use std::sync::atomic::{AtomicBool, Ordering};

/// The most evidence kept for an output before its turn, when
/// `limits.retained_bytes` allows it.
const KEPT_EVIDENCE_BYTES: usize = 64 << 20;

/// Whether the lines of `next` begin as those of `output` do: from the same records,
/// with the same eligibility and the same columns. Only the lines of a grouped output
/// are held in memory anyway, so no other output is calculated ahead of its turn.
pub(super) fn repeats(output: &Output, next: &Output) -> bool {
    let plain = |o: &Output| !o.detail && o.allocations.is_empty() && o.graduated.is_empty();
    !next.aggregates.is_empty()
        && plain(output)
        && plain(next)
        && output.anchor == next.anchor
        && output.complete == next.complete
        && output.eligibility == next.eligibility
        && output.columns == next.columns
}

/// A grouped output whose lines are calculated in the pass of the output before it.
pub(super) struct SharedPlan<'a> {
    pub(super) plan: LinePlan<'a>,
    /// The fields that calculating both outputs reads back from disk.
    pub(super) reads: Option<CalculationReads<'a>>,
    /// Bytes of evidence to keep at most.
    limit: usize,
    unwritten: Unwritten,
    /// A chunk could not be finished. Later ones are left to the output's own pass.
    stopped: AtomicBool,
}

impl<'a> SharedPlan<'a> {
    /// `plan` is of the grouped output, and `output` is the one before it.
    pub(super) fn new(plan: LinePlan<'a>, output: &'a Output) -> Self {
        let limits = &plan.inputs.policy.limits;
        let limit = KEPT_EVIDENCE_BYTES.min(limits.retained_bytes);
        Self {
            reads: calculation_reads(plan.inputs, &[output, plan.output]),
            plan,
            limit,
            unwritten: Unwritten::new(limit, 0),
            stopped: AtomicBool::new(false),
        }
    }

    /// Where a worker gives what the lines of `part` make, unless sharing stopped.
    pub(super) fn begin(&self, part: &Part) -> Option<Lines<'a, '_>> {
        let going = !self.stopped.load(Ordering::Relaxed);
        going.then(|| self.plan.begin(part.clone(), &self.unwritten))
    }

    /// Keep the evidence of the next chunk, and return the chunk to be counted. `None`
    /// from the first chunk on that a worker did not finish or that has too much
    /// evidence to keep.
    pub(super) fn keep<'u>(
        &self,
        made: Option<Lines<'a, 'u>>,
        kept: &mut KeptLines,
    ) -> Option<Lines<'a, 'u>> {
        let made = made.filter(|_| !self.stopped.load(Ordering::Relaxed));
        let chunk = made.and_then(|mut made| {
            let bytes = made.items.iter().map(Encoded::bytes).sum::<usize>();
            let bytes = kept.bytes.saturating_add(bytes);
            if bytes > self.limit {
                return None;
            }
            self.unwritten.wrote(made.part.lines.start, bytes);
            kept.bytes = bytes;
            kept.lines = made.part.lines.end;
            if !made.items.is_empty() {
                kept.evidence.push(KeptEvidence {
                    part: made.part.clone(),
                    items: std::mem::take(&mut made.items),
                    encoder: std::mem::replace(&mut made.encoder, Encoder::new(None)),
                });
            }
            Some(made)
        });
        if chunk.is_none() {
            self.stopped.store(true, Ordering::Relaxed);
        }
        chunk
    }
}

/// What a shared pass made for a grouped output and its own turn has yet to write.
#[derive(Default)]
pub(super) struct KeptLines {
    /// How many lines, from the first, are calculated and counted.
    pub(super) lines: usize,
    /// In line order.
    pub(super) evidence: Vec<KeptEvidence>,
    bytes: usize,
}

/// The evidence of one chunk of lines.
pub(super) struct KeptEvidence {
    pub(super) part: Part,
    pub(super) items: Vec<Encoded>,
    pub(super) encoder: Encoder,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value as Json, json};

    fn output(change: impl FnOnce(&mut Json)) -> Output {
        let field = |name: &str| json!({"op": "field", "source": "scores", "field": name});
        let mut output = json!({
            "id": "games",
            "anchor": "scores",
            "eligibility": {"op": "is_null", "expr": field("left_out")},
            "columns": [
                {"name": "player", "expr": field("player")},
                {"name": "points", "expr": field("points")},
            ],
        });
        change(&mut output);
        serde_json::from_value(output).unwrap()
    }

    fn grouped(output: &mut Json) {
        let points = json!({"op": "field", "source": "games", "field": "points"});
        output["group_by"] = json!(["player"]);
        output["aggregates"] = json!([{"name": "sum", "function": "sum", "expr": points}]);
    }

    #[test]
    fn only_a_grouped_output_with_the_same_lines_repeats_another() {
        let lines = output(|_| ());
        assert!(repeats(&lines, &output(grouped)));
        assert!(repeats(&output(grouped), &output(grouped)));
        assert!(!repeats(&lines, &lines));
        let changes: [fn(&mut Json); 7] = [
            |o| o["anchor"] = json!("fixtures"),
            |o| o["eligibility"] = Json::Null,
            |o| o["columns"].as_array_mut().unwrap().reverse(),
            |o| o["columns"][1]["name"] = json!("total"),
            |o| o["columns"][1]["expr"]["field"] = json!("bonus"),
            |o| o["complete"] = json!(["events"]),
            |o| o["detail"] = json!(true),
        ];
        for change in changes {
            let changed = output(|o| {
                grouped(o);
                change(o);
            });
            assert!(!repeats(&lines, &changed), "{changed:?}");
        }
    }
}
