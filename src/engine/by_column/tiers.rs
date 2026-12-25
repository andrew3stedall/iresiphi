//! Charge a quantity under the schedule of rates that a lookup finds, for many lines at once.
//! What one line is charged is calculated as it is for a line by itself.
use super::super::{
    matched::MatchLists,
    tiers::{Band, calculate},
};
use super::details::line_at;
use super::reads::Reads;
use crate::columns::{At, Building, Cell, Vector};
use crate::engine::lookups::Matches;
use crate::model::*;
use crate::scalar::Decimal;
use std::sync::Arc;

/// What one graduated column reads.
pub(super) struct Tier<'a> {
    declared: &'a GraduatedColumn,
    /// Of every record of the anchor.
    quantity: Vector,
    /// Of every band.
    lower: Vector,
    upper: Vector,
    rate: Vector,
    /// The bands of each record.
    found: &'a MatchLists,
}

fn number(value: Cell<'_>) -> Option<Decimal> {
    match value {
        Cell::Decimal(value) => Some(value),
        Cell::Int64(value) => Some(value.into()),
        _ => None,
    }
}

impl<'a> Tier<'a> {
    pub(super) fn new(
        reads: &mut Reads<'a>,
        matches: &'a Matches,
        anchor: &'a str,
        (declared, schedule): (&'a GraduatedColumn, &'a str),
    ) -> Option<Self> {
        Some(Self {
            declared,
            quantity: reads.own(anchor, &declared.quantity)?,
            lower: reads.own(schedule, &declared.lower)?,
            upper: reads.own(schedule, &declared.upper)?,
            rate: reads.own(schedule, &declared.rate)?,
            found: &matches.candidates[&declared.relationship],
        })
    }

    pub(super) fn name(&self) -> &'a str {
        &self.declared.name
    }

    /// The charge of each of `rows` lines, made from the records at `lines`, and the lines
    /// that have none. None when a charge has too many digits, or when the run is cancelled.
    pub(super) fn charges(&self, lines: &At, rows: usize) -> Option<(Vector, Vec<u32>)> {
        let mut charges = Building::default();
        let mut without = Vec::new();
        for row in 0..rows {
            let record = line_at(lines, row);
            let quantity = self.quantity.cell(record);
            let bands = self.found[record].iter().map(|&at| {
                let at = at as usize;
                let band = |rate| Band {
                    lower: number(self.lower.cell(at)),
                    upper: number(self.upper.cell(at)),
                    rate,
                };
                Ok(number(self.rate.cell(at)).map(band))
            });
            let quantity = (number(quantity), matches!(quantity, Cell::Int64(_)));
            match calculate(self.declared, quantity, bands, false).ok()? {
                Ok((charge, _)) => charges.push(Cell::Decimal(charge))?,
                Err(_) => {
                    charges.push(Cell::Null)?;
                    without.push(row as u32);
                }
            }
        }
        Some((Vector::of(Arc::new(charges.finish())), without))
    }
}
