//! Recipes and bundle records nested deeper than is read are refused, and the next one is read.
use iresiphi::Recipe;

/// Arrays inside a key that the JSON library gives a meaning, `layers` times in each other.
fn nested(layers: usize) -> String {
    let mut text = "1".to_owned();
    for _ in 0..layers {
        let inner = format!("{}{text}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        text = format!("{{\"$serde_json::private::RawValue\":\"{inner}\"}}");
    }
    text
}

fn refused() {
    let valid = include_str!("../examples/nested_invoices.iresiphi");
    for text in [nested(20), nested(120), nested(400), "[".repeat(100_000)] {
        let error = Recipe::from_json(&text).unwrap_err();
        assert_eq!(error.code, "INVALID_RECIPE");
        assert!(!error.message.contains("[["), "{}", error.message);
        assert!(Recipe::from_json(valid).is_ok());
    }
}

#[test]
fn a_recipe_nested_too_deeply_is_refused() {
    refused();
    // A thread has a smaller stack than the main one.
    std::thread::spawn(refused).join().unwrap();
}

#[test]
fn a_bundle_record_nested_too_deeply_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["manifest.json", "schema.json"] {
        for other in ["manifest.json", "schema.json"] {
            std::fs::write(dir.path().join(other), "{}").unwrap();
        }
        std::fs::write(dir.path().join(name), nested(400)).unwrap();
        let error = iresiphi::sink::read_bundle(dir.path()).unwrap_err();
        assert_eq!(error.code, "INVALID_BUNDLE");
        assert!(!error.message.contains("[["), "{}", error.message);
    }
}
