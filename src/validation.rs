//! Decide whether a recipe makes sense before anything is read, and describe it.
//!
//! [`validate`] runs the checks listed in `STAGES`, in order, and opens no file. The
//! checks are in `check_document`, `check_sources`, `check_populations` and
//! `check_outputs`. [`validate_bound`] adds whether the bound files can be read, and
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
mod expand;
mod explain;
mod expressions;
mod formula;
mod identity;
mod known_names;
mod levels;
mod lineage;
mod loading;
mod output_scope;
mod ownership;
mod schema;
mod values;

pub use bound::{explain_bound, validate_bound, validate_bound_with_cancel};
pub use explain::explain;
pub use expressions::expression_type;
pub use identity::{canonical_json, hex};
pub use schema::output_schema;
pub use values::{canonical_value, value_type};
pub(crate) use {
    bound::check_files_have_sources,
    check_populations::calendar_month,
    declarations::{
        activity, completeness_rule, finished_columns, key_field, key_path, key_reads,
        population_output, relationship_reads,
    },
    expand::expand,
    expressions::{EXPRESSION_DEPTH, children, typed_null},
    formula::{formula, measure_formula},
    known_names::known_names,
    levels::{level_of, levels},
    output_scope::rewrite_output_refs,
    ownership::additive,
};

use crate::model::*;
use crate::names::names;
use serde::Serialize;

names! {
    /// How a check ended.
    pub enum CheckStatus {
        Passed = "passed",
        Failed = "failed",
        Cancelled = "cancelled",
        /// Something before it failed, or the call did not ask for it.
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
}
fn error(code: &str, message: impl Into<String>) -> Error {
    Error::new(code, Phase::Validation, message)
}

/// The ID of a check, what it covers, and the check itself.
type Stage = (&'static str, &'static str, fn(&Recipe) -> Result<()>);
/// The checks in the order they run. The first to fail is the last to run.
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
/// Run the stages and report each one, with those after a failure as not run.
fn static_report(r: &Recipe) -> Vec<Check> {
    if let Err(e) = expressions::check_expression_depth(r) {
        return vec![Check {
            id: "expressions".into(),
            status: CheckStatus::Failed,
            coverage: "iterative expression depth preflight; no source data read".into(),
            diagnostic: Some(e.with_check("expressions").completed()),
        }];
    }
    let r = &expand(r);
    let mut failed = false;
    STAGES
        .iter()
        .map(|(id, coverage, stage)| {
            if failed {
                return Check {
                    id: (*id).into(),
                    status: CheckStatus::NotRun,
                    coverage: "none; an earlier static check failed".into(),
                    diagnostic: None,
                };
            }
            let result = stage(r);
            failed = result.is_err();
            Check {
                id: (*id).into(),
                status: if failed {
                    CheckStatus::Failed
                } else {
                    CheckStatus::Passed
                },
                coverage: (*coverage).into(),
                diagnostic: result.err().map(|e| e.with_check(*id).completed()),
            }
        })
        .collect()
}
/// Run the stages and give the first failure.
fn static_checks(r: &Recipe) -> Result<()> {
    expressions::check_expression_depth(r)?;
    let r = &expand(r);
    for (_, _, stage) in STAGES {
        stage(r)?;
    }
    Ok(())
}
/// `validate(recipe)`: version, reference, type, path, grain and capability
/// validation without opening sources. It never implies data correctness.
pub fn validate(r: &Recipe) -> Report {
    let mut checks = static_report(r);
    checks.push(Check {
        id: "data".into(),
        status: CheckStatus::NotRun,
        coverage: "none; static validation reads no source data".into(),
        diagnostic: None,
    });
    Report {
        valid: checks.iter().all(|c| c.status != CheckStatus::Failed),
        checks,
    }
}
