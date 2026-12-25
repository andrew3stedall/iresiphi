//! What is calculated by column is what is calculated one record after another. A process
//! that works by column wherever it can runs many random recipes, and so does one that
//! never does. Nothing may differ: no byte of a table or of the evidence, no count, and no
//! word of an error.
use iresiphi::{ExecutionContext, model::*, sink::BundleFormat};
use random_recipes::Random;
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[path = "support/random_recipes.rs"]
mod random_recipes;
#[path = "support/workbook.rs"]
mod workbooks;

/// Where the processes that run the cases find them, and write what came out.
const FOLDER: &str = "IRESIPHI_CASES";
/// The first case and how many there are, for a longer run or for a single one.
const FIRST: &str = "IRESIPHI_CASE_FIRST";
const COUNT: &str = "IRESIPHI_CASE_COUNT";

#[test]
fn every_case_gives_the_same() {
    // Only a build with debug assertions can be told how to work.
    if !cfg!(debug_assertions) {
        return;
    }
    let number = |name: &str, usual: usize| {
        let set = std::env::var(name).ok();
        set.map_or(usual, |text| text.parse().expect("a number"))
    };
    let (first, usual) = (number(FIRST, 0), 40);
    let count = number(COUNT, usual);
    let seeds = first..first + count;
    let cases = seeds.map(|seed| {
        let again = format!("case {seed}, run alone with {FIRST}={seed} {COUNT}=1");
        (again, random_recipes::case(seed as u64))
    });
    let counts = compare_both_ways(cases);
    // The usual cases say something only when most recipes can run, most files of each kind
    // are read by column, and limits are reached.
    println!("{counts:#?}");
    if (first, count) == (0, usual) {
        assert_eq!(counts.refused, 0, "{counts:?}");
        assert!(counts.succeeded > count * 2, "{counts:?}");
        assert!(counts.failed["RESOURCE_LIMIT"] > count, "{counts:?}");
        assert_eq!(counts.sources.len(), 7, "{counts:?}");
        for (all, by_column) in counts.sources.values() {
            assert!(by_column * 5 > all * 2, "{counts:?}");
        }
    }
}

#[test]
fn rare_cases_give_the_same() {
    if !cfg!(debug_assertions) {
        return;
    }
    let cases = random_recipes::rare_recipes::cases();
    let count = cases.len();
    let counts = compare_both_ways(cases.into_iter());
    println!("{counts:#?}");
    // Most of them can run, and all sources are read by column.
    assert_eq!(counts.refused, 0, "{counts:?}");
    assert!(counts.succeeded > count, "{counts:?}");
    let (all, by_column) = counts.sources["json"];
    assert!(by_column * 10 > all * 9, "{counts:?}");
}

/// Run cases, each with what to call it, in a process that works by column and in one that
/// does not, and compare what came out.
fn compare_both_ways(cases: impl Iterator<Item = (String, random_recipes::Case)>) -> Counts {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let name = |nth: usize| format!("{nth:08}");
    let mut called = Vec::new();
    for (nth, (again, case)) in cases.enumerate() {
        case.write(&root.join("cases").join(name(nth)));
        called.push(again);
    }
    let ways = ["split", "never"];
    let running = ways.map(|way| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--ignored", "--exact", "run_the_cases", "--nocapture"]);
        command.env(FOLDER, &root).env("IRESIPHI_COLUMNS", way);
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        command.spawn().unwrap()
    });
    for (way, running) in ways.iter().zip(running) {
        let ended = running.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&ended.stderr);
        assert!(ended.status.success(), "{way}: {said}");
    }
    let mut counts = Counts::default();
    for (nth, again) in called.iter().enumerate() {
        let folders = ways.map(|way| root.join(way).join(name(nth)));
        compare(again, [&folders[0], &folders[1]], &mut counts);
    }
    counts
}

