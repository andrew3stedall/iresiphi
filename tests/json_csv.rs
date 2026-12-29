//! Public contract tests for the local JSON and CSV source adapters.
use iresiphi::{
    ExecutionContext,
    adapters::{read_sources, read_sources_observed},
    model::*,
    validation::{DataChecks, validate_bound},
};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

fn go() -> AtomicBool {
    AtomicBool::new(false)
}
fn string(path: &str) -> Json {
    json!({"path":path,"data_type":{"kind":"string"}})
}
fn nullable(mut field: Json) -> Json {
    field["nullable"] = json!(true);
    field
}
fn header(mut field: Json) -> Json {
    field["header"] = json!(true);
    field
}
fn dec(path: &str) -> Json {
    json!({"path":path,"data_type":{"kind":"decimal"}})
}
fn date(path: &str) -> Json {
    json!({"path":path,"data_type":{"kind":"date"}})
}
fn int(path: &str) -> Json {
    json!({"path":path,"data_type":{"kind":"int64"}})
}
fn source(id: &str, array: Option<&str>, fields: Json, identity: &[&str]) -> Json {
    json!({"id":id,"identity":identity,"grain":identity,"projection":{"array":array,"fields":fields}})
}
fn recipe(sources: Vec<Json>, relationships: Vec<Json>, outputs: Vec<Json>) -> Recipe {
    serde_json::from_value(json!({"format_version":"0.1","name":"json-csv","sources":sources,"relationships":relationships,"outputs":outputs})).unwrap()
}
fn binding(path: PathBuf, adapter: &str) -> Binding {
    Binding {
        path: path.into(),
        adapter: Adapter::named(adapter).unwrap(),
        settings: BTreeMap::new(),
    }
}
fn policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.into()],
        allowed_output_roots: vec![root.into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    }
}

/// One source named `lines` read from one file.
struct One {
    dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
    policy: Policy,
}
impl One {
    fn new(adapter: &str, contents: &[u8], array: Option<&str>, fields: Json) -> Self {
        Self::keyed(adapter, contents, array, fields, &["id"])
    }
    fn keyed(
        adapter: &str,
        contents: &[u8],
        array: Option<&str>,
        fields: Json,
        identity: &[&str],
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input");
        std::fs::write(&path, contents).unwrap();
        let recipe = recipe(
            vec![source("lines", array, fields, identity)],
            vec![],
            vec![],
        );
        let bindings = BTreeMap::from([("lines".into(), binding(path, adapter))]);
        let policy = policy(dir.path());
        Self {
            dir,
            recipe,
            bindings,
            policy,
        }
    }
    fn setting(mut self, key: &str, value: Json) -> Self {
        self.bindings
            .get_mut("lines")
            .unwrap()
            .settings
            .insert(key.into(), value);
        self
    }
    fn read(&self) -> Result<Vec<Row>> {
        read_sources(&self.recipe, &self.bindings, &self.policy, &go())
            .map(|mut rows| rows.remove("lines").unwrap())
    }
    fn code(&self) -> String {
        match self.read() {
            Ok(rows) => panic!("expected failure, read {} rows", rows.len()),
            Err(e) => e.code,
        }
    }
}
fn s(value: &str) -> Value {
    Value::String {
        value: value.into(),
    }
}
fn d(value: &str) -> Value {
    Value::Decimal {
        value: value.into(),
    }
}

// ---------------------------------------------------------------- JSON projection

#[test]
fn json_header_fields_carry_onto_each_array_record_without_cartesian_product() {
    let one = One::new(
        "json",
        br#"{"supplier":"A","notes":[{"n":1},{"n":2},{"n":3}],"lines":[{"id":"1"},{"id":"2"}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"supplier":header(string("/supplier"))}),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows.len(), 2, "only the declared array expands");
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row.fields["supplier"], s("A"));
        assert_eq!(row.fields["id"], s(&(i + 1).to_string()));
        assert_eq!(row.reference.location, format!("/lines/{i}"));
        assert_eq!(&*row.reference.source, "lines");
    }
    // Pointing a scalar field at an unrelated array never expands it.
    let one = One::new(
        "json",
        br#"{"supplier":"A","notes":[{"n":1}],"lines":[{"id":"1"}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"note":header(string("/notes"))}),
    );
    assert_eq!(one.code(), "INVALID_VALUE");
}

#[test]
fn json_header_fields_resolve_wherever_they_appear_in_the_document() {
    // Header values written after the record array, and a header that points
    // into the array itself, reach every record.
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1"},{"id":"2"}],"meta":{"supplier":"A"}}"#,
        Some("/lines"),
        json!({
            "id":string("/id"),
            "supplier":header(string("/meta/supplier")),
            "first":header(string("/lines/0/id")),
        }),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row.fields["supplier"], s("A"));
        assert_eq!(row.fields["first"], s("1"));
    }
}

#[test]
fn json_structural_errors_after_the_records_fail_the_whole_source() {
    // Records are decoded only once the whole document has parsed, so an error
    // after the array is reported as that error, not after some rows.
    for (doc, code) in [
        (
            br#"{"lines":[],"tail":{"k":1,"k":2}}"#.as_slice(),
            "DUPLICATE_JSON_KEY",
        ),
        (
            br#"{"lines":[{"id":"1"},{"id":"x","v":"bad"}],"tail":{"k":1,"k":2}}"#.as_slice(),
            "DUPLICATE_JSON_KEY",
        ),
        (
            br#"{"lines":[{"id":"1"}],"tail":[1,]}"#.as_slice(),
            "INVALID_JSON",
        ),
        (
            b"{\"lines\":[{\"id\":\"1\"}],\"tail\":\"\xff\"}".as_slice(),
            "INVALID_JSON",
        ),
    ] {
        let one = One::new(
            "json",
            doc,
            Some("/lines"),
            json!({"id":string("/id"),"v":nullable(dec("/v"))}),
        );
        assert_eq!(one.code(), code, "{}", String::from_utf8_lossy(doc));
    }
}

#[test]
fn json_key_spelled_like_the_serde_json_number_marker_is_an_ordinary_key() {
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1","$serde_json::private::Number":"x"}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"odd":string("/$serde_json::private::Number")}),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows[0].fields["odd"], s("x"));
}

#[test]
fn json_whole_document_projection_uses_the_root_pointer() {
    let one = One::new(
        "json",
        br#"{"id":"only","a/b":"slash","m~n":"tilde"}"#,
        None,
        json!({"id":string("/id"),"slash":string("/a~1b"),"tilde":string("/m~0n")}),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reference.location, "");
    assert_eq!(rows[0].fields["slash"], s("slash"));
    assert_eq!(rows[0].fields["tilde"], s("tilde"));
}

#[test]
fn json_field_paths_must_be_json_pointers() {
    // A pointer typo must not silently become an all-null nullable column.
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1","note":"x"}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"note":nullable(string("note"))}),
    );
    assert_eq!(one.code(), "INVALID_PROJECTION");
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1"}]}"#,
        Some("lines"),
        json!({"id":string("/id")}),
    );
    assert_eq!(one.code(), "INVALID_PROJECTION");
}

#[test]
fn json_missing_path_is_null_only_when_nullable_and_scalar_traversal_is_malformed() {
    let fields = json!({"id":string("/id"),"code":nullable(string("/meta/code"))});
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1"},{"id":"2","meta":{}},{"id":"3","meta":{"code":null}}]}"#,
        Some("/lines"),
        fields.clone(),
    );
    let rows = one.read().unwrap();
    assert!(rows.iter().all(|r| r.fields["code"] == Value::Null));

    // Present but structurally wrong: `meta` is text, so `/meta/code` is malformed, not missing.
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1","meta":"text"}]}"#,
        Some("/lines"),
        fields.clone(),
    );
    assert_eq!(one.code(), "INVALID_VALUE");
    // An array element that is not a record is malformed, not a record of missing fields.
    let one = One::new(
        "json",
        br#"{"lines":[7]}"#,
        Some("/lines"),
        json!({"id":nullable(string("/id"))}),
    );
    assert_eq!(one.code(), "INVALID_VALUE");

    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1"}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"code":string("/code")}),
    );
    assert_eq!(one.code(), "NULL_REQUIRED");
}

#[test]
fn json_empty_string_is_not_null_and_mistyped_values_fail() {
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1","note":""}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"note":nullable(string("/note"))}),
    );
    assert_eq!(one.read().unwrap()[0].fields["note"], s(""));
    for (field, value) in [
        (nullable(dec("/v")), json!("")),
        (nullable(string("/v")), json!(12)),
        (nullable(string("/v")), json!(true)),
        (nullable(dec("/v")), json!(true)),
        (nullable(date("/v")), json!(20261112)),
        (nullable(int("/v")), json!(true)),
        (nullable(string("/v")), json!({"nested":"x"})),
    ] {
        let doc = json!({"lines":[{"id":"1","v":value}]}).to_string();
        let one = One::new(
            "json",
            doc.as_bytes(),
            Some("/lines"),
            json!({"id":string("/id"),"v":field}),
        );
        assert!(
            ["INVALID_VALUE", "INVALID_DECIMAL"].contains(&one.code().as_str()),
            "{value} must not coerce"
        );
    }
}

