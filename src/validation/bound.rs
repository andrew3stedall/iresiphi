//! Check and describe a recipe together with the files it is bound to.
use super::{
    Check, CheckStatus, Report, error, explain::explain, known_names::known_names, validate,
};
use crate::adapters::{declared_format, own_root};
use crate::cancel::Cancellation;
use crate::engine::RunStatus;
use crate::model::*;
use crate::names::names;
use serde_json::{Value as Json, json};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

fn unreadable(cause: &std::io::Error, source: &str) -> Error {
    error("SOURCE_ACCESS", crate::adapters::unreadable(cause))
        .with_subject(format!("source:{source}"))
}

/// Every file is for a source the recipe has. A file under another name would
/// never be read, and the caller would not know.
pub(crate) fn check_files_have_sources(recipe: &Recipe, bindings: &Bindings) -> Result<()> {
    let sources: Vec<&str> = recipe.sources.iter().map(|s| s.id.as_str()).collect();
    let Some(unknown) = bindings
        .keys()
        .find(|name| !sources.contains(&name.as_str()))
    else {
        return Ok(());
    };
    let hint = known_names(unknown, &sources);
    Err(error(
        "UNKNOWN_SOURCE",
        format!("a file is given for {unknown}, and the recipe has no such source; {hint}"),
    ))
}

/// `recipe` as `bindings` make it. The labels of a document that these repeat on the rows of its
/// tables may not be added up either, which the recipe by itself does not say. Its hash is still
/// that of the recipe as written.
pub(crate) fn as_bound<'r>(recipe: &'r Recipe, bindings: &Bindings) -> Result<Cow<'r, Recipe>> {
    let bound = crate::adapters::with_repeated_labels(recipe, bindings)?;
    if let Cow::Owned(own) = &bound
        && let Some(error) = validate(own).error()
    {
        return Err(error);
    }
    Ok(bound)
}

/// Whether the files, the limits and the policy let a run start. With `inspect` it
/// looks at the files' metadata too, and at the directory for temporary files.
fn bound_feasibility(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    inspect: bool,
) -> Result<()> {
    check_files_have_sources(recipe, bindings)?;
    // Say which file is missing before saying that none may be read.
    for source in &recipe.sources {
        if !bindings.contains_key(&source.id) {
            return Err(error(
                "MISSING_BINDING",
                format!("missing binding {}", source.id),
            ));
        }
    }
    // What a PDF binding says does not depend on the file or on what the policy allows.
    for source in &recipe.sources {
        let binding = &bindings[&source.id];
        if binding.adapter == Adapter::Pdf {
            crate::adapters::check_pdf_binding(binding)
                .map_err(|e| e.with_subject(format!("source:{}", source.id)))?;
        }
    }
    let needs_local_roots = recipe.sources.iter().any(|source| {
        let binding = &bindings[&source.id];
        binding
            .path
            .iter()
            .filter_map(SourceFile::path)
            .any(|path| {
                !crate::adapters::cloud_auth::is_remote_uri(path)
                    && crate::access::database_target_of(binding).is_none()
            })
    });
    if needs_local_roots && policy.allowed_read_roots.is_empty() {
        return Err(error("POLICY_DENIED", "no allowed read roots"));
    }
    // A placement the policy requires but the plan cannot give is infeasible
    // before any source is opened.
    crate::placement::plan(recipe, bindings, policy)?;
    for source in &recipe.sources {
        let binding = &bindings[&source.id];
        check_binding(binding, policy)?;
        // The size of a PDF is the only thing that is known of it without reading its pages.
        if inspect || binding.adapter == Adapter::Pdf {
            if crate::access::database_target_of(binding).is_some() {
                continue;
            }
            for file in binding.path.iter() {
                let path = match file {
                    SourceFile::Path(path) => path,
                    SourceFile::Document(document) => {
                        check_size(document.bytes().len() as u64, policy)?;
                        continue;
                    }
                };
                if crate::adapters::cloud_auth::is_remote_uri(path) {
                    continue;
                }
                check_file(&source.id, path, policy, binding.adapter)?;
            }
        }
    }
    Ok(())
}

