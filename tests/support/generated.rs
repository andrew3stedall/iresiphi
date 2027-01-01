//! Fixtures from `scripts/generate_fixture.py`, and bundle digests that do not
//! depend on where the fixture was written or how long the run took. Shared by
//! the multi-core suites: `parallel.rs`, `parallel_cores.rs` and
//! `parallel_cancel.rs`.
#![allow(dead_code)]
use iresiphi::model::*;
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub struct Generated {
    pub dir: tempfile::TempDir,
    pub recipe: Recipe,
    pub bindings: Bindings,
    pub policy: Policy,
}
impl Generated {
    pub fn root(&self) -> PathBuf {
        self.dir.path().join("fixture")
    }
    pub fn destination(&self, name: &str) -> PathBuf {
        self.root().join(name)
    }
    pub fn file(&self, source: &str) -> PathBuf {
        self.bindings[source].path.first().clone()
    }
}

/// Run the deterministic generator with `args` and load what it wrote.
pub fn generate(args: &[&str]) -> Generated {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("fixture");
    let status = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/generate_fixture.py"
        ))
        .arg(&root)
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("python3 runs scripts/generate_fixture.py");
    assert!(status.success(), "generate_fixture.py {args:?}");
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    // Pin the budgets that depend on available memory for repeatable bundle digests.
    let mut policy: Json = serde_json::from_str(&read("policy.json")).unwrap();
    let limits = policy["limits"].as_object_mut().unwrap();
    for (name, value) in [
        ("engine_bytes", 256 << 20),
        ("file_bytes", 256 << 20),
        ("input_bytes", 256 << 20),
        ("retained_bytes", 256 << 20),
        ("output_bytes", 512 << 20),
        ("anchor_rows", 1_000_000),
        ("lookup_rows", 1_000_000),
        ("component_rows", 10_000_000),
        ("candidate_pairs", 10_000_000),
    ] {
        limits.entry(name).or_insert(Json::from(value));
    }
    Generated {
        recipe: Recipe::from_json(&read("recipe.iresiphi")).unwrap(),
        bindings: serde_json::from_str(&read("bindings.json")).unwrap(),
        policy: serde_json::from_value(policy).unwrap(),
        dir,
    }
}

/// Keys whose values are timings, process measurements or run-owned paths.
const VOLATILE: &[&str] = &[
    "run_id",
    "bundle",
    "cleanup",
    "elapsed_ms",
    "peak_rss",
    "phases_us",
    "timings_ms",
    "engine_peak_reservation",
    "admission",
];
fn stable(value: &mut Json) {
    match value {
        Json::Object(map) => {
            map.retain(|key, _| !VOLATILE.contains(&key.as_str()) && !key.ends_with("_us"));
            map.values_mut().for_each(stable);
        }
        Json::Array(items) => items.iter_mut().for_each(stable),
        _ => {}
    }
}

/// Replace the fixture root and each source's path-derived binding identity
/// with fixed names, so a digest is the same wherever the fixture lives.
fn placeless(text: &str, root: &Path, bindings: &BTreeMap<String, String>) -> String {
    let mut text = text.replace(root.to_str().unwrap(), "<root>");
    for (source, binding) in bindings {
        text = text.replace(binding.as_str(), &format!("binding:<{source}>"));
    }
    text
}

/// SHA-256 of every file in a committed bundle. The manifest is digested
/// without its volatile keys; every other file is digested as written, apart
/// from the fixture root and binding identities.
pub fn bundle_digest(fixture: &Generated, bundle: &Path) -> BTreeMap<String, String> {
    let manifest: Json =
        serde_json::from_slice(&std::fs::read(bundle.join("manifest.json")).unwrap()).unwrap();
    let bindings: BTreeMap<String, String> = manifest["sources"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, read)| (id.clone(), read["binding"].as_str().unwrap().to_owned()))
        .collect();
    let root = fixture.root();
    let mut digests = BTreeMap::new();
    for entry in std::fs::read_dir(bundle).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = placeless(&std::fs::read_to_string(&path).unwrap(), &root, &bindings);
        let text = if name == "manifest.json" {
            let mut manifest: Json = serde_json::from_str(&text).unwrap();
            stable(&mut manifest);
            // The same in every version of the package, so that a new one keeps the digests.
            manifest["package_version"] = "0.1.0".into();
            serde_json::to_string_pretty(&manifest).unwrap()
        } else {
            text
        };
        digests.insert(name, hex(&Sha256::digest(text.as_bytes())));
    }
    digests
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Every diagnostic as code, phase, subject and message, which do not carry
/// paths or timings.
pub fn diagnostics(report: &iresiphi::RunReport) -> Vec<Json> {
    report
        .diagnostics
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code,
                "phase": d.phase,
                "subject": d.subject,
                "message": d.message,
                "affected_count": d.affected_count,
            })
        })
        .collect()
}

/// Thread ids of this process.
pub fn threads() -> std::collections::BTreeSet<String> {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .map(|task| task.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}
