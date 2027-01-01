//! Run recipes over files that keep their own structure, and trace every result to
//! the records it came from.
//!
//! [`Recipe`] is what to calculate, [`Bindings`] say which files to read, and
//! [`ExecutionContext::run`] does the work. [`validate`] and [`explain`] look at a
//! recipe without running it. docs/code-map.md follows a run through the modules.
pub mod access;
mod admission;
mod allocation;
mod available_memory;
mod bundle;
mod bundle_columnar;
mod bundle_reader;
pub mod cancel;
mod columns;
mod dates;
mod digest;
mod drawing;
pub mod eval;
mod evidence;
mod fingerprints;
mod held;
mod json_cells;
mod json_string;
pub mod model;
mod names;
mod parallel;
mod real_path;
mod recipe_fault;
pub mod record;
mod results;
pub mod scalar;
mod staged_tables;
mod text;
pub mod validation;
pub use drawing::{Counts, draw};
pub use model::{Binding, Bindings, Error, Limits, Policy, Recipe};
pub use validation::{explain, validate};
pub mod engine;
pub use cancel::{Cancellation, CancellationToken, RunPhase};
pub use engine::{ExecutionContext, RunReport, RunStatus};
#[cfg(unix)]
pub mod sink;
#[cfg(windows)]
#[path = "sink_windows.rs"]
pub mod sink;

pub mod adapters;
pub use adapters::{Contents, inspect, inspect_with_cancel, inspect_with_layout};
pub mod placement;

#[cfg(feature = "python")]
mod python;

pub mod pipeline;
pub use pipeline::Pipeline;