/// Every path, cloud URI, or networked database target is permitted by the policy.
fn check_binding(binding: &Binding, policy: &Policy) -> Result<()> {
    if let Some(target) = crate::access::database_target_of(binding) {
        let parsed = url::Url::parse(&target)
            .map_err(|_| error("INVALID_BINDING", "invalid networked database target"))?;
        let host = parsed.host_str().unwrap_or_default();
        let port = parsed.port().unwrap_or(match binding.adapter {
            Adapter::Postgres => 5432,
            _ => 1433,
        });
        let db = parsed.path().trim_start_matches('/');
        crate::adapters::cloud_auth::check_database_target(
            binding.adapter.as_str(),
            host,
            port,
            db,
            policy,
        )?;
        return Ok(());
    }
    let mut paths = binding.path.iter().filter_map(SourceFile::path);
    paths.try_for_each(|path| {
        if crate::adapters::cloud_auth::is_cloud_uri(path) {
            let uri = path
                .to_str()
                .ok_or_else(|| error("INVALID_BINDING", "cloud URI must be valid UTF-8"))?;
            crate::adapters::cloud_auth::check_read_uri(uri, policy)
        } else {
            check_path(path, policy)
        }
    })
}

fn check_path(path: &Path, policy: &Policy) -> Result<()> {
    let climbs = |part| matches!(part, std::path::Component::ParentDir);
    if !path.is_absolute() || path.components().any(climbs) {
        return Err(error(
            "POLICY_DENIED",
            "bound source path must be absolute and contain no parent traversal",
        ));
    }
    let holds = |root: &PathBuf| root.is_absolute() && path.starts_with(root);
    let roots = &policy.allowed_read_roots;
    if own_root(roots, path).is_none() && !roots.iter().any(holds) {
        return Err(error("POLICY_DENIED", "source outside allowed read roots"));
    }
    Ok(())
}

/// The file is there, is reached without a link, and is within the size limit.
fn check_file(source: &str, path: &Path, policy: &Policy, adapter: Adapter) -> Result<()> {
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        // A Windows drive by itself is not a file that can be looked up.
        if matches!(part, std::path::Component::Prefix(_)) {
            continue;
        }
        let metadata = std::fs::symlink_metadata(&current).map_err(|e| unreadable(&e, source))?;
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            return Err(error("POLICY_DENIED", "source path contains symlink"));
        }
    }
    let metadata = std::fs::metadata(path).map_err(|e| unreadable(&e, source))?;
    #[cfg(unix)]
    if adapter == Adapter::Postgres {
        use std::os::unix::fs::FileTypeExt;
        return if metadata.file_type().is_socket() {
            Ok(())
        } else {
            Err(error(
                "SOURCE_ACCESS",
                "PostgreSQL source must be a Unix socket",
            ))
        };
    }
    if !metadata.is_file() {
        return Err(error("SOURCE_ACCESS", "source must be a file"));
    }
    check_size(metadata.len(), policy)
}