#[test]
fn json_duplicate_keys_are_detected_after_escape_decoding() {
    for doc in [
        br#"{"lines":[{"id":"1","id":"2"}]}"#.as_slice(),
        br#"{"lines":[{"id":"1"}],"\u0061":1,"a":2}"#.as_slice(),
    ] {
        let one = One::new("json", doc, Some("/lines"), json!({"id":string("/id")}));
        assert_eq!(one.code(), "DUPLICATE_JSON_KEY");
    }
}

#[test]
fn json_numeric_literals_parse_exactly_or_fail() {
    let one = One::new(
        "json",
        br#"{"lines":[{"id":"1","v":0.1},{"id":"2","v":0.01},{"id":"3","v":-0.50},{"id":"4","v":1.005},{"id":"5","v":101.10}]}"#,
        Some("/lines"),
        json!({"id":string("/id"),"v":dec("/v")}),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows[0].fields["v"], d("0.1"));
    assert_eq!(rows[0].raw["v"].to_string(), "0.1");
    assert_eq!(rows[1].fields["v"], d("0.01"));
    assert_eq!(rows[2].fields["v"], d("-0.50"));
    assert_eq!(rows[3].fields["v"], d("1.005"));
    assert_eq!(rows[4].fields["v"], d("101.10"));
    // Overflow past Decimal128's 38-digit / scale-38 ceiling fails with PRECISION_OVERFLOW; floats are never an intermediate.
    for literal in [
        "100000000000000000000000000000000000000".to_owned(),
        format!("0.{}1", "0".repeat(38)),
    ] {
        let doc = format!(r#"{{"lines":[{{"id":"1","v":{literal}}}]}}"#);
        let one = One::new(
            "json",
            doc.as_bytes(),
            Some("/lines"),
            json!({"id":string("/id"),"v":dec("/v")}),
        );
        assert_eq!(one.code(), "PRECISION_OVERFLOW", "{literal}");
    }
    for literal in ["9223372036854775808", "1.0", "1e3"] {
        let doc = format!(r#"{{"lines":[{{"id":"1","v":{literal}}}]}}"#);
        let one = One::new(
            "json",
            doc.as_bytes(),
            Some("/lines"),
            json!({"id":string("/id"),"v":int("/v")}),
        );
        assert_eq!(one.code(), "INVALID_VALUE", "{literal}");
    }
}

#[test]
fn nan_and_infinity_are_rejected_not_null() {
    for doc in [
        br#"{"lines":[{"id":"1","v":NaN}]}"#.as_slice(),
        br#"{"lines":[{"id":"1","v":Infinity}]}"#.as_slice(),
    ] {
        let one = One::new(
            "json",
            doc,
            Some("/lines"),
            json!({"id":string("/id"),"v":nullable(dec("/v"))}),
        );
        assert_eq!(one.code(), "INVALID_JSON");
    }
    for text in ["NaN", "nan", "Infinity", "-Infinity", "inf", "-inf"] {
        let doc = json!({"lines":[{"id":"1","v":text}]}).to_string();
        let one = One::new(
            "json",
            doc.as_bytes(),
            Some("/lines"),
            json!({"id":string("/id"),"v":nullable(dec("/v"))}),
        );
        assert_eq!(one.code(), "INVALID_DECIMAL", "JSON {text}");
        let csv = format!("id,v\n1,{text}\n");
        let one = One::new(
            "csv",
            csv.as_bytes(),
            None,
            json!({"id":string("id"),"v":nullable(dec("v"))}),
        );
        assert_eq!(one.code(), "INVALID_DECIMAL", "CSV {text}");
    }
}

// ------------------------------------------------------- references and fingerprints

#[test]
fn source_references_fingerprint_the_bytes_read_and_name_a_safe_binding_identity() {
    let bytes = br#"{"lines":[{"id":"1"},{"id":"2"}]}"#;
    let one = One::new("json", bytes, Some("/lines"), json!({"id":string("/id")}));
    let rows = one.read().unwrap();
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert!(rows.iter().all(|r| *r.reference.fingerprint == *digest));
    let identity = rows[0].reference.binding.to_string();
    assert!(!identity.is_empty());
    assert_ne!(
        identity, "lines",
        "binding identity is more than the source id"
    );
    let path = one.dir.path().to_string_lossy().into_owned();
    assert!(
        !identity.contains(&path),
        "binding identity must not leak machine paths"
    );
    // Stable for the same binding...
    assert_eq!(
        &*one.read().unwrap()[0].reference.binding,
        identity.as_str()
    );
    // ...and distinct when the same bytes are rebound from elsewhere.
    let copy = one.dir.path().join("copy");
    std::fs::write(&copy, bytes).unwrap();
    let mut rebound = One::new("json", bytes, Some("/lines"), json!({"id":string("/id")}));
    rebound.policy = one.policy.clone();
    rebound.bindings.get_mut("lines").unwrap().path = copy.into();
    let rows = rebound.read().unwrap();
    assert_eq!(&*rows[0].reference.fingerprint, digest.as_str());
    assert_ne!(&*rows[0].reference.binding, identity.as_str());
    std::fs::write(
        one.bindings["lines"].path.first(),
        br#"{"lines":[{"id":"1"},{"id":"3"}]}"#,
    )
    .unwrap();
    assert_ne!(
        &*one.read().unwrap()[0].reference.fingerprint,
        digest.as_str()
    );
}

// ----------------------------------------------------------------------- CSV dialect

#[test]
fn csv_rfc4180_quoting_keeps_embedded_crlf_quotes_and_delimiters() {
    let one = One::new(
        "csv",
        b"id,note\r\n1,\"say \"\"hi\"\", ok\r\nnext\"\r\n2,plain\r\n",
        None,
        json!({"id":string("id"),"note":string("note")}),
    );
    let rows = one.read().unwrap();
    assert_eq!(rows[0].fields["note"], s("say \"hi\", ok\r\nnext"));
    assert_eq!(rows[0].reference.location, "record:2");
    assert_eq!(rows[1].fields["note"], s("plain"));
    assert_eq!(rows[1].reference.location, "record:3");
}

#[test]
fn csv_malformed_quoting_fails() {
    for csv in [
        b"id,note\n1,\"unterminated\n".as_slice(),
        b"id,note\n1,stray\"quote\n".as_slice(),
        b"id,note\n1,\"closed\"trailing\n".as_slice(),
    ] {
        let one = One::new(
            "csv",
            csv,
            None,
            json!({"id":string("id"),"note":string("note")}),
        );
        assert_eq!(
            one.code(),
            "INVALID_CSV",
            "{}",
            String::from_utf8_lossy(csv)
        );
    }
}

#[test]
fn csv_ragged_and_blank_records_fail_instead_of_being_skipped() {
    for csv in [
        b"id,note\n1,a\n\n2,b\n".as_slice(),
        b"id,note\n1,a,extra\n".as_slice(),
        b"id,note\n1\n".as_slice(),
        b"".as_slice(),
    ] {
        let one = One::new(
            "csv",
            csv,
            None,
            json!({"id":string("id"),"note":string("note")}),
        );
        assert_eq!(
            one.code(),
            "INVALID_CSV",
            "{:?}",
            String::from_utf8_lossy(csv)
        );
    }
}

#[test]
fn csv_dialect_and_schema_are_explicit() {
    let fields = json!({"id":string("id"),"note":string("note")});
    let one = One::new("csv", b"id;note\n1;'a;b'\n", None, fields.clone())
        .setting("delimiter", json!(";"))
        .setting("quote", json!("'"));
    assert_eq!(one.read().unwrap()[0].fields["note"], s("a;b"));
    // A misspelt setting must not silently fall back to the default dialect.
    let one =
        One::new("csv", b"id;note\n1;a\n", None, fields.clone()).setting("delimeter", json!(";"));
    assert_eq!(one.code(), "INVALID_BINDING");
    let one =
        One::new("csv", b"id,note\n1,\n", None, fields.clone()).setting("null_tokens", json!([7]));
    assert_eq!(one.code(), "INVALID_BINDING");
    let one =
        One::new("csv", b"id,note\n1,a\n", None, fields.clone()).setting("delimiter", json!("\""));
    assert_eq!(one.code(), "INVALID_BINDING");
    let one = One::new(
        "json",
        br#"{"id":"1","note":"a"}"#,
        None,
        json!({"id":string("/id"),"note":string("/note")}),
    )
    .setting("delimiter", json!(";"));
    assert_eq!(one.code(), "INVALID_BINDING");
    assert_eq!(
        One::new("csv", b"id,note,note\n1,a,b\n", None, fields.clone()).code(),
        "INVALID_CSV"
    );
    assert_eq!(
        One::new("csv", b"id,text\n1,a\n", None, fields.clone()).code(),
        "INVALID_PROJECTION"
    );
    assert_eq!(
        One::new("csv", b"id,note\n1,\xff\n", None, fields.clone()).code(),
        "INVALID_CSV"
    );
    // Extra columns are allowed; the declared schema is what gets projected.
    let rows = One::new("csv", b"extra,id,note\nz,1,a\n", None, fields)
        .read()
        .unwrap();
    assert_eq!(rows[0].fields.len(), 2);
}

#[test]
fn csv_null_token_and_backslash_escaping_follow_the_bundle_contract() {
    let one = One::keyed(
        "csv",
        b"n,note\n1,\\N\n2,\"\\N\"\n3,\\\\N\n4,\\\\x\n5,\\x\n6,\n7,\"A\nB\"\n",
        None,
        json!({"n":string("n"),"note":nullable(string("note"))}),
        &["n"],
    );
    let rows = one.read().unwrap();
    let notes: Vec<_> = rows.iter().map(|r| r.fields["note"].clone()).collect();
    assert_eq!(
        notes,
        vec![
            Value::Null,
            Value::Null,
            s("\\N"),
            s("\\x"),
            s("\\x"),
            s(""),
            s("A\nB"),
        ]
    );
    assert_eq!(
        rows[2].raw["note"],
        json!("\\\\N"),
        "raw keeps the observed text"
    );
    let one = One::new(
        "csv",
        b"id,note\n1,\\N\n",
        None,
        json!({"id":string("id"),"note":string("note")}),
    );
    assert_eq!(one.code(), "NULL_REQUIRED");
}

#[test]
fn dates_accept_only_iso_calendar_text() {
    let ok = One::new(
        "csv",
        b"id,day\n1,2026-11-12\n",
        None,
        json!({"id":string("id"),"day":date("day")}),
    );
    assert_eq!(
        ok.read().unwrap()[0].fields["day"],
        Value::Date {
            value: "2026-11-12".into()
        }
    );
    for text in [
        "2026/11/12",
        "12/11/2026",
        "2026-1-2",
        "20261112",
        "2026-11-12T00:00:00",
        " 2026-11-12",
        "2025-02-29",
    ] {
        let csv = format!("id,day\n1,{text}\n");
        let one = One::new(
            "csv",
            csv.as_bytes(),
            None,
            json!({"id":string("id"),"day":nullable(date("day"))}),
        );
        assert_eq!(one.code(), "INVALID_VALUE", "{text:?}");
    }
}

// --------------------------------------------------------------------------- identity

#[test]
fn null_or_duplicate_identity_fails_before_publication() {
    let one = One::new(
        "csv",
        b"id,note\n\\N,a\n",
        None,
        json!({"id":nullable(string("id")),"note":string("note")}),
    );
    assert_eq!(one.code(), "NULL_IDENTITY");
    let one = One::keyed(
        "csv",
        b"supplier,id\nA,1\nB,1\nA,1\n",
        None,
        json!({"supplier":string("supplier"),"id":string("id")}),
        &["supplier", "id"],
    );
    assert_eq!(one.code(), "DUPLICATE_IDENTITY");
    // Empty text is a real key value, distinct from null.
    let one = One::new("csv", b"id\n\"\"\n", None, json!({"id":string("id")}));
    assert_eq!(one.read().unwrap()[0].fields["id"], s(""));
}

// ------------------------------------------------------------------------ read roots

#[test]
#[cfg(unix)]
fn read_roots_refuse_escapes_before_access() {
    let one = One::new("json", br#"{"id":"1"}"#, None, json!({"id":string("/id")}));
    let root = one.dir.path();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret"), br#"{"id":"1"}"#).unwrap();
    std::fs::create_dir(root.join("real")).unwrap();
    std::fs::write(root.join("real/input"), br#"{"id":"1"}"#).unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("linked")).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("away")).unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret"), root.join("away-file")).unwrap();
    for path in [
        outside.path().join("secret"),
        outside.path().join("does-not-exist"),
        root.join("real/../input"),
        root.join("linked/input"),
        root.join("away/secret"),
        root.join("away-file"),
    ] {
        let mut bindings = one.bindings.clone();
        bindings.get_mut("lines").unwrap().path = path.clone().into();
        assert_eq!(
            read_sources(&one.recipe, &bindings, &one.policy, &go())
                .unwrap_err()
                .code,
            "POLICY_DENIED",
            "{}",
            path.display()
        );
    }
    let mut bindings = one.bindings.clone();
    bindings.get_mut("lines").unwrap().path = root.join("real/input").into();
    assert!(read_sources(&one.recipe, &bindings, &one.policy, &go()).is_ok());
}

#[test]
fn a_missing_file_is_an_access_problem_that_names_no_path() {
    let one = One::new("csv", b"id\n1\n", None, json!({"id":string("id")}));
    for missing in ["absent.csv", "absent/input.csv"] {
        let mut bindings = one.bindings.clone();
        bindings.get_mut("lines").unwrap().path = one.dir.path().join(missing).into();
        let read = read_sources(&one.recipe, &bindings, &one.policy, &go()).unwrap_err();
        let run = ExecutionContext::default().run(&one.recipe, &bindings, &one.policy, &go());
        let report = validate_bound(&one.recipe, &bindings, &one.policy, DataChecks::None);
        let access = report.checks.iter().find(|c| c.id == "access").unwrap();
        for error in [
            &read,
            &run.diagnostics[0],
            access.diagnostic.as_ref().unwrap(),
        ] {
            assert_eq!(error.code, "SOURCE_ACCESS", "{error:?}");
            assert_eq!(error.message, "the bound file does not exist");
        }
        for error in [&run.diagnostics[0], access.diagnostic.as_ref().unwrap()] {
            assert_eq!(error.subject.as_deref(), Some("source:lines"));
        }
    }
    let mut policy = one.policy.clone();
    policy
        .allowed_read_roots
        .insert(0, one.dir.path().join("absent"));
    let error = read_sources(&one.recipe, &one.bindings, &policy, &go()).unwrap_err();
    assert_eq!(error.code, "SOURCE_ACCESS");
    assert!(error.message.contains("allowed read root"), "{error:?}");
}

#[test]
#[cfg(unix)]
fn non_regular_files_are_refused_without_blocking() {
    let one = One::new("csv", b"id\n1\n", None, json!({"id":string("id")}));
    let fifo = one.dir.path().join("fifo");
    let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut bindings = one.bindings.clone();
    bindings.get_mut("lines").unwrap().path = fifo.into();
    assert_eq!(
        read_sources(&one.recipe, &bindings, &one.policy, &go())
            .unwrap_err()
            .code,
        "SOURCE_ACCESS"
    );
}

// ---------------------------------------------------------------------------- limits

fn lines_and_components(root: &Path, lines: &str, components: &str) -> (Recipe, Bindings) {
    std::fs::write(root.join("lines.json"), lines).unwrap();
    std::fs::write(root.join("components.csv"), components).unwrap();
    let recipe = recipe(
        vec![
            source(
                "lines",
                Some("/lines"),
                json!({"supplier":header(string("/supplier")),"invoice":header(string("/invoice")),"id":string("/id"),"billed":dec("/billed")}),
                &["supplier", "invoice", "id"],
            ),
            source(
                "components",
                None,
                json!({"id":string("id"),"supplier":string("supplier"),"invoice":string("invoice"),"line":string("line"),"amount":dec("amount")}),
                &["id"],
            ),
        ],
        vec![
            json!({"id":"parts","from":"lines","to":"components","from_keys":["supplier","invoice","id"],"to_keys":["supplier","invoice","line"],"cardinality":"one_to_many"}),
        ],
        vec![
            json!({"id":"review","anchor":"lines","columns":[{"name":"id","expr":{"op":"field","source":"lines","field":"id","path":[]}},{"name":"billed","expr":{"op":"field","source":"lines","field":"billed","path":[]}}]}),
        ],
    );
    let bindings = BTreeMap::from([
        ("lines".into(), binding(root.join("lines.json"), "json")),
        (
            "components".into(),
            binding(root.join("components.csv"), "csv"),
        ),
    ]);
    (recipe, bindings)
}
const LINES: &str = r#"{"supplier":"A","invoice":"A1","lines":[{"id":"1","billed":110},{"id":"2","billed":"20.00"}]}"#;
const COMPONENTS: &str = "id,supplier,invoice,line,amount\nc1,A,A1,1,1\nc2,A,A1,1,2\nc3,A,A1,1,3\n";

#[test]
fn row_limits_distinguish_invoice_lines_components_and_lookups() {
    let dir = tempfile::tempdir().unwrap();
    let (recipe, bindings) = lines_and_components(dir.path(), LINES, COMPONENTS);
    let mut policy = policy(dir.path());
    policy.limits.lookup_rows = 1;
    let rows = read_sources(&recipe, &bindings, &policy, &go()).unwrap();
    assert_eq!((rows["lines"].len(), rows["components"].len()), (2, 3));
    policy.limits.anchor_rows = 1;
    assert_eq!(
        read_sources(&recipe, &bindings, &policy, &go())
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
    policy.limits = Limits::default();
    policy.limits.component_rows = 2;
    assert_eq!(
        read_sources(&recipe, &bindings, &policy, &go())
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
}

#[test]
fn aggregate_encoded_input_is_counted_across_sources() {
    let dir = tempfile::tempdir().unwrap();
    let (recipe, bindings) = lines_and_components(dir.path(), LINES, COMPONENTS);
    let mut policy = policy(dir.path());
    policy.limits.file_bytes = LINES.len().max(COMPONENTS.len());
    policy.limits.input_bytes = LINES.len() + COMPONENTS.len();
    assert!(read_sources(&recipe, &bindings, &policy, &go()).is_ok());
    policy.limits.input_bytes -= 1;
    assert_eq!(
        read_sources(&recipe, &bindings, &policy, &go())
            .unwrap_err()
            .code,
        "RESOURCE_LIMIT"
    );
}

#[test]
fn field_token_and_depth_limits_apply_to_json_and_csv() {
    let mut one = One::new(
        "csv",
        b"id,note\n1,\"ab\ncd\"\n",
        None,
        json!({"id":string("id"),"note":string("note")}),
    );
    one.policy.limits.field_bytes = 4;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    one.policy.limits.field_bytes = 5;
    assert!(one.read().is_ok());
    // Unprojected columns are still bounded while reading.
    let mut one = One::new(
        "csv",
        b"id,unused\n1,abcdefgh\n",
        None,
        json!({"id":string("id")}),
    );
    one.policy.limits.field_bytes = 4;
    assert_eq!(one.code(), "RESOURCE_LIMIT");

    let mut one = One::new(
        "json",
        br#"{"id":"1","unused":123456789}"#,
        None,
        json!({"id":string("/id")}),
    );
    one.policy.limits.field_bytes = 8;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    let nested = format!(
        r#"{{"id":"1","deep":{}{}}}"#,
        "[".repeat(64),
        "]".repeat(64)
    );
    let one = One::new("json", nested.as_bytes(), None, json!({"id":string("/id")}));
    assert_eq!(one.code(), "RESOURCE_LIMIT", "default depth is 64");
    let nested = format!(
        r#"{{"id":"1","deep":{}{}}}"#,
        "[".repeat(63),
        "]".repeat(63)
    );
    let one = One::new("json", nested.as_bytes(), None, json!({"id":string("/id")}));
    assert!(one.read().is_ok());
}

// ---------------------------------------------------------------- public run seam

#[test]
fn public_run_retains_original_projected_values_and_references_per_line() {
    let dir = tempfile::tempdir().unwrap();
    let (recipe, bindings) = lines_and_components(dir.path(), LINES, COMPONENTS);
    let report = ExecutionContext::default().run(&recipe, &bindings, &policy(dir.path()), &go());
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(
        report.tables["review"].len(),
        2,
        "components never add lines"
    );
    let digest: String = Sha256::digest(LINES.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let evidence: Vec<_> = report
        .evidence
        .iter()
        .filter(|e| e["output"] == "review")
        .collect();
    assert_eq!(evidence.len(), 2);
    let first = evidence
        .iter()
        .find(|e| e["source"]["location"] == "/lines/0")
        .unwrap();
    assert_eq!(first["source"]["fingerprint"], json!(digest));
    assert_eq!(first["source"]["source"], "lines");
    // The exact observed lexeme survives beside the typed 110.00.
    assert_eq!(first["original"]["billed"].to_string(), "110");
    assert_eq!(first["original"]["supplier"], "A");
    let second = evidence
        .iter()
        .find(|e| e["source"]["location"] == "/lines/1")
        .unwrap();
    assert_eq!(second["original"]["billed"], "20.00");
    let parts = &first["relationships"][0];
    assert_eq!(parts["candidate_count"], 3);
    let mut observed: Vec<_> = parts["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["reference"]["location"].as_str().unwrap().to_owned(),
                c["raw"]["amount"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    observed.sort();
    assert_eq!(
        observed,
        [("record:2", "1"), ("record:3", "2"), ("record:4", "3")]
            .map(|(l, a)| (l.to_owned(), a.to_owned()))
    );
}

#[test]
fn orphan_detail_is_reported_in_diagnostics_not_turned_into_lines() {
    let dir = tempfile::tempdir().unwrap();
    let components = format!("{COMPONENTS}c4,A,A1,9,4\nc5,B,A1,1,5\n");
    let (recipe, bindings) = lines_and_components(dir.path(), LINES, &components);
    let report = ExecutionContext::default().run(&recipe, &bindings, &policy(dir.path()), &go());
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.tables["review"].len(), 2);
    let orphan = report
        .diagnostics
        .iter()
        .find(|d| d.code == "ORPHAN_DETAIL")
        .expect("orphan diagnostic");
    let context: Json = serde_json::from_str(orphan.context.as_deref().unwrap()).unwrap();
    assert_eq!(context["source"], "components");
    assert_eq!(context["count"], 2);
    assert_eq!(context["severity"], "warning");
    let locations: Vec<_> = context["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["location"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(locations, vec!["record:5", "record:6"]);
    assert!(
        !orphan.message.contains("c4"),
        "values are omitted by default"
    );
}

#[test]
fn public_run_fails_without_tables_on_source_contract_violations() {
    for (lines, components, code) in [
        (
            r#"{"supplier":"A","invoice":"A1","lines":[{"id":"1","billed":1,"id":"2"}]}"#,
            COMPONENTS,
            "DUPLICATE_JSON_KEY",
        ),
        (
            r#"{"supplier":"A","invoice":"A1","lines":[{"id":"1","billed":1},{"id":"1","billed":2}]}"#,
            COMPONENTS,
            "DUPLICATE_IDENTITY",
        ),
        (
            LINES,
            "id,supplier,invoice,line,amount\nc1,A,A1,1\n",
            "INVALID_CSV",
        ),
        (
            r#"{"supplier":"A","invoice":"A1","lines":[{"id":"1","billed":"not-a-number"}]}"#,
            COMPONENTS,
            "INVALID_DECIMAL",
        ),
        (
            r#"{"supplier":"A","invoice":"A1","lines":[{"id":"1","billed":100000000000000000000000000000000000000}]}"#,
            COMPONENTS,
            "PRECISION_OVERFLOW",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (recipe, bindings) = lines_and_components(dir.path(), lines, components);
        let report =
            ExecutionContext::default().run(&recipe, &bindings, &policy(dir.path()), &go());
        assert_eq!(report.status.as_str(), "failed");
        assert!(report.tables.is_empty() && report.evidence.is_empty());
        assert_eq!(report.diagnostics[0].code, code);
        assert_eq!(report.manifest["complete"], false);
    }
    let dir = tempfile::tempdir().unwrap();
    let (recipe, bindings) = lines_and_components(dir.path(), LINES, COMPONENTS);
    let report = ExecutionContext::default().run(
        &recipe,
        &bindings,
        &policy(dir.path()),
        &AtomicBool::new(true),
    );
    assert_eq!(report.status.as_str(), "cancelled");
    assert!(report.tables.is_empty());
}

#[test]
fn nested_json_inherits_late_parents_and_keeps_raw_positions() {
    let mut one = One::new(
        "json",
        br#"{"docs":[{"items":[]},{"items":[{"lines":[]},
            {"lines":[{"id":"a","amount":123456789012345.6789}],"sku":"P"}],"key":"B"}]}"#,
        Some("/docs"),
        json!({"id":string("/id"),"sku":string("/sku"),"invoice":string("/key"),"amount":dec("/amount")}),
    );
    let mut source = serde_json::to_value(&one.recipe.sources[0]).unwrap();
    source["projection"]["each"] =
        json!([{"path":"/items","inherit":["invoice"]},{"path":"/lines","inherit":["sku"]}]);
    one.recipe.sources[0] = serde_json::from_value(source).unwrap();
    let rows = one.read().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reference.location, "/docs/1/items/1/lines/0");
    assert_eq!(rows[0].fields["invoice"], s("B"));
    assert_eq!(rows[0].fields["sku"], s("P"));
    assert_eq!(rows[0].fields["amount"], d("123456789012345.6789"));
}

fn nested_lines(bytes: &[u8]) -> One {
    let mut one = One::new("json", bytes, Some(""), json!({"id":string("/id")}));
    one.recipe.sources[0].projection.each.push(ChildArray {
        path: "/lines".into(),
        inherit: vec![],
    });
    one
}

#[test]
fn nested_children_are_required_arrays_even_when_no_rows_are_emitted() {
    assert!(
        nested_lines(br#"[{"lines":[]}]"#)
            .read()
            .unwrap()
            .is_empty()
    );
    for parent in [
        r#"{}"#,
        r#"{"lines":null}"#,
        r#"{"lines":{}}"#,
        r#"{"lines":1}"#,
    ] {
        let one = nested_lines(format!(r#"[{{"lines":[]}},{}]"#, parent).as_bytes());
        let error = one.read().unwrap_err();
        assert_eq!(error.code, "INVALID_PROJECTION");
        assert!(error.message.contains("/1/lines"));
    }
}

#[test]
fn nested_sources_enforce_identity_structure_and_admission() {
    assert_eq!(
        nested_lines(br#"[{"lines":[],"other":{"x":0,"\u0078":1}}]"#).code(),
        "DUPLICATE_JSON_KEY"
    );
    let mut one = nested_lines(br#"[{"lines":[{"id":"a"}]},{"lines":[{"id":"b"}]}]"#);
    assert!(
        read_sources(
            &one.recipe,
            &one.bindings,
            &one.policy,
            &AtomicBool::new(true)
        )
        .unwrap_err()
        .code
            == "CANCELLED"
    );
    one.policy.limits.lookup_rows = 1;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    one.policy.limits.lookup_rows = 2;
    one.policy.limits.json_depth = 3;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    one.policy.limits.json_depth = 4;
    one.policy.limits.input_bytes = 10;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    let duplicate = nested_lines(br#"[{"lines":[{"id":"a"}]},{"lines":[{"id":"a"}]}]"#);
    assert_eq!(duplicate.code(), "DUPLICATE_IDENTITY");
}

#[test]
fn raw_invoices_reconcile_independent_grains_and_rate_windows() {
    let dir = tempfile::tempdir().unwrap();
    let recipe = Recipe::from_json(include_str!("../examples/nested_invoices.iresiphi")).unwrap();
    let invoices=br#"[
      {"products":[
        {"store_totals":[
          {"sales":[{"line_id":"a","quantity":2,"line_total":5.01}],"store_id":"X","store_total":5.04},
          {"sales":[{"line_id":"b","quantity":1,"line_total":7}],"store_id":"Y","store_total":7}
        ],"product_id":"P"},
        {"product_id":"Q","store_totals":[
          {"store_id":"X","store_total":3,"sales":[{"line_id":"c","quantity":1,"line_total":3}]},
          {"store_id":"Y","store_total":1,"sales":[]}
        ]}
      ],"header":{"invoice_id":"I","invoice_date":"2026-01-01","invoice_total":15.03}},
      {"header":{"invoice_id":"J","invoice_date":"2026-01-01","invoice_total":2},"products":[]}
    ]"#;
    let stores = br#"[{"store_id":"X","state":"A"},{"store_id":"Y","state":"B"}]"#;
    let products=br#"[{"product_id":"P","product_name":"p","category":"c"},{"product_id":"Q","product_name":"q","category":"c"}]"#;
    let rates=br#"[
        {"rate_id":"1","product_id":"P","state":"A","unit_rate":9,"valid_from":"2025-01-01","valid_to":"2026-01-01"},
        {"rate_id":"2","product_id":"P","state":"A","unit_rate":2.50,"valid_from":"2026-01-01","valid_to":"2027-01-01"},
        {"rate_id":"3","product_id":"Q","state":"A","unit_rate":3,"valid_from":"2026-01-01","valid_to":"2027-01-01"},
        {"rate_id":"4","product_id":"Q","state":"A","unit_rate":4,"valid_from":"2026-01-01","valid_to":"2027-01-01"}
    ]"#;
    let mut bindings = Bindings::new();
    let mut policy = policy(dir.path());
    policy.limits.input_bytes = 0;
    for (name, bytes) in [
        ("invoices", invoices.as_slice()),
        ("store_states", stores),
        ("products", products),
        ("rate_card", rates),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        policy.limits.input_bytes += bytes.len();
        bindings.insert(name.into(), binding(path, "json"));
    }
    for name in ["store_groups", "sales_lines"] {
        bindings.insert(name.into(), bindings["invoices"].clone());
    }
    let report = ExecutionContext::default().run(&recipe, &bindings, &policy, &go());
    assert_eq!(
        report.status.as_str(),
        "succeeded_with_unresolved",
        "{:?}",
        report.diagnostics
    );
    assert_eq!(report.manifest["bytes_read"], policy.limits.input_bytes);
    let lines = &report.tables["line_review"];
    assert_eq!(lines[0]["variance"], d("0.01"));
    assert_eq!(lines[1]["_status"], s("unmatched"));
    assert_eq!(lines[2]["_status"], s("ambiguous"));
    let groups = &report.tables["store_review"];
    assert_eq!(groups.len(), 4);
    assert_eq!(groups[0]["store_variance"], d("0.03"));
    assert_eq!(groups[3]["store_variance"], d("1"));
    let headers = &report.tables["invoice_review"];
    assert_eq!(headers[0]["header_variance"], d("0.02"));
    assert_eq!(headers[1]["header_variance"], d("2"));
    assert!(report.evidence.iter().any(|e| e["source"]["location"]
        == "/0/products/0/store_totals/0/sales/0"
        && e["original"]["line_total"].to_string() == "5.01"));
}

#[test]
fn sibling_projections_share_bytes_and_validate_unselected_subtrees() {
    let raw = br#"[{"lines":[{"id":"a"},{"id":"b"}],"other":[{"id":"z"}]}]"#;
    let mut one = nested_lines(raw);
    let mut sibling = one.recipe.sources[0].clone();
    sibling.id = "other".into();
    sibling.projection.each[0].path = "/other".into();
    one.recipe.sources.push(sibling);
    one.bindings
        .insert("other".into(), one.bindings["lines"].clone());
    let plan = iresiphi::validation::explain_bound(&one.recipe, &one.bindings, &one.policy);
    assert_eq!(
        plan["bound"]["reads"][0]["capabilities"]["snapshot"],
        "bytes_read"
    );
    one.policy.limits.input_bytes = raw.len();
    let rows = read_sources(&one.recipe, &one.bindings, &one.policy, &go()).unwrap();
    assert_eq!(rows["lines"].len(), 2);
    assert_eq!(rows["other"].len(), 1);
    assert_eq!(rows["other"][0].reference.location, "/0/other/0");
    one.policy.limits.input_bytes -= 1;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    std::fs::write(
        &one.bindings["lines"].path.first(),
        br#"[{"lines":[],"other":[],"x":{"a":1,"a":2}}]"#,
    )
    .unwrap();
    assert_eq!(one.code(), "DUPLICATE_JSON_KEY");
}

#[test]
fn nested_declarations_reject_ambiguous_inheritance_and_invalid_pointers() {
    for names in [vec!["id", "id"], vec!["unknown"]] {
        let mut one = nested_lines(b"[]");
        one.recipe.sources[0].projection.each[0].inherit =
            names.into_iter().map(String::from).collect();
        assert_eq!(one.code(), "INVALID_PROJECTION");
    }
    let mut one = nested_lines(b"[]");
    one.recipe.sources[0].projection.each[0].path = "/bad~".into();
    assert_eq!(one.code(), "INVALID_PROJECTION");
}

#[test]
fn large_nested_arrays_preserve_global_indices_and_validate_every_fragment() {
    let padding = r#"escaped " }, { \ "#.repeat(320);
    let parents: Vec<_> = (0..90)
        .map(|i| {
            let lines = if i % 3 == 0 {
                json!([])
            } else {
                json!([{"id":i.to_string()}])
            };
            json!({"lines":lines,"note":padding})
        })
        .collect();
    let bytes = serde_json::to_vec_pretty(&parents).unwrap();
    assert!(bytes.len() > 256 * 1024);
    let mut one = nested_lines(&bytes);
    let rows = one.read().unwrap();
    assert_eq!(rows.len(), 60);
    for (row, i) in rows.iter().zip((0..90).filter(|i| i % 3 != 0)) {
        assert_eq!(row.reference.location, format!("/{i}/lines/0"));
        assert_eq!(row.fields["id"], s(&i.to_string()));
    }
    one.policy.limits.lookup_rows = 59;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
    let mut bad = String::from_utf8(bytes).unwrap();
    bad.pop();
    bad.push_str(r#",{"lines":[],"extra":{"x":0,"\u0078":1}}]"#);
    assert_eq!(nested_lines(bad.as_bytes()).code(), "DUPLICATE_JSON_KEY");
    let malformed = bad.replace(r#",{"lines":[],"extra""#, r#",,{"lines":[],"extra""#);
    assert_eq!(nested_lines(malformed.as_bytes()).code(), "INVALID_JSON");
}

/// Only text can be written as nothing. In any other field an empty cell, quoted or
/// not, is a missing value, and its evidence shows the cell as it was.
#[test]
fn an_empty_csv_cell_is_missing_unless_it_is_text() {
    let field = |name: &str, kind: &str| json!({"path": name, "data_type": {"kind": kind}, "nullable": true});
    let fields = |nullable: bool| {
        let mut all = json!({
            "id": string("id"), "note": field("note", "string"), "on": field("on", "date"),
            "net": field("net", "decimal"), "units": field("units", "int64"), "paid": field("paid", "boolean"),
        });
        all["on"]["nullable"] = json!(nullable);
        all
    };
    let csv = b"id,note,on,net,units,paid\n1,,,,,\n2,,\"\",\"\",\"\",\"\"\n";
    let rows = One::new("csv", csv, None, fields(true)).read().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row.fields["note"], s(""));
        for name in ["on", "net", "units", "paid"] {
            assert_eq!(row.fields[name], Value::Null, "{name}");
            assert_eq!(row.raw[name], json!(""), "{name}");
        }
    }
    // A binding can say that blank text is missing too. Its list replaces the default.
    let one = One::new(
        "csv",
        b"id,note,on,net,units,paid\n1,,,,,\n2,\\N,,,,\n",
        None,
        fields(true),
    )
    .setting("null_tokens", json!([""]));
    let rows = one.read().unwrap();
    assert_eq!(rows[0].fields["note"], Value::Null);
    assert_eq!(rows[1].fields["note"], s("\\N"));
    assert_eq!(
        One::new("csv", csv, None, fields(false)).code(),
        "NULL_REQUIRED"
    );
}

// ------------------------------------------------------------------------- NDJSON

/// The same records as one JSON array and as lines, small and large enough to be
/// decoded on several threads.
#[test]
fn ndjson_lines_read_as_the_elements_of_a_json_array_do() {
    let fields = json!({"id":string("id"),"amount":nullable(dec("amount")),"a/b":string("a/b")});
    for (count, note) in [(3, ""), (2000, "escaped \" }, { \\ \u{e9}")] {
        let lines: Vec<String> = (0..count)
            .map(|i| {
                let amount = if i == 1 {
                    "null".into()
                } else {
                    format!("{i}.50")
                };
                let note = json!(note.repeat(10));
                format!(
                    r#"{{"id":"{i}","amount":{amount},"a/b":"x","note":{note},"deep":[{{}},1]}}"#
                )
            })
            .collect();
        let pointers =
            json!({"id":string("/id"),"amount":nullable(dec("/amount")),"a/b":string("/a~1b")});
        let array = format!("[{}]", lines.join(","));
        let expected = One::new("json", array.as_bytes(), Some(""), pointers.clone())
            .read()
            .unwrap();
        for (ending, last) in [
            ("\n", "\n"),
            ("\n", ""),
            ("\r\n", "\r\n"),
            ("\n", "\n\n \n"),
        ] {
            let file = lines.join(ending) + last;
            assert!(count < 2000 || file.len() > 256 * 1024);
            for (array, fields) in [(None, &fields), (None, &pointers), (Some(""), &pointers)] {
                let one = One::new("ndjson", file.as_bytes(), array, fields.clone());
                assert_eq!(validate_schema(&one).unwrap(), 1);
                let rows = one.read().unwrap();
                assert_eq!(rows.len(), expected.len());
                for (i, (row, expected)) in rows.iter().zip(&expected).enumerate() {
                    assert_eq!(row.fields, expected.fields);
                    assert_eq!(row.reference.location, format!("line:{}", i + 1));
                }
            }
        }
    }
    for empty in ["", "\n", " \r\n\n"] {
        let one = One::new("ndjson", empty.as_bytes(), None, fields.clone());
        assert!(one.read().unwrap().is_empty());
    }
}

fn validate_schema(one: &One) -> Result<usize> {
    iresiphi::adapters::inspect_schemas(&one.recipe, &one.bindings, &one.policy)
}

#[test]
fn a_malformed_ndjson_line_is_named() {
    let good = r#"{"id":"1"}"#;
    for (line, code, message) in [
        ("", "INVALID_JSON", "line 2 is blank"),
        (" \t", "INVALID_JSON", "line 2 is blank"),
        (
            r#"{"id":"#,
            "INVALID_JSON",
            "line 2 does not hold one complete",
        ),
        (
            r#"{"id":"2"},{"id":"4"}"#,
            "INVALID_JSON",
            "line 2 does not hold one complete",
        ),
        (
            r#"{"id":"2"}{"id":"4"}"#,
            "INVALID_JSON",
            "line 2 does not hold one complete",
        ),
        (r#"{"id":2 2}"#, "INVALID_JSON", "line 2 "),
        (r#"{"id":"2","id":"4"}"#, "DUPLICATE_JSON_KEY", "line 2 "),
    ] {
        // A long file is decoded in parts.
        for padding in [0, 300 * 1024] {
            let last = format!(r#"{{"id":"3","note":"{}"}}"#, "x".repeat(padding));
            let file = format!("{good}\n{line}\n{last}\n");
            let one = One::new("ndjson", file.as_bytes(), None, json!({"id":string("id")}));
            let error = one.read().unwrap_err();
            assert_eq!(error.code, code, "{line}: {}", error.message);
            assert!(error.message.contains(message), "{line}: {}", error.message);
        }
    }
    let misfit = One::new(
        "ndjson",
        b"{\"id\":1}\n{\"id\":\"x\"}",
        None,
        json!({"id":int("id")}),
    );
    let error = misfit.read().unwrap_err();
    assert!(error.to_string().contains("line 2, field id"), "{error}");
}

#[test]
fn an_ndjson_file_has_no_array_or_document_around_its_lines() {
    let file = br#"{"id":"1","rows":[]}"#;
    for (array, fields) in [
        (Some("/rows"), json!({"id":string("/id")})),
        (None, json!({"id":header(string("id"))})),
        (
            Some(""),
            json!({"id":string("/id"),"no":nullable(header(string("/no")))}),
        ),
    ] {
        let one = One::new("ndjson", file, array, fields);
        assert_eq!(one.code(), "INVALID_PROJECTION");
        assert_eq!(
            validate_schema(&one).unwrap_err().code,
            "INVALID_PROJECTION"
        );
    }
    let one = One::new("ndjson", file, None, json!({"id":string("id")}));
    assert_eq!(
        one.setting("delimiter", json!(",")).code(),
        "INVALID_BINDING"
    );
}

/// Arrays inside each line are located by the line, and evidence describes the file as
/// it is, also when two sources read it.
#[test]
fn nested_arrays_of_ndjson_lines_keep_the_line_and_the_fingerprint_of_the_file() {
    let file = b"{\"lines\":[]}\n{\"lines\":[{\"id\":\"a\"},{\"id\":\"b\"}]}\n";
    let digest = Sha256::digest(file)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let mut one = nested_lines(file);
    one.bindings.get_mut("lines").unwrap().adapter = Adapter::Ndjson;
    assert_eq!(validate_schema(&one).unwrap(), 1);
    let mut invoices = one.recipe.sources[0].clone();
    invoices.id = "more".into();
    one.bindings
        .insert("more".into(), one.bindings["lines"].clone());
    for shared in [false, true] {
        if shared {
            one.recipe.sources.push(invoices.clone());
        }
        let rows = one.read().unwrap();
        let places: Vec<_> = rows.iter().map(|r| r.reference.location.as_str()).collect();
        assert_eq!(places, ["line:2/lines/0", "line:2/lines/1"]);
        assert!(rows.iter().all(|r| *r.reference.fingerprint == *digest));
    }
}

#[test]
fn columnar_files_keep_exact_values_and_match_csv() {
    use arrow_array::{Decimal128Array, RecordBatch, StringArray};
    use arrow_ipc::writer::{FileWriter, StreamWriter};
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;

    let batch = RecordBatch::try_from_iter([
        (
            "amount",
            Arc::new(
                Decimal128Array::from(vec![Some(1250), None])
                    .with_precision_and_scale(8, 3)
                    .unwrap(),
            ) as _,
        ),
        ("id", Arc::new(StringArray::from(vec!["a", "b"])) as _),
    ])
    .unwrap();
    let mut parquet = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut parquet, batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();

    let mut file = Vec::new();
    let mut writer = FileWriter::try_new(&mut file, &batch.schema()).unwrap();
    writer.write(&batch).unwrap();
    writer.finish().unwrap();

    let mut stream = Vec::new();
    let mut writer = StreamWriter::try_new(&mut stream, &batch.schema()).unwrap();
    writer.write(&batch).unwrap();
    writer.finish().unwrap();

    let projection = json!({"id":string("id"),"amount":nullable(dec("amount"))});
    let csv = One::new(
        "csv",
        b"id,amount\na,1.250\nb,\\N\n",
        None,
        projection.clone(),
    );
    let expected = csv.read().unwrap();
    for (adapter, bytes) in [("parquet", parquet), ("arrow", file), ("arrow", stream)] {
        let input = One::new(adapter, &bytes, None, projection.clone());
        let rows = input.read().unwrap();
        assert_eq!(rows.len(), expected.len());
        for (row, want) in rows.iter().zip(&expected) {
            for name in ["id", "amount"] {
                assert_eq!(row.fields.get(name), want.fields.get(name));
            }
        }
        assert_eq!(rows[1].reference.location, "record:2");
        let contents =
            iresiphi::adapters::inspect(&input.bindings["lines"], &[], &input.policy).unwrap();
        let table = &json!(contents)["tables"][0];
        assert_eq!(
            (&table["rows"], &table["columns"][0]["blank"]),
            (&json!(2), &json!(1))
        );
        assert_eq!(table["columns"][0]["reads_as"][0]["type"], "decimal");
        assert_eq!(contents.tables.len(), 1);

        let wrong = One::new(adapter, &bytes, None, json!({"id":int("amount")}));
        assert_eq!(wrong.code(), "INVALID_PROJECTION");
    }
}

#[test]
fn columnar_dates_end_where_the_calendar_of_other_files_does() {
    use arrow_array::{ArrayRef, Date32Array, RecordBatch, StringArray};
    use arrow_ipc::writer::StreamWriter;
    use parquet::arrow::ArrowWriter;
    use std::sync::Arc;
    let native = |days: i32| Arc::new(Date32Array::from(vec![days])) as ArrayRef;
    let text = |day: &str| Arc::new(StringArray::from(vec![day.to_owned()])) as ArrayRef;
    let cases = [
        (native(-719_162), Some("0001-01-01")),
        (native(-719_163), None),
        (native(2_932_896), Some("9999-12-31")),
        (native(2_932_897), None),
        (text("0001-01-01"), Some("0001-01-01")),
        (text("0000-12-31"), None),
        (text("9999-12-31"), Some("9999-12-31")),
        (text("10000-01-01"), None),
    ];
    let day = json!({"path": "day", "data_type": {"kind": "date"}});
    for (column, expected) in cases {
        let id = Arc::new(StringArray::from(vec!["a"])) as ArrayRef;
        let batch = RecordBatch::try_from_iter([("id", id), ("day", column)]).unwrap();
        let mut parquet = Vec::new();
        let mut writer = ArrowWriter::try_new(&mut parquet, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        let mut arrow = Vec::new();
        let mut writer = StreamWriter::try_new(&mut arrow, &batch.schema()).unwrap();
        writer.write(&batch).unwrap();
        writer.finish().unwrap();
        for (adapter, bytes) in [("parquet", &parquet), ("arrow", &arrow)] {
            let one = One::new(
                adapter,
                bytes,
                None,
                json!({"id": string("id"), "day": day}),
            );
            match expected {
                Some(value) => {
                    let value = Value::Date {
                        value: value.into(),
                    };
                    assert_eq!(one.read().unwrap()[0].fields.get("day"), Some(&value));
                }
                None => assert_eq!(one.code(), "INVALID_VALUE", "{adapter} {batch:?}"),
            }
        }
    }
}

/// A Parquet file of old timestamps, each a day before or after 1970 and nanoseconds in it.
/// The column `other` always has one that does not fit in 64 bits. The file says that they are
/// read in `unit`. Without one it says nothing, and also has groups without columns, one with the name of a column, which
/// the schema of Arrow leaves out.
fn int96_file(times: &[Option<(i32, u64)>], unit: Option<arrow_schema::TimeUnit>) -> Vec<u8> {
    int96_file_with(times, unit, Default::default())
}

fn int96_file_with(
    times: &[Option<(i32, u64)>],
    unit: Option<arrow_schema::TimeUnit>,
    mut properties: parquet::file::properties::WriterPropertiesBuilder,
) -> Vec<u8> {
    use arrow_schema::{DataType, Field, Schema};
    use parquet::data_type::{ByteArray, ByteArrayType, Int96, Int96Type};
    use parquet::file::metadata::KeyValue;
    use parquet::{file::writer::SerializedFileWriter, schema::parser::parse_message_type};
    let int96 = |(day, nanos): (i32, u64)| {
        let mut value = Int96::new();
        let day = (day + 2_440_588) as u32;
        value.set_data(nanos as u32, (nanos >> 32) as u32, day);
        value
    };
    let empty = unit.map_or("optional group empty {} optional group at {}", |_| "");
    let columns = "required binary id (UTF8); optional int96 at; required int96 other;";
    let schema = parse_message_type(&format!("message m {{ {empty} {columns} }}")).unwrap();
    if let Some(unit) = unit {
        let time = DataType::Timestamp(unit, None);
        let read_as = Schema::new(vec![
            Field::new("id", DataType::Utf8, false),
            Field::new("at", time.clone(), true),
            Field::new("other", time, false),
        ]);
        let encoded = parquet::arrow::encode_arrow_schema(&read_as);
        let hint = KeyValue::new(parquet::arrow::ARROW_SCHEMA_META_KEY.into(), encoded);
        properties = properties.set_key_value_metadata(Some(vec![hint]));
    }
    let (schema, properties) = (schema.into(), properties.build().into());
    let mut file = Vec::new();
    let mut writer = SerializedFileWriter::new(&mut file, schema, properties).unwrap();
    // Two row groups, the second with all records, so that a later one is looked at too.
    for times in [&times[..1], times] {
        let ids =
            (0..times.len()).map(|n| ByteArray::from(format!("{}-{n}", times.len()).as_str()));
        let levels: Vec<i16> = times.iter().map(|time| i16::from(time.is_some())).collect();
        let values: Vec<_> = times.iter().flatten().copied().map(int96).collect();
        let others = vec![int96((2_932_896, 0)); times.len()];
        let mut group = writer.next_row_group().unwrap();
        let mut column = group.next_column().unwrap().unwrap();
        let ids: Vec<_> = ids.collect();
        column
            .typed::<ByteArrayType>()
            .write_batch(&ids, None, None)
            .unwrap();
        column.close().unwrap();
        for (values, levels) in [(&values, Some(levels.as_slice())), (&others, None)] {
            let mut column = group.next_column().unwrap().unwrap();
            let typed = column.typed::<Int96Type>();
            typed.write_batch(values, levels, None).unwrap();
            column.close().unwrap();
        }
        group.close().unwrap();
    }
    writer.close().unwrap();
    file
}

#[test]
fn an_old_parquet_timestamp_is_exact_or_refused() {
    const DAY: u64 = 86_400_000_000_000;
    let fields = |column: &str| {
        let at = json!({"path": column, "data_type": {"kind": "timestamp"}, "nullable": true});
        json!({"id": string("id"), "at": at})
    };
    let one = |file: &[u8], column: &str| {
        One::new("parquet", file, None, fields(column)).setting("timezone", json!("UTC"))
    };
    let (first, last) = ((-106_752, 763_145_224_192), (106_751, 85_636_854_775_807));
    let file = int96_file(
        &[None, Some(first), Some((20_000, DAY - 1)), Some(last)],
        None,
    );
    let rows = one(&file, "at").read().unwrap();
    let times: Vec<_> = rows.iter().map(|row| row.fields["at"].clone()).collect();
    let time = |value: &str| Value::Timestamp {
        value: value.into(),
    };
    let expected = [
        time("1677-09-21T00:12:43.145224192Z"),
        time("2024-10-04T23:59:59.999999999Z"),
        time("2262-04-11T23:47:16.854775807Z"),
    ];
    assert_eq!(times[2..], expected);
    let inspected = one(&file, "at");
    let contents = iresiphi::inspect(&inspected.bindings["lines"], &[], &inspected.policy);
    assert_eq!(
        contents.unwrap_err().code,
        "INVALID_TIMESTAMP",
        "the column other"
    );

    // A nanosecond before and after those, and the day that many programs write for no end.
    let outside = [(first.0, first.1 - 1), (last.0, last.1 + 1), (2_932_896, 0)];
    for outside in outside {
        let file = int96_file(&[None, Some((0, 0)), Some(outside)], None);
        let error = one(&file, "at").read().unwrap_err();
        assert_eq!(error.code, "INVALID_TIMESTAMP", "{outside:?}");
        // The first row group has one record, and a missing value counts as one too.
        assert!(
            error.message.contains("record 4, column at has"),
            "{error:?}"
        );
    }
    assert_eq!(one(&file, "other").code(), "INVALID_TIMESTAMP");

    // What the reader adds up is a signed number, and one of a larger unit has more room.
    let file = int96_file(&[None, Some((-106_752, u64::MAX))], None);
    assert_eq!(one(&file, "at").code(), "INVALID_TIMESTAMP");
    use arrow_schema::TimeUnit::{Microsecond, Millisecond, Second};
    for unit in [Second, Millisecond, Microsecond] {
        let file = int96_file(&[None, Some((2_932_896, 0))], Some(unit));
        let rows = one(&file, "at").read().unwrap();
        assert_eq!(rows[2].fields["at"], time("9999-12-31T00:00:00Z"));
    }
    // Each part is taken to the unit by itself, so this is one microsecond too early.
    let early = Some((-106_751_992, 71_945_224_191_999));
    let error = one(&int96_file(&[None, early], Some(Microsecond)), "at").read();
    let error = error.unwrap_err();
    assert_eq!(error.code, "INVALID_TIMESTAMP");
    assert!(
        error.message.contains("a 64-bit count of the unit"),
        "{error:?}"
    );
}

/// The Parquet `file` with the numbers of records that its metadata gives for each row group
/// changed to `counts`.
fn with_record_counts(file: &[u8], counts: &[i64]) -> Vec<u8> {
    use parquet::file::metadata::{ParquetMetaDataReader, ParquetMetaDataWriter};
    let bytes = bytes::Bytes::copy_from_slice(file);
    let metadata = ParquetMetaDataReader::new().parse_and_finish(&bytes);
    let metadata = metadata.unwrap();
    let groups = metadata
        .row_groups()
        .iter()
        .zip(counts)
        .map(|(group, count)| {
            let group = group.clone().into_builder().set_num_rows(*count);
            group.build().unwrap()
        });
    let groups = groups.collect();
    let metadata = metadata.into_builder().set_row_groups(groups).build();
    let footer = file[file.len() - 8..][..4].try_into().unwrap();
    let data = file.len() - 8 - u32::from_le_bytes(footer) as usize;
    let mut changed = file[..data].to_vec();
    let writer = ParquetMetaDataWriter::new(&mut changed, &metadata);
    writer.finish().unwrap();
    changed
}

#[test]
fn old_parquet_timestamps_are_read_past_a_wrong_number_of_records() {
    let fields = json!({"id": string("id"),
        "at": {"path": "at", "data_type": {"kind": "timestamp"}, "nullable": true}});
    let one = |file: &[u8]| {
        One::new("parquet", file, None, fields.clone()).setting("timezone", json!("UTC"))
    };
    let mut times = vec![Some((0, 0)); 5];
    times[1] = None;
    let good = int96_file(&times, None);
    times[3] = Some((2_932_896, 0));
    let bad = int96_file(&times, None);
    // The groups have 1 record and 5.
    for counts in [[1, 5], [3, 5], [0, 5], [1, 2], [1, 0], [1, 9]] {
        let read = one(&with_record_counts(&good, &counts)).read();
        assert_eq!(read.unwrap().len(), 6, "{counts:?}");
        let error = one(&with_record_counts(&bad, &counts)).read().unwrap_err();
        assert!(
            error.message.contains("record 5, column at has"),
            "{counts:?} {error:?}"
        );
    }
}

/// The Parquet `file` with no values in the first page of each column of the second row group,
/// which has two there, so that a reader goes on with the next page.
fn with_empty_pages(mut file: Vec<u8>, pages: usize) -> Vec<u8> {
    use parquet::file::metadata::{PageIndexPolicy, ParquetMetaDataReader};
    let bytes = bytes::Bytes::copy_from_slice(&file);
    let metadata = ParquetMetaDataReader::new()
        .with_page_index_policy(PageIndexPolicy::Required)
        .parse_and_finish(&bytes)
        .unwrap();
    let index = metadata
        .offset_index()
        .expect("the writer keeps an offset index");
    for column in &index[1] {
        for location in column.page_locations().iter().take(pages) {
            // The header has the kind of the page, its two sizes, and then the number of values.
            let mut at = location.offset as usize;
            assert_eq!(file[at..at + 2], [0x15, 0]);
            at += 2;
            for _size in 0..2 {
                at += 1;
                while file[at] >= 0x80 {
                    at += 1;
                }
                at += 1;
            }
            assert_eq!(file[at..at + 3], [0x2c, 0x15, 4]);
            file[at + 2] = 0;
        }
    }
    file
}

#[test]
fn old_parquet_timestamps_are_read_past_a_page_without_values() {
    let properties = || {
        let properties = parquet::file::properties::WriterProperties::builder();
        let properties = properties.set_dictionary_enabled(false);
        let properties = properties.set_write_batch_size(1);
        properties.set_data_page_row_count_limit(2)
    };
    let fields = json!({"id": string("id"),
        "at": {"path": "at", "data_type": {"kind": "timestamp"}, "nullable": true}});
    let read = |times: &[Option<(i32, u64)>]| {
        let file = with_empty_pages(int96_file_with(times, None, properties()), 1);
        let one = One::new("parquet", &file, None, fields.clone());
        one.setting("timezone", json!("UTC")).read()
    };
    let mut times = vec![Some((0, 0)); 7];
    times[4] = None;
    // The groups have 1 record and 7, of which the first two are in the page.
    assert_eq!(read(&times).unwrap().len(), 6);
    times[5] = Some((2_932_896, 0));
    let error = read(&times).unwrap_err();
    assert!(
        error.message.contains("record 5, column at has"),
        "{error:?}"
    );
}

#[test]
fn old_parquet_timestamps_are_read_past_two_pages_without_values_at_the_end() {
    let properties = || {
        let properties = parquet::file::properties::WriterProperties::builder();
        let properties = properties.set_dictionary_enabled(false);
        let properties = properties.set_write_batch_size(1);
        properties.set_data_page_row_count_limit(2)
    };
    let fields = json!({"id": string("id"),
        "at": {"path": "at", "data_type": {"kind": "timestamp"}, "nullable": true}});
    // The last row group has 7 records in pages of 2. Its first two pages are blanked, so the
    // records in them are gone, and the 3 left are read after them: 1 + 3 records in all.
    let times = vec![Some((0, 0)); 7];
    let mut bad = times.clone();
    bad[6] = Some((2_932_896, 0));
    let read = |times: &[Option<(i32, u64)>]| {
        let file = with_empty_pages(int96_file_with(times, None, properties()), 2);
        let one = One::new("parquet", &file, None, fields.clone());
        let mut one = one.setting("timezone", json!("UTC"));
        one.policy.limits.batch_rows = 2;
        one.read()
    };
    assert_eq!(read(&times).unwrap().len(), 4);
    let error = read(&bad).unwrap_err();
    assert_eq!(error.code, "INVALID_TIMESTAMP", "{error:?}");
}

#[test]
fn an_old_parquet_timestamp_is_looked_at_when_its_record_is_read() {
    let mut times = vec![Some((0, 0)); 3_000];
    times[2_000] = Some((2_932_896, 0));
    let file = int96_file(&times, None);
    let fields = json!({"id": string("id"),
        "at": {"path": "at", "data_type": {"kind": "timestamp"}}});
    let mut one = One::new("parquet", &file, None, fields).setting("timezone", json!("UTC"));
    let error = one.read().unwrap_err();
    assert_eq!(error.code, "INVALID_TIMESTAMP");
    assert!(
        error.message.contains("record 2002, column at has"),
        "{error:?}"
    );
    // Only as much of the column is looked at as is read.
    one.policy.limits.lookup_rows = 1_500;
    assert_eq!(one.code(), "RESOURCE_LIMIT");
}

#[test]
fn arrow_reads_negative_decimal_scale_and_checks_ipc_lengths() {
    use arrow_array::{Decimal128Array, RecordBatch, StringArray};
    use arrow_ipc::writer::StreamWriter;
    use std::sync::Arc;

    let batch = RecordBatch::try_from_iter([
        (
            "amount",
            Arc::new(
                Decimal128Array::from(vec![12])
                    .with_precision_and_scale(5, -2)
                    .unwrap(),
            ) as _,
        ),
        ("id", Arc::new(StringArray::from(vec!["a"])) as _),
    ])
    .unwrap();
    let mut stream = Vec::new();
    let mut writer = StreamWriter::try_new(&mut stream, &batch.schema()).unwrap();
    writer.write(&batch).unwrap();
    writer.finish().unwrap();

    let projection = json!({"id":string("id"),"amount":dec("amount")});
    let input = One::new("arrow", &stream, None, projection.clone());
    let csv = One::new("csv", b"id,amount\na,1200\n", None, projection.clone());
    assert_eq!(
        input.read().unwrap()[0].fields.get("amount"),
        csv.read().unwrap()[0].fields.get("amount")
    );

    let corrupt = One::new("arrow", &stream[..stream.len() - 10], None, projection);
    assert_eq!(corrupt.code(), "INVALID_ARROW");
}

// ---------------------------------------------------------------- Byte order marks

const MARK: &str = "\u{feff}";

/// The mark is no part of the text, but it is one of the bytes that were read.
#[test]
fn json_is_read_without_its_byte_order_mark_and_fingerprinted_with_it() {
    let document = format!(r#"{MARK}[{{"id":"1"}},{{"id":"2"}}]"#);
    let lines = format!("{MARK}{{\"id\":\"1\"}}\r\n{{\"id\":\"2\"}}\r\n");
    let fields = json!({"id":string("/id")});
    let held = |text: &str| {
        let mut one = One::new("json", b"", Some(""), fields.clone());
        let document = Document::new(text.as_bytes().to_vec());
        one.bindings.get_mut("lines").unwrap().path = SourceFile::from(document).into();
        one
    };
    for (one, text) in [
        (
            One::new("json", document.as_bytes(), Some(""), fields.clone()),
            &document,
        ),
        (held(&document), &document),
        (
            One::new("ndjson", lines.as_bytes(), None, fields.clone()),
            &lines,
        ),
    ] {
        assert_eq!(validate_schema(&one).unwrap(), 1);
        let (rows, reads) =
            read_sources_observed(&one.recipe, &one.bindings, &one.policy, &go()).unwrap();
        let ids: Vec<_> = rows["lines"].iter().map(|row| &row.fields["id"]).collect();
        assert_eq!(ids, [&s("1"), &s("2")]);
        let read = &reads["lines"];
        assert_eq!(read.bytes_read, text.len());
        assert_eq!(
            read.fingerprint,
            iresiphi::validation::hex(&Sha256::digest(text.as_bytes()))
        );
    }
}

#[test]
fn sources_that_share_a_nested_document_read_it_without_its_byte_order_mark() {
    let mut one = nested_lines(format!(r#"{MARK}[{{"lines":[{{"id":"1"}}]}}]"#).as_bytes());
    let parents = source(
        "parents",
        Some(""),
        json!({"id":string("/lines/0/id")}),
        &["id"],
    );
    one.recipe
        .sources
        .push(serde_json::from_value(parents).unwrap());
    let binding = one.bindings["lines"].clone();
    one.bindings.insert("parents".into(), binding);
    assert_eq!(validate_schema(&one).unwrap(), 2);
    let rows = read_sources(&one.recipe, &one.bindings, &one.policy, &go()).unwrap();
    assert_eq!(rows["lines"][0].fields["id"], s("1"));
    assert_eq!(rows["parents"][0].fields["id"], s("1"));
}

#[test]
fn only_one_byte_order_mark_at_the_start_of_a_json_file_is_left_out() {
    let row = r#"{"id":"1"}"#;
    for (adapter, array, text) in [
        ("json", Some(""), format!("{MARK}{MARK}[{row}]")),
        ("json", Some(""), format!(" {MARK}[{row}]")),
        ("json", Some(""), MARK.to_owned()),
        ("ndjson", None, format!("{MARK}{MARK}{row}")),
        ("ndjson", None, format!("{row}\n{MARK}{row}")),
        ("ndjson", None, format!("{MARK}\n{row}")),
    ] {
        let one = One::new(adapter, text.as_bytes(), array, json!({"id":string("/id")}));
        assert_eq!(one.code(), "INVALID_JSON", "{text:?}");
        assert_eq!(validate_schema(&one).unwrap_err().code, "INVALID_JSON");
    }
    // An NDJSON file with nothing else has no records.
    let empty = One::new("ndjson", MARK.as_bytes(), None, json!({"id":string("/id")}));
    assert!(empty.read().unwrap().is_empty());
}
