//! Many random recipes give what they gave before. What each came to is kept in
//! `tests/fixtures/expected_results.txt`, as a digest of every table, every evidence record,
//! every count and every word of an error. The first ones were made by calculating one record
//! after another, so they do not depend on how records are held or split between threads.
//!
//! After a change that is meant to give something else, run these tests with
//! `IRESIPHI_WRITE_EXPECTED=1` to write the digests again, and say in the commit what changed.
//! To see what differs, set `IRESIPHI_CASES_TO` to a folder, run the tests with and without the
//! change, and compare what they left there.
use iresiphi::{ExecutionContext, model::*, sink::BundleFormat};
use random_recipes::Random;
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[path = "support/random_recipes.rs"]
mod random_recipes;
#[path = "support/workbook.rs"]
mod workbooks;

/// The first case and how many there are, for a longer run or for a single one.
const FIRST: &str = "IRESIPHI_CASE_FIRST";
const COUNT: &str = "IRESIPHI_CASE_COUNT";
/// The random cases whose digests are kept.
const USUAL: usize = 40;

#[test]
fn random_cases_give_what_they_gave() {
    let number = |name: &str, usual: usize| {
        let set = std::env::var(name).ok();
        set.map_or(usual, |text| text.parse().expect("a number"))
    };
    let first = number(FIRST, 0);
    let count = number(COUNT, USUAL);
    let cases = (first..first + count).map(|seed| {
        let again = format!("random {seed}");
        (again, random_recipes::case(seed as u64))
    });
    let counts = run_all("random", cases.collect());
    // The usual cases say something only when most recipes can run, and limits are reached.
    println!("{counts:#?}");
    if (first, count) == (0, USUAL) {
        assert_eq!(counts.refused, 0, "{counts:?}");
        assert!(counts.succeeded > count, "{counts:?}");
        assert!(counts.failed["RESOURCE_LIMIT"] > count / 2, "{counts:?}");
        assert_eq!(counts.sources.len(), 7, "{counts:?}");
    }
}

#[test]
fn rare_cases_give_what_they_gave() {
    let cases = random_recipes::rare_recipes::cases();
    let count = cases.len();
    let named = cases
        .into_iter()
        .map(|(name, case)| (format!("rare {name}"), case));
    let counts = run_all("rare", named.collect());
    println!("{counts:#?}");
    // Most of them can run.
    assert_eq!(counts.refused, 0, "{counts:?}");
    assert!(counts.succeeded > count, "{counts:?}");
}

/// Where the digests are.
fn expected_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/expected_results.txt")
}

/// The digest of each case by its name.
fn expected() -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(expected_file()).unwrap_or_default();
    let lines = text.lines().map(|line| line.rsplit_once(' ').unwrap());
    lines
        .map(|(name, digest)| (name.into(), digest.into()))
        .collect()
}

/// Run these cases, each with its name, and compare what came out with what is kept of them.
/// The names of cases of one `kind` start with it.
fn run_all(kind: &str, cases: Vec<(String, random_recipes::Case)>) -> Counts {
    let expected = expected();
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let (next, done) = (
        AtomicUsize::new(0),
        Mutex::new((Counts::default(), BTreeMap::new())),
    );
    let kept = std::env::var_os("IRESIPHI_CASES_TO").map(PathBuf::from);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let nth = next.fetch_add(1, Ordering::Relaxed);
                    let Some((name, case)) = cases.get(nth) else {
                        return;
                    };
                    let own = root.join(format!("{nth:08}"));
                    case.write(&own.join("case"));
                    let ran = run(&own.join("case"), &own.join("results"));
                    let text = serde_json::to_string_pretty(&ran).unwrap();
                    if let Some(kept) = &kept {
                        std::fs::write(kept.join(format!("{name}.json")), &text).unwrap();
                    }
                    let digest = Sha256::digest(&text);
                    let digest = digest[..16].iter().map(|byte| format!("{byte:02x}"));
                    let mut done = done.lock().unwrap();
                    ran.iter().for_each(|run| done.0.add(&run["report"]));
                    done.1.insert(name.clone(), digest.collect::<String>());
                }
            });
        }
    });
    let (counts, digests) = done.into_inner().unwrap();
    if std::env::var_os("IRESIPHI_WRITE_EXPECTED").is_some() {
        // Both tests write the file, one after the other.
        static WRITING: Mutex<()> = Mutex::new(());
        let _writing = WRITING.lock().unwrap();
        let mut all = self::expected();
        all.retain(|name, _| !name.starts_with(kind));
        all.extend(digests);
        let lines = all
            .iter()
            .map(|(name, digest)| format!("{name} {digest}\n"));
        std::fs::write(expected_file(), lines.collect::<String>()).unwrap();
        return counts;
    }
    let differ = digests.iter().filter(|(name, digest)| {
        // Nothing is kept of the other cases of a longer run.
        expected
            .get(*name)
            .is_some_and(|expected| expected != *digest)
    });
    let differ: Vec<&String> = differ.map(|(name, _)| name).collect();
    assert!(differ.is_empty(), "these give something else: {differ:?}");
    counts
}

