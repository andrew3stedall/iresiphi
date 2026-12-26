//! Common recipe, CSV binding, policy and value-text helpers shared by the
//! lookup and uniqueness suites (`agreeing_candidates.rs`, `range_keys.rs`,
//! `unique_keys.rs`).
#![allow(dead_code)]

use iresiphi::{
    Binding, Policy, Recipe,
    model::{Adapter, Value},
};
use serde_json::Value as Json;
use std::{collections::BTreeMap, fs, path::Path};

pub fn recipe_from(value: Json) -> Recipe {
    Recipe::from_json(&value.to_string()).expect("valid recipe document")
}

pub fn csv_file_binding(path: &Path) -> Binding {
    Binding {
        path: path.to_path_buf().into(),
        adapter: Adapter::Csv,
        settings: BTreeMap::new(),
    }
}

pub fn csv_binding(dir: &Path, name: &str, contents: &str) -> Binding {
    let path = dir.join(format!("{name}.csv"));
    fs::write(&path, contents).unwrap();
    csv_file_binding(&path)
}

pub fn test_policy(root: &Path) -> Policy {
    Policy {
        allowed_read_roots: vec![root.to_path_buf()],
        allowed_output_roots: vec![root.to_path_buf()],
        ..Policy::default()
    }
}

pub fn str_val(v: &Value) -> Option<&str> {
    match v {
        Value::String { value }
        | Value::Decimal { value, .. }
        | Value::Int64 { value }
        | Value::Date { value } => Some(value.as_str()),
        Value::Null => None,
        other => panic!("unexpected value {other:?}"),
    }
}
