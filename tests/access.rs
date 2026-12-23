//! Access when a policy names no roots: the files in the call, and nothing else.
use iresiphi::{
    CancellationToken, ExecutionContext, Recipe, access::resolve, validation::DataChecks,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn recipe() -> Recipe {
    Recipe::from_json(
        &json!({
            "format_version": "0.1", "name": "access",
            "sources": [{"id": "lines", "identity": ["id"], "grain": ["id"], "projection":
                {"fields": {"id": {"path": "id", "data_type": {"kind": "string"}}}}}],
            "outputs": [{"id": "out", "anchor": "lines", "columns":
                [{"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}}]}],
        })
        .to_string(),
    )
    .unwrap()
}
fn bound(path: &Path) -> Value {
    json!({"lines": {"path": path, "adapter": "csv"}})
}
/// The run's status, or its first error's code and message.
fn run(bindings: Value, policy: Option<Value>, destination: Option<&Path>) -> String {
    let access = resolve(bindings, policy, destination).unwrap();
    let (context, cancel) = (ExecutionContext::default(), CancellationToken::new());
    let report = match &access.destination {
        Some(path) => {
            context.run_bundle(&recipe(), &access.bindings, &access.policy, path, &cancel)
        }
        None => context.run(&recipe(), &access.bindings, &access.policy, &cancel),
    };
    match report.diagnostics.first() {
        Some(error) => format!("{}: {}", error.code, error.message),
        None => report.status.to_string(),
    }
}

#[test]
fn naming_a_file_allows_reading_that_file_only() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.csv");
    fs::write(&file, "id\n1\n").unwrap();
    assert_eq!(run(bound(&file), None, None), "succeeded");
    let access = resolve(bound(&file), None, None).unwrap();
    assert_eq!(
        access.policy.allowed_read_roots,
        [file.canonicalize().unwrap()]
    );
    assert!(access.policy.allowed_output_roots.is_empty());

    // The grant is for the file, not for the directory that holds it.
    let other = dir.path().join("other.csv");
    fs::write(&other, "id\n1\n").unwrap();
    let report = ExecutionContext::default().run(
        &recipe(),
        &serde_json::from_value(bound(&other.canonicalize().unwrap())).unwrap(),
        &access.policy,
        &CancellationToken::new(),
    );
    assert_eq!(report.diagnostics[0].code, "POLICY_DENIED");
}

#[test]
fn what_is_wrong_with_a_named_file_is_reported_as_such() {
    let dir = tempfile::tempdir().unwrap();
    let missing = "SOURCE_ACCESS: the bound file does not exist";
    assert_eq!(run(bound(&dir.path().join("no.csv")), None, None), missing);
    assert_eq!(
        run(bound(&dir.path().join("no/no.csv")), None, None),
        missing
    );
    assert!(run(bound(dir.path()), None, None).starts_with("SOURCE_ACCESS: source must be a"));
    assert_eq!(
        run(json!({}), None, None),
        "MISSING_BINDING: missing binding lines"
    );
}

#[test]
fn a_file_for_a_source_the_recipe_does_not_have_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.csv");
    fs::write(&file, "id\n1\n").unwrap();
    let named = |name: &str| {
        let mut files = bound(&file);
        files[name] = files["lines"].clone();
        files
    };
    for (name, hint) in [("lnies", "did you mean lines?"), ("rates", "it has lines")] {
        let message =
            format!("a file is given for {name}, and the recipe has no such source; {hint}");
        assert_eq!(
            run(named(name), None, None),
            format!("UNKNOWN_SOURCE: {message}")
        );
        let access = resolve(named(name), None, None).unwrap();
        for data_checks in [DataChecks::None, DataChecks::Full] {
            let report = iresiphi::validation::validate_bound(
                &recipe(),
                &access.bindings,
                &access.policy,
                data_checks,
            );
            let failed = report
                .checks
                .iter()
                .find(|c| c.status.as_str() == "failed")
                .unwrap();
            assert_eq!(failed.diagnostic.as_ref().unwrap().message, message);
        }
    }
}

#[test]
fn a_binding_that_names_no_file_type_says_how_to_write_one() {
    let Err(error) = resolve(json!({"lines": "secret/lines.csv"}), None, None) else {
        panic!("a path alone was accepted")
    };
    assert_eq!(error.code, "INVALID_BINDING");
    assert_eq!(error.subject.as_deref(), Some("source:lines"));
    assert_eq!(error.message, "expected a file, such as csv(path)");
    assert!(resolve(json!(["lines.csv"]), None, None).is_err());
}

#[test]
fn a_file_of_an_unknown_type_is_refused_by_name() {
    for adapter in ["xml", "CSV", ""] {
        let files = json!({"lines": {"path": "secret/lines", "adapter": adapter}});
        let Err(error) = resolve(files, None, None) else {
            panic!("adapter {adapter:?} was accepted")
        };
        assert_eq!(error.code, "UNSUPPORTED_ADAPTER");
        assert_eq!(error.subject.as_deref(), Some("source:lines"));
        assert_eq!(error.message, format!("there is no adapter {adapter:?}"));
        assert!(error.remediation.unwrap().contains("csv(path)"));
    }
}

#[test]
fn a_destination_may_be_written_when_it_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.csv");
    fs::write(&file, "id\n1\n").unwrap();
    let bundle = dir.path().join("bundle");
    assert_eq!(run(bound(&file), None, Some(&bundle)), "succeeded");
    assert!(bundle.join("manifest.json").exists());
}

#[test]
fn options_without_roots_keep_the_access_of_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("lines.csv");
    fs::write(&file, "id\n1\n2\n").unwrap();
    assert_eq!(
        run(bound(&file), Some(json!({"evidence": "full"})), None),
        "succeeded"
    );
    let limited = json!({"limits": {"anchor_rows": 1}});
    assert!(run(bound(&file), Some(limited), None).starts_with("RESOURCE_LIMIT"));
}

#[test]
fn a_policy_with_roots_decides_alone() {
    let (dir, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = dir.path().canonicalize().unwrap().join("lines.csv");
    fs::write(&file, "id\n1\n").unwrap();
    let roots = json!({"allowed_read_roots": [elsewhere.path()], "allowed_output_roots": []});
    assert!(run(bound(&file), Some(roots), None).starts_with("POLICY_DENIED"));
    let roots = json!({"allowed_read_roots": [dir.path().canonicalize().unwrap()], "allowed_output_roots": []});
    let denied = run(bound(&file), Some(roots), Some(&dir.path().join("bundle")));
    assert!(denied.starts_with("POLICY_DENIED"), "{denied}");
    // Naming one kind of root and not the other is a mistake, not a request for a default.
    let half = json!({"allowed_read_roots": [dir.path()]});
    let Err(error) = resolve(bound(&file), Some(half), None) else {
        panic!("a policy with read roots only was accepted")
    };
    assert_eq!(error.code, "INVALID_POLICY");
}

#[cfg(unix)]
#[test]
fn a_link_the_caller_names_is_followed_but_a_policy_refuses_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("real.csv"), "id\n1\n").unwrap();
    let link = root.join("link.csv");
    std::os::unix::fs::symlink(root.join("real.csv"), &link).unwrap();
    assert_eq!(run(bound(&link), None, None), "succeeded");
    let roots = json!({"allowed_read_roots": [root], "allowed_output_roots": []});
    assert!(run(bound(&link), Some(roots), None).starts_with("POLICY_DENIED"));
}

#[test]
fn a_file_that_is_a_root_itself_does_not_depend_on_the_other_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("lines.csv");
    fs::write(&file, "id\n1\n").unwrap();
    let allowing = |last: &Path| {
        let roots = [&root.join("absent"), last];
        Some(json!({"allowed_read_roots": roots, "allowed_output_roots": []}))
    };
    assert_eq!(run(bound(&file), allowing(&file), None), "succeeded");
    // For a file below a root, a root that cannot be opened still fails the run.
    let below = run(bound(&file), allowing(&root), None);
    assert!(
        below.contains("cannot open an allowed read root"),
        "{below}"
    );
}

#[cfg(unix)]
#[test]
fn a_link_is_refused_also_when_it_is_a_root_itself() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join("real.csv"), "id\n1\n").unwrap();
    let link = root.join("link.csv");
    std::os::unix::fs::symlink(root.join("real.csv"), &link).unwrap();
    let roots = json!({"allowed_read_roots": [link], "allowed_output_roots": []});
    assert!(run(bound(&link), Some(roots), None).starts_with("POLICY_DENIED"));
}
