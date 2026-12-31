//! A build without the `pdf` feature says so wherever a PDF is bound, and never opens it.
#![cfg(not(feature = "pdf"))]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::validation::{DataChecks, explain_bound, validate_bound};
use iresiphi::{Error, inspect};
use support::Case;

fn says_how_to_build(error: &Error) {
    assert_eq!(error.code, "UNSUPPORTED_CAPABILITY", "{error:?}");
    let remedy = error.remediation.as_deref().unwrap_or_default();
    assert!(remedy.contains("--features pdf"), "{remedy}");
}

#[test]
fn a_build_without_the_feature_names_it() {
    let case = Case::new(b"not opened");
    let report = case.run();
    says_how_to_build(&report.diagnostics[0]);
    let (recipe, bindings, policy) = (&case.recipe, &case.bindings, &case.policy);
    let report = validate_bound(recipe, bindings, policy, DataChecks::None);
    assert!(!report.valid);
    let mut found = report.checks.iter().filter_map(|c| c.diagnostic.as_ref());
    says_how_to_build(found.next().unwrap());
    let explained = explain_bound(recipe, bindings, policy);
    assert!(
        explained.to_string().contains("--features pdf"),
        "{explained}"
    );
    says_how_to_build(&inspect(&bindings["words"], &[], policy).unwrap_err());
}