fn check_size(bytes: u64, policy: &Policy) -> Result<()> {
    if bytes > policy.limits.file_bytes as u64 {
        return Err(error(
            "RESOURCE_LIMIT",
            "encoded source exceeds file budget",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &std::fs::Metadata) -> bool {
    false
}

/// Data-check categories reported by full bound validation, with the run
/// diagnostic codes that establish a failure in each category.
const DATA_CHECKS: [(&str, &[&str]); 4] = [
    (
        "data.types",
        &[
            "INVALID_VALUE",
            "INVALID_DECIMAL",
            "PRECISION_OVERFLOW",
            "INVALID_DATE",
            "TYPE_MISMATCH",
            "NULL_REQUIRED",
            "UNKNOWN_PATH",
            "INVALID_JSON",
            "DUPLICATE_JSON_KEY",
            "INVALID_CSV",
            "INVALID_PARQUET",
            "INVALID_ARROW",
            "INVALID_XLSX",
            "INVALID_PDF",
            "INVALID_SQLITE",
            "XLSX_QUANTIZATION_REQUIRED",
            "XLSX_CELL_ERROR",
            "XLSX_MERGED_CELL",
            "FORMULA_CACHE_MISSING",
        ],
    ),
    ("data.identity", &["NULL_IDENTITY", "DUPLICATE_IDENTITY"]),
    ("data.relationships", &["CARDINALITY_VIOLATION"]),
    ("data.rate_validity", &["INVALID_INTERVAL"]),
];

names! {
    /// How much source data bound validation reads. There is no sampled mode.
    pub enum DataChecks {
        /// Binding, access and schema feasibility only.
        None = "none",
        /// Every record of every selected source population.
        Full = "full",
    }
}

impl DataChecks {
    /// [`DataChecks::named`], or the error for any other word.
    pub fn parse(word: &str) -> Result<Self> {
        Self::named(word).ok_or_else(|| {
            Error::new(
                "UNSUPPORTED_OPERATION",
                Phase::Validation,
                "data_checks accepts none or full; there is no sampled mode",
            )
        })
    }
}

/// `validate(recipe, bindings, policy)`. With [`DataChecks::None`] it adds
/// binding/access feasibility without reading file contents; [`DataChecks::Full`]
/// scans every selected source population.
pub fn validate_bound(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    data_checks: DataChecks,
) -> Report {
    let never = AtomicBool::new(false);
    validate_bound_with_cancel(recipe, bindings, policy, data_checks, &never)
}

/// [`validate_bound`] whose [`DataChecks::Full`] checks run under `cancel`. A
/// cancelled run leaves the report invalid: the `data` check is `"cancelled"`
/// with the run's `CANCELLED` diagnostic and every `data.*` check is
/// `"not-run"`. Modes that do not execute never read `cancel`.
pub fn validate_bound_with_cancel<C: Cancellation + ?Sized>(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    data_checks: DataChecks,
    cancel: &C,
) -> Report {
    let mut report = validate(recipe);
    if !report.valid {
        return report;
    }
    let access = access_check(recipe, bindings, policy);
    report.valid = access.status == CheckStatus::Passed;
    report.checks.push(access);
    if !report.valid {
        return report;
    }
    // Only a full check honours the token: the other modes never execute.
    let never = AtomicBool::new(false);
    let schema_cancel = if data_checks == DataChecks::Full {
        cancel.flag()
    } else {
        &never
    };
    let schema = schema_check(recipe, bindings, policy, schema_cancel);
    report.valid = schema.status == CheckStatus::Passed;
    // A cancelled inspection still reaches the run below, which sees the token
    // before reading any source and reports the data checks as cancelled.
    let go_on = schema.status != CheckStatus::Failed;
    report.checks.push(schema);
    if go_on && data_checks == DataChecks::Full {
        let run = crate::engine::ExecutionContext::default().run(recipe, bindings, policy, cancel);
        if let Some(sources) = run.manifest["sources"].as_object() {
            report.unread_columns = sources
                .iter()
                .filter_map(|(id, read)| {
                    let unread =
                        serde_json::from_value(read.get("unread_columns")?.clone()).ok()?;
                    Some((id.clone(), unread))
                })
                .collect();
        }
        let checks = checks_of_run(run);
        report.valid = checks.iter().all(|c| c.status == CheckStatus::Passed);
        report.checks.retain(|c| c.id != "data");
        report.checks.extend(checks);
    }
    report
}

fn access_check(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Check {
    let feasibility =
        as_bound(recipe, bindings).and_then(|_| bound_feasibility(recipe, bindings, policy, true));
    Check {
        id: "access".into(),
        status: if feasibility.is_ok() {
            CheckStatus::Passed
        } else {
            CheckStatus::Failed
        },
        coverage: "declared bindings and local file metadata; file contents not scanned".into(),
        diagnostic: feasibility
            .err()
            .map(|e| crate::engine::finalize_one(e.with_check("access"), recipe)),
    }
}

/// Compare the columns of the files with the fields the recipe reads.
fn schema_check(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Check {
    let schema = crate::adapters::inspect_schemas_with_cancel(recipe, bindings, policy, cancel);
    let cancelled = schema.as_ref().is_err_and(|e| e.code == "CANCELLED")
        && cancel.load(std::sync::atomic::Ordering::Acquire);
    let (status, coverage) = match &schema {
        Ok(n) => (
            CheckStatus::Passed,
            format!(
                "{n} bound sources: CSV headers, XLSX sheets and header rows, JSON array and required header pointers, and the fields of a JSON document that is one record; the fields and values of other records are checked only with data_checks full"
            ),
        ),
        Err(_) if cancelled => (
            CheckStatus::Cancelled,
            "incomplete; cancelled before every source was inspected".into(),
        ),
        Err(_) => (
            CheckStatus::Failed,
            "incomplete; stopped at the first schema mismatch".into(),
        ),
    };
    Check {
        id: "source_schema".into(),
        status,
        coverage,
        diagnostic: schema.err().map(|e| crate::engine::finalize_one(e, recipe)),
    }
}

/// What a run of the recipe says about its data: the `data` check, then one check for
/// each of [`DATA_CHECKS`].
fn checks_of_run(run: crate::engine::RunReport) -> Vec<Check> {
    let passed = run.status.finished();
    let manifest = run.manifest;
    let diagnostic = run
        .diagnostics
        .into_iter()
        .find(|d| d.severity == Severity::Error);
    let (status, coverage) = if passed {
        (
            CheckStatus::Passed,
            format!(
                "complete selected materialization and required execution checks; source rows {}",
                manifest["source_rows"]
            ),
        )
    } else if run.status == RunStatus::Cancelled {
        (
            CheckStatus::Cancelled,
            "incomplete; cancelled before the run finished".into(),
        )
    } else {
        (
            CheckStatus::Failed,
            "incomplete; stopped at first failure".into(),
        )
    };
    let mut checks = vec![Check {
        id: "data".into(),
        status,
        coverage,
        diagnostic: diagnostic.clone(),
    }];
    let failed_category = diagnostic.as_ref().and_then(|d| {
        DATA_CHECKS
            .iter()
            .find(|(_, codes)| codes.contains(&d.code.as_str()))
            .map(|(id, _)| *id)
    });
    for (id, _) in DATA_CHECKS {
        let failed = !passed && failed_category == Some(id);
        let (status, coverage) = if passed {
            let coverage = manifest["check_results"]
                .as_array()
                .and_then(|checks| checks.iter().find(|check| check["id"] == id))
                .and_then(|check| check["coverage"].as_str())
                .unwrap_or("complete selected materialization; see source placement coverage");
            (CheckStatus::Passed, coverage)
        } else if failed {
            (
                CheckStatus::Failed,
                "incomplete; run stopped at the first failure",
            )
        } else {
            (
                CheckStatus::NotRun,
                "incomplete; run stopped before this check completed",
            )
        };
        checks.push(Check {
            id: id.into(),
            status,
            coverage: coverage.into(),
            diagnostic: diagnostic.clone().filter(|_| failed),
        });
    }
    checks
}

/// Describe bound placement without opening source files or performing data checks.
pub fn explain_bound(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> Json {
    let mut explanation = explain(recipe);
    let feasibility =
        as_bound(recipe, bindings).and_then(|_| bound_feasibility(recipe, bindings, policy, false));
    let feasible = feasibility.is_ok();
    let diagnostic = feasibility
        .err()
        .map(|e| crate::engine::finalize_one(e, recipe));
    // With a lenient copy of the policy the plan always resolves, so explain can
    // still show each placement and reason when the real policy is infeasible.
    let mut lenient = policy.clone();
    if lenient.placement == Placement::RequireSource {
        lenient.placement = Placement::PreferSource;
    }
    let mut plan = crate::placement::plan(recipe, bindings, &lenient).unwrap_or_default();
    for decision in &mut plan.decisions {
        decision["policy"] = json!(policy.placement);
    }
    let shared_json = crate::adapters::nested_owners(recipe, bindings);
    let capabilities = |binding: &Binding| {
        let mut documents = crate::adapters::document_keys(binding);
        let shared = documents.any(|document| shared_json.contains_key(&document));
        crate::adapters::adapter_capabilities(binding.adapter, shared)
    };
    let reads: Vec<_> = recipe
        .sources
        .iter()
        .map(|source| {
            let binding = bindings.get(&source.id);
            let in_memory = binding.is_some_and(|b| b.path.iter().all(|f| f.path().is_none()));
            let mut read = json!({
                "source": format!("source:{}", source.id),
                "adapter": binding.map(|b| b.adapter),
                "capabilities": binding.map(capabilities),
                "location": if in_memory { "memory" } else { "local" },
                "scan": scan_of(&plan, &source.id),
                "rows": null,
                "bytes": null,
                "estimate_status": "unknown",
            });
            if let Some(files) = binding.map(|b| b.path.count()).filter(|files| *files > 1) {
                read["files"] = files.into();
            }
            let formats = binding.and_then(|b| declared_format(source, b).ok()?);
            if let Some(formats) = formats {
                read["formats"] = formats;
            }
            read
        })
        .collect();
    explanation["bound"] = json!({
        "feasible": feasible,
        "diagnostic": diagnostic,
        "budgets": policy.limits,
        "reads": reads,
        "transfers": plan.transfer_records,
        "placement": {"policy": policy.placement, "transfers": policy.transfers, "operations": plan.decisions},
        "source_access": "not-run",
        "data_checks": "not-run",
    });
    explanation
}

/// Which records of a source a run reads.
fn scan_of(plan: &crate::placement::Plan, source: &str) -> String {
    if let Some(transfer) = plan.transfers.get(source) {
        format!(
            "reduced at the source to keys transferred from `{}`",
            transfer.from
        )
    } else if plan.pushed.contains_key(source) {
        "filtered at the source".into()
    } else {
        "every record".into()
    }
}
