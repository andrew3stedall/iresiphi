//! Calculate outputs by column: whole columns of values at a time, with a loop for each
//! operation, instead of one line after another.
//!
//! A line whose lookups did not all resolve is also calculated by itself, for what its
//! evidence and its `_reason` say. So are the lines of a chunk in which something fails, to
//! find the first error among them and what it says.
mod allocations;
mod arranged;
mod chunks;
mod details;
mod expressions;
mod finished;
mod groups;
mod lines;
mod notes;
mod ranks;
mod reads;
mod reductions;
mod rows;
mod tiers;
mod windows;

pub(super) use allocations::allocate;
pub(super) use finished::{FinishedColumns, JoinedColumns, Origin};
pub(super) use groups::write_groups;
pub(super) use lines::{ColumnLines, ColumnPlan, MadeRows};
pub(super) use notes::{Note, Notes};
pub(super) use ranks::RankedColumns;
pub(super) use reads::Reads;
pub(super) use rows::{OwnRows, RowPlan};
pub(super) use windows::calculate as calculate_windows;