fn read_json(path: &Path) -> Json {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Run the case in `folder`, with and without limits that it may not stay within, and give
/// what came out each time. Its bundles go to `to`.
fn run(folder: &Path, to: &Path) -> Vec<Json> {
    let part = |name: &str| read_json(&folder.join(name));
    std::fs::create_dir_all(to).unwrap();
    let recipe = match Recipe::from_json(&part("recipe.json").to_string()) {
        Ok(recipe) => recipe,
        Err(error) => return vec![json!({"report": {"refused": error}})],
    };
    let bindings: Bindings = serde_json::from_value(part("bindings.json")).unwrap();
    let mut policy = part("policy.json");
    policy["allowed_read_roots"] = json!([folder]);
    policy["allowed_output_roots"] = json!([to]);
    // Keep random-case manifests independent of the host machine's available memory.
    let mut policy: Policy = serde_json::from_value(policy).unwrap();
    let batch_rows = policy.limits.batch_rows;
    policy.limits = Limits {
        engine_bytes: 256 << 20,
        file_bytes: 256 << 20,
        input_bytes: 256 << 20,
        anchor_rows: 1_000_000,
        component_rows: 10_000_000,
        lookup_rows: 1_000_000,
        candidate_pairs: 10_000_000,
        output_bytes: 512 << 20,
        retained_bytes: 256 << 20,
        batch_rows,
        ..Limits::default()
    };
    // The other files that a bundle can have are not the same in every version of what
    // writes them. The values in them are those of the results in memory.
    let in_memory = part("delivery.json") != "csv";
    let mut runs = Vec::new();
    let mut again = |set: &dyn Fn(&mut Limits)| {
        let mut policy = policy.clone();
        set(&mut policy.limits);
        let to = to.join(runs.len().to_string());
        let ran = run_with(&recipe, &bindings, &policy, in_memory, folder, &to);
        runs.push(ran);
        runs[runs.len() - 1]["report"].clone()
    };
    let first = again(&|_| ());
    if !finished(&first) {
        return runs;
    }

    // Then again with other limits, so that each is reached anywhere in the work.
    let manifest = &first["manifest"];
    let number = |value: &Json| value.as_u64().unwrap_or(0) as usize;
    let hash = manifest["recipe_hash"].as_str().unwrap();
    let mut random = Random::new(u64::from_str_radix(&hash[..15], 16).unwrap());
    let written = number(&manifest["retained_result_bytes"]).max(1000);
    let bytes = random.below(written);
    again(&|limits| limits.output_bytes = bytes);
    let rows = |source: &str| number(&manifest["source_rows"][source]);
    let (lines, parts) = (rows("lines"), rows("parts"));
    let read = number(&manifest["bytes_read"]);
    for _ in 0..3 {
        // Mostly less than the run needs, and sometimes just enough.
        let mut part = |of: usize| random.below(of + of / 10 + 2);
        type Set = fn(&mut Limits, usize);
        let limits: [(Set, usize); 11] = [
            (|limits, to| limits.candidate_pairs = to, lines * 2),
            (|limits, to| limits.component_rows = to, parts),
            (|limits, to| limits.lookup_rows = to, rows("rates")),
            (|limits, to| limits.anchor_rows = to, lines),
            (|limits, to| limits.input_bytes = to, read),
            (|limits, to| limits.file_bytes = to, read / 2),
            (|limits, to| limits.xlsx_bytes = to, read * 8),
            (|limits, to| limits.worksheet_cells = to, lines * 15),
            (|limits, to| limits.field_bytes = to, 40),
            (|limits, to| limits.json_depth = to, 6),
            // A run with less has to do some of its work on disk.
            (|limits, to| limits.engine_bytes = to, 4 << 20),
        ];
        let (set, most) = limits[part(10 * limits.len()) % limits.len()];
        let to = part(most);
        again(&|limits| set(limits, to));
    }
    runs
}

/// Run the recipe over the files in `folder`, and give the report and every table, without
/// what differs from run to run.
fn run_with(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    in_memory: bool,
    folder: &Path,
    to: &Path,
) -> Json {
    let context = ExecutionContext::default();
    let cancel = AtomicBool::new(false);
    let report = match in_memory {
        true => context.run(recipe, bindings, policy, &cancel),
        false => {
            context.run_bundle_with_format(recipe, bindings, policy, to, BundleFormat::Csv, &cancel)
        }
    };
    let mut report = serde_json::to_value(&report).unwrap();
    let sources = report["manifest"]["sources"].as_object();
    let names = sources.into_iter().flatten().filter_map(|(id, source)| {
        let binding = source["binding"].as_str()?;
        Some((binding.to_owned(), format!("binding of {id}")))
    });
    // The hash of a binding is that of a path, and the folders have another one every time.
    let mut names: Vec<(String, String)> = names.collect();
    let parent = folder.parent().unwrap().to_str().unwrap();
    names.push((parent.to_owned(), "folder".into()));
    let named = |text: String| {
        let named = names.iter();
        named.fold(text, |text, (from, to)| text.replace(from, to))
    };
    let mut tables = BTreeMap::new();
    for file in files_in(to) {
        if !file.ends_with("manifest.json") {
            let text = std::fs::read_to_string(to.join(&file)).unwrap();
            tables.insert(file.display().to_string(), named(text));
        }
    }
    stable(&mut report);
    // The same in every version of the package, so that a new one leaves the digests as they are.
    if let Some(version) = report["manifest"].get_mut("package_version") {
        *version = json!("0.1.0");
    }
    let report: Json = serde_json::from_str(&named(report.to_string())).unwrap();
    json!({"report": report, "tables": tables})
}

/// Whether a run has results. Some of its lines may not be resolved.
fn finished(report: &Json) -> bool {
    let status = report["status"].as_str();
    status.is_some_and(|status| status.starts_with("succeeded"))
}

/// How the runs ended.
#[derive(Default, Debug)]
struct Counts {
    refused: usize,
    succeeded: usize,
    failed: BTreeMap<String, usize>,
    /// How many sources were read from files of each kind.
    sources: BTreeMap<String, usize>,
}

impl Counts {
    fn add(&mut self, report: &Json) {
        let faults = report["diagnostics"].as_array();
        let mut faults = faults.into_iter().flatten();
        let fault = faults.find(|fault| fault["severity"] == "error");
        if report["refused"].is_object() {
            self.refused += 1;
        } else if finished(report) {
            self.succeeded += 1;
        } else {
            let code = fault.unwrap()["code"].as_str().unwrap();
            *self.failed.entry(code.into()).or_default() += 1;
        }
        let sources = report["manifest"]["sources"].as_object();
        for source in sources.into_iter().flat_map(|sources| sources.values()) {
            let kind = source["adapter"].as_str().unwrap();
            *self.sources.entry(kind.into()).or_default() += 1;
        }
    }
}

/// Every file in `folder` and in the folders in it.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = Vec::from_iter(folder.is_dir().then(|| folder.to_owned()));
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => folders.push(path),
                false => found.push(path.strip_prefix(folder).unwrap().to_owned()),
            }
        }
    }
    found.sort();
    found
}

/// Leave out what differs from run to run, and what says how a source was read.
fn stable(value: &mut Json) {
    const LEFT_OUT: [&str; 10] = [
        "run_id",
        "bundle",
        "cleanup",
        "elapsed_ms",
        "peak_rss",
        "phases_us",
        "timings_ms",
        "engine_peak_reservation",
        "admission",
        // The manifest is one of the files, and says how long the run took.
        "bytes_written",
    ];
    match value {
        Json::Object(map) => {
            map.retain(|key, _| !LEFT_OUT.contains(&key.as_str()) && !key.ends_with("_us"));
            map.values_mut().for_each(stable);
        }
        Json::Array(items) => items.iter_mut().for_each(stable),
        _ => {}
    }
}
