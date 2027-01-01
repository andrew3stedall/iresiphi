//! Decide whether a recipe makes sense before anything is read, and describe it.
//!
//! [`validate`] runs the checks listed in `STAGES`, in order, and opens no file. The
//! checks are in `check_document`, `check_sources`, `check_populations` and
//! `check_outputs`, and `faults` gathers what they find. [`validate_bound`] adds whether the bound files can be read, and
//! on request a full check of their data.
//!
//! [`explain()`] describes the recipe's steps, and [`output_schema`] says where every
//! output column comes from. [`explain_bound`] adds how the bound files would be read.
mod bound;
mod bundling;
mod check_document;
mod check_outputs;
mod check_populations;
mod check_sources;
mod declarations;
mod dependencies;
mod expand;
mod explain;
mod expressions;
mod faults;
mod formula;
mod identity;
mod known_names;
mod levels;
mod lineage;
mod loading;
mod output_scope;
mod ownership;
mod schema;
mod statuses;
mod values;

pub use bound::{DataChecks, explain_bound, validate_bound, validate_bound_with_cancel};
pub use explain::explain;
pub use expressions::expression_type;
pub use identity::{canonical_json, hex};
pub use schema::output_schema;
pub use values::{canonical_value, value_type};
pub(crate) use {
    bound::{as_bound, check_files_have_sources},
    declarations::{
        activity, completeness_rule, finished_columns, key_path, key_reads, population_output,
        relationship_reads,
    },
    dependencies::{only_graduated, output_dependencies},
    expand::expand,
    expressions::{EXPRESSION_DEPTH, children},
    faults::Broken,
    formula::{formula, measure_formula},
    known_names::known_names,
    levels::{level_of, levels},
    ownership::additive,
};

use crate::model::*;
use crate::names::names;
use faults::Faults;
use serde::Serialize;

names! {
    /// How a check ended.
    pub enum CheckStatus {
        Passed = "passed",
        Failed = "failed",
        Cancelled = "cancelled",
        /// It left out what relies on a declaration that has a fault, or the call did
        /// not ask for it.
        NotRun = "not-run",
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub status: CheckStatus,
    pub coverage: String,
    pub diagnostic: Option<Error>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub valid: bool,
    pub checks: Vec<Check>,
    /// What is allowed and probably not meant.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Error>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub unread_columns: std::collections::BTreeMap<String, crate::adapters::UnreadColumns>,
}
impl Report {
    /// Every fault that the checks found, as one error.
    pub fn error(&self) -> Option<Error> {
        Error::first_of(self.checks.iter().filter_map(|c| c.diagnostic.clone()))
    }
}
fn error(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, Phase::Validation, message)
}

/// The ID of a check, what it covers, and the check itself.
type Stage = (&'static str, &'static str, fn(&Recipe, &mut Faults));
/// The checks in the order they run.
const STAGES: [Stage; 8] = [
    (
        "format",
        "document format_version and nonsemantic annotations; no source data read",
        check_document::check_format,
    ),
    (
        "capabilities",
        "required capabilities against this build; no source data read",
        check_document::check_capabilities,
    ),
    (
        "identifiers",
        "declaration IDs and output column names; no source data read",
        check_document::check_identifiers,
    ),
    (
        "bundled_definitions",
        "bundled definition content hashes and provenance; no source data read",
        bundling::check_bundles,
    ),
    (
        "sources",
        "declared projections, field types, identity and grain; no source data read",
        check_sources::check_sources,
    ),
    (
        "relationships",
        "relationship endpoints, key types, validity fields and cycles; no source data read",
        check_sources::check_relationships,
    ),
    (
        "expressions",
        "feature, column, predicate and aggregate typing, references and supported operations; no source data read",
        check_outputs::check_expressions,
    ),
    (
        "outputs",
        "output anchors, named paths and grain rules; no source data read",
        check_outputs::check_outputs,
    ),
];
/// Run the stages and report each one. `broken` is what could not be read from the
/// document that `r` comes from.
fn static_report(r: &Recipe, broken: Broken) -> Report {
    let deep = expressions::too_deep(r);
    let checks = if deep.is_empty() {
        Faults::of(&expand(r), broken).into_checks()
    } else {
        let deep = deep.into_iter();
        vec![Check {
            id: "expressions".into(),
            status: CheckStatus::Failed,
            coverage: "iterative expression depth preflight; no source data read".into(),
            diagnostic: Error::first_of(deep.map(|e| e.with_check("expressions").completed())),
        }]
    };
    let valid = checks.iter().all(|c| c.status != CheckStatus::Failed);
    Report {
        valid,
        checks,
        warnings: match valid {
            true => statuses::impossible_statuses(r),
            false => Vec::new(),
        },
        unread_columns: Default::default(),
    }
}
/// Run the stages and fail with every fault they find.
fn static_checks(r: &Recipe) -> Result<()> {
    static_report(r, Broken::default())
        .error()
        .map_or(Ok(()), Err)
}
/// `validate(recipe)`: version, reference, type, path, grain and capability
/// validation without opening sources. It never implies data correctness.
pub fn validate(r: &Recipe) -> Report {
    let mut report = static_report(r, Broken::default());
    report.checks.push(Check {
        id: "data".into(),
        status: CheckStatus::NotRun,
        coverage: "none; static validation reads no source data".into(),
        diagnostic: None,
    });
    report
}