/// The processes that [`compare_both_ways`] starts run their cases here.
#[test]
#[ignore = "started by the test that compares both ways"]
fn run_the_cases() {
    let Ok(root) = std::env::var(FOLDER) else {
        return;
    };
    let root = PathBuf::from(root);
    let to = root.join(std::env::var("IRESIPHI_COLUMNS").unwrap());
    let cases = std::fs::read_dir(root.join("cases")).unwrap();
    let mut cases: Vec<_> = cases.map(|case| case.unwrap().path()).collect();
    cases.sort();
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while let Some(case) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    run(case, &root, &to.join(case.file_name().unwrap()));
                }
            });
        }
    });
}

fn read_json(path: &Path) -> Json {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Run the case in `folder` and write what came out to `to`, which is inside `root`.
fn run(folder: &Path, root: &Path, to: &Path) {
    let part = |name: &str| read_json(&folder.join(name));
    std::fs::create_dir_all(to).unwrap();
    let recipe = match Recipe::from_json(&part("recipe.json").to_string()) {
        Ok(recipe) => recipe,
        Err(error) => {
            let report = json!({"refused": error});
            std::fs::write(to.join("first.json"), report.to_string()).unwrap();
            return;
        }
    };
    let bindings: Bindings = serde_json::from_value(part("bindings.json")).unwrap();
    let mut policy = part("policy.json");
    policy["allowed_read_roots"] = json!([folder]);
    // The same for both processes, because the manifest has the policy.
    policy["allowed_output_roots"] = json!([root]);
    policy["spill_directory"] = json!(root);
    let policy: Policy = serde_json::from_value(policy).unwrap();
    let format = match part("delivery.json").as_str().unwrap() {
        "memory" => None,
        "parquet" => Some(BundleFormat::Parquet),
        "arrow" => Some(BundleFormat::Arrow),
        _ => Some(BundleFormat::Csv),
    };
    let first = run_with(&recipe, &bindings, &policy, format, &to.join("first"));
    if !finished(&first) {
        return;
    }

    // Then again with a limit that it may not stay within, so that each is reached
    // anywhere in the work. First the least memory that the run can do with is sought.
    let manifest = &first["manifest"];
    let number = |value: &Json| value.as_u64().unwrap_or(0) as usize;
    let mut nth = 0;
    let mut again = |set: &dyn Fn(&mut Limits)| {
        let mut policy = policy.clone();
        set(&mut policy.limits);
        nth += 1;
        let to = to.join(format!("limited-{nth}"));
        finished(&run_with(&recipe, &bindings, &policy, format, &to))
    };
    let retained = number(&manifest["retained_result_bytes"]);
    let (mut least, mut most) = (0, retained + 5 * number(&manifest["bytes_read"]));
    for _ in 0..4 {
        let middle = (least + most) / 2;
        match again(&|limits| limits.retained_bytes = middle) {
            true => most = middle,
            false => least = middle,
        }
    }
    let hash = manifest["recipe_hash"].as_str().unwrap();
    let mut random = Random::new(u64::from_str_radix(&hash[..15], 16).unwrap());
    // The manifest counts too, but says how long the run took.
    let tables = std::fs::read_dir(to.join("first")).into_iter().flatten();
    let tables = tables.map(|entry| entry.unwrap().path());
    let tables = tables.filter(|path| !path.ends_with("manifest.json"));
    let written: u64 = tables.map(|path| path.metadata().unwrap().len()).sum();
    let bytes = random.below((written as usize).max(1));
    again(&|limits| limits.output_bytes = bytes);
    let rows = |source: &str| number(&manifest["source_rows"][source]);
    let (lines, parts) = (rows("lines"), rows("parts"));
    let read = number(&manifest["bytes_read"]);
    for _ in 0..2 {
        // Mostly less than the run needs, and sometimes just enough.
        let mut part = |of: usize| random.below(of + of / 10 + 2);
        type Set = fn(&mut Limits, usize);
        let limits: [(Set, usize); 12] = [
            (|limits, to| limits.candidate_pairs = to, lines * 2),
            (|limits, to| limits.component_rows = to, parts),
            (|limits, to| limits.lookup_rows = to, rows("rates")),
            (|limits, to| limits.anchor_rows = to, lines),
            (|limits, to| limits.input_bytes = to, read),
            (|limits, to| limits.file_bytes = to, read / 2),
            (|limits, to| limits.batch_bytes = to, read / 4),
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
}

/// Run the recipe, write the report beside the results, and give it.
fn run_with(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    format: Option<BundleFormat>,
    to: &Path,
) -> Json {
    let context = ExecutionContext::default();
    let cancel = AtomicBool::new(false);
    let report = match format {
        Some(format) => {
            context.run_bundle_with_format(recipe, bindings, policy, to, format, &cancel)
        }
        None => context.run(recipe, bindings, policy, &cancel),
    };
    let report = serde_json::to_value(&report).unwrap();
    std::fs::write(to.with_extension("json"), report.to_string()).unwrap();
    report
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
    /// How many sources were read from files of each kind, and how many of them by column.
    sources: BTreeMap<String, (usize, usize)>,
}

impl Counts {
    /// Count what the process that works by column reports of a run.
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
            let (all, by_column) = self.sources.entry(kind.into()).or_default();
            *all += 1;
            *by_column += usize::from(source["by_column"].is_object());
        }
    }
}

/// Every file in `folder` and in the folders in it.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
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

/// Compare every report and file that the case `again` left in two folders.
fn compare(again: &str, folders: [&Path; 2], counts: &mut Counts) {
    let [by_column, by_record] = folders.map(files_in);
    assert_eq!(by_column, by_record, "{again}: the files are not the same");
    for file in by_column {
        let [a, b] = folders.map(|folder| std::fs::read(folder.join(&file)).unwrap());
        let is_report = file.components().count() == 1;
        if !is_report && !file.ends_with("manifest.json") {
            assert!(a == b, "{again}: {} differs", file.display());
            continue;
        }
        let [mut a, mut b]: [Json; 2] = [a, b].map(|text| serde_json::from_slice(&text).unwrap());
        if is_report {
            counts.add(&a);
            let sources = b["manifest"]["sources"].as_object();
            let mut sources = sources.into_iter().flat_map(|sources| sources.values());
            assert!(sources.all(|source| source["by_column"].is_null()), "{b}");
        }
        stable(&mut a);
        stable(&mut b);
        let differ = || first_difference(&a, &b, "");
        assert!(a == b, "{again}: {} differs: {}", file.display(), differ());
    }
}

/// Leave out what differs from run to run, and what says how a source was read.
fn stable(value: &mut Json) {
    const LEFT_OUT: [&str; 13] = [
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
        "streamed",
        "spilled",
        "by_column",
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

/// Where two documents differ first, and what each has there.
fn first_difference(a: &Json, b: &Json, at: &str) -> String {
    let inside = match (a, b) {
        (Json::Object(a), Json::Object(b)) => {
            let keys = a.keys().chain(b.keys().filter(|key| !a.contains_key(*key)));
            let mut differ = keys.filter(|key| a.get(*key) != b.get(*key));
            differ.next().map(|key| {
                let [a, b] = [a, b].map(|map| map.get(key).unwrap_or(&Json::Null));
                first_difference(a, b, &format!("{at}/{key}"))
            })
        }
        (Json::Array(a), Json::Array(b)) if a.len() == b.len() => {
            let mut pairs = a.iter().zip(b).enumerate();
            let differ = pairs.find(|(_, (a, b))| a != b);
            differ.map(|(nth, (a, b))| first_difference(a, b, &format!("{at}/{nth}")))
        }
        _ => None,
    };
    let short = |value: &Json| value.to_string().chars().take(600).collect::<String>();
    inside.unwrap_or_else(|| format!("{at}: {} and {}", short(a), short(b)))
}
