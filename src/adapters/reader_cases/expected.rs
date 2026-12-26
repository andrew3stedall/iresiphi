//! Random files read as they were before. What each came to is kept in
//! `tests/fixtures/expected_reads.txt`: a digest of every record with its place and what was
//! written for it, or of every word of the error. The first ones come from reading one record
//! after another, so they do not depend on how a file is split between threads. What inspecting
//! a file finds is kept in the same way.
//!
//! A line has the digest of what was read, and then that of what came out. After a change that
//! is meant to give something else, run this with `IRESIPHI_WRITE_EXPECTED=1` to write the
//! lines again, and say in the commit what changed. To see what differs, set
//! `IRESIPHI_CASES_TO` to a folder, run it with and without the change, and compare what is
//! left there.
//!
//! The files of Parquet, Arrow, SQLite and workbooks are written by libraries. When another
//! version writes other bytes, only the first digest of a line may change by itself. A damaged
//! file is then damaged elsewhere, so the smallest one for each error is also kept as it is, in
//! `tests/fixtures/broken_files.json`.
use super::{
    Case, KINDS, SHEETS,
    arrays::{ArraysCase, arrays_case, faulty_arrays},
    databases::{TablesCase, database, faulty_tables},
    faulty, faulty_json, seeded,
    workbooks::{BooksCase, faulty_books},
};
use crate::adapters::{
    bindings::binding_identity,
    by_column::{self, Sizes},
    contents::inspect,
    files::CloudInputs,
    loading::SourceReader,
    materialize::read_all,
};
use crate::digest::sha256_hex;
use crate::fingerprints::Hashing;
use crate::model::*;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Files, and the sources that read them.
struct Input {
    sources: Vec<Json>,
    adapter: Adapter,
    settings: Json,
    files: Vec<Vec<u8>>,
}

type Set = fn(&mut Limits, usize);

/// The limits that a reader checks, and that do not change how it reads.
const LIMITS: [(&str, Set); 8] = [
    ("file_bytes", |limits, to| limits.file_bytes = to),
    ("input_bytes", |limits, to| limits.input_bytes = to),
    ("retained_bytes", |limits, to| limits.retained_bytes = to),
    ("field_bytes", |limits, to| limits.field_bytes = to),
    ("lookup_rows", |limits, to| limits.lookup_rows = to),
    ("xlsx_bytes", |limits, to| limits.xlsx_bytes = to),
    ("worksheet_cells", |limits, to| limits.worksheet_cells = to),
    ("json_depth", |limits, to| limits.json_depth = to),
];

/// Limits that change how a file is read too.
const OTHER_LIMITS: [(&str, Set); 2] = [
    ("engine_bytes", |limits, to| limits.engine_bytes = to),
    ("batch_rows", |limits, to| limits.batch_rows = to),
];

/// Limits that do not depend on the memory of the machine.
fn limits() -> Limits {
    Limits {
        engine_bytes: 256 << 20,
        file_bytes: 256 << 20,
        input_bytes: 256 << 20,
        anchor_rows: 1_000_000,
        component_rows: 10_000_000,
        lookup_rows: 1_000_000,
        candidate_pairs: 10_000_000,
        output_bytes: 512 << 20,
        retained_bytes: 256 << 20,
        ..Limits::default()
    }
}

fn input_of(name: &str) -> Input {
    let (kind, seed) = name.rsplit_once(' ').unwrap();
    let seed = seed.parse().unwrap();
    match kind {
        "arrays" => arrays_case(seed).0.into(),
        "faulty arrays" => faulty_arrays(seed).0.into(),
        "faulty books" => faulty_books(seed).0.into(),
        "faulty csv" => faulty(seed).0.into(),
        "faulty json" => faulty_json(seed).0.into(),
        "faulty tables" => faulty_tables(seed).0.into(),
        "tables" => {
            let (sources, bytes, _) = database(seed);
            Input {
                sources,
                adapter: Adapter::Sqlite,
                settings: json!({}),
                files: vec![bytes],
            }
        }
        kind => seeded(kind.strip_prefix("kind ").unwrap().parse().unwrap(), seed).into(),
    }
}

impl From<Case> for Input {
    fn from(case: Case) -> Self {
        Self {
            files: case.encoded(),
            sources: case.sources,
            adapter: case.adapter,
            settings: case.settings,
        }
    }
}

impl From<ArraysCase> for Input {
    fn from(case: ArraysCase) -> Self {
        Self {
            sources: vec![case.source],
            adapter: case.adapter,
            settings: case.settings,
            files: case.files,
        }
    }
}

impl From<TablesCase> for Input {
    fn from(case: TablesCase) -> Self {
        Self {
            sources: case.sources,
            adapter: Adapter::Sqlite,
            settings: case.settings,
            files: vec![case.file],
        }
    }
}

impl From<BooksCase> for Input {
    fn from(case: BooksCase) -> Self {
        Self {
            sources: case.sources,
            adapter: Adapter::Xlsx,
            settings: case.settings,
            files: case.files,
        }
    }
}

impl Input {
    fn digest(&self) -> String {
        let files = self.files.iter().map(|file| sha256_hex(file));
        let files: Vec<_> = files.collect();
        short(&json!([self.sources, self.adapter, self.settings, files]))
    }

    /// What reading the files gives, on so many threads, or one record after another.
    fn read(&self, limits: &Limits, threads: Option<usize>) -> Json {
        let read = |values| {
            self.with_files(limits, values, |recipe, bindings, policy| {
                read_with(recipe, bindings, policy, threads)
            })
        };
        match read(true) {
            shown if shown[0] == "error" => json!([shown, read(false)]),
            shown => shown,
        }
    }

    /// What is found in the files without a recipe. With `keyed`, also what is found when the
    /// first column of the table with the most rows is its key.
    fn inspect(&self, limits: &Limits, keyed: bool) -> Json {
        let inspect = |values| {
            self.with_files(limits, values, |_, bindings, policy| {
                let mut binding = bindings.values().next().unwrap().clone();
                binding.settings.remove("table");
                let whole = inspect(&binding, &[], policy)?;
                let largest = whole.tables.iter().max_by_key(|table| table.rows);
                let column = largest.and_then(|table| table.columns.first());
                let again = column.filter(|_| keyed).map(|column| {
                    match inspect(&binding, std::slice::from_ref(&column.name), policy) {
                        Ok(contents) => json!(contents),
                        Err(error) => json!(error),
                    }
                });
                Ok(json!([whole, again]))
            })
        };
        match inspect(true) {
            shown if shown[0] == "error" => json!([shown, inspect(false)]),
            shown => shown,
        }
    }

    /// What `act` gives when the files are there, without what differs from run to run.
    fn with_files(
        &self,
        limits: &Limits,
        values: bool,
        act: impl FnOnce(&Recipe, &Bindings, &Policy) -> Result<Json>,
    ) -> Json {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let size = self.files.iter().map(Vec::len).sum::<usize>();
        let in_memory = self.adapter == Adapter::Json && size % 3 == 0;
        let paths = self.files.iter().enumerate().map(|(at, bytes)| {
            if in_memory {
                return SourceFile::from(Document::new(bytes.clone()));
            }
            let path = root.join(format!("{at}.data"));
            std::fs::write(&path, bytes).unwrap();
            SourceFile::from(path)
        });
        let path = SourceFiles::try_from(paths.collect::<Vec<_>>()).unwrap();
        let recipe: Recipe = serde_json::from_value(json!({
            "format_version": "0.1", "name": "case", "sources": self.sources, "outputs": [],
        }))
        .unwrap();
        let bindings = recipe.sources.iter().map(|source| {
            let mut binding = Binding {
                path: path.clone(),
                adapter: self.adapter,
                settings: serde_json::from_value(self.settings.clone()).unwrap(),
            };
            if self.adapter == Adapter::Sqlite {
                // Each source reads the table with its name.
                let table = source.id.as_str().into();
                binding.settings.insert("table".into(), table);
            }
            (source.id.clone(), binding)
        });
        let bindings: Bindings = bindings.collect();
        let policy = Policy {
            allowed_read_roots: vec![root.clone()],
            diagnostic_values: values,
            limits: limits.clone(),
            ..Policy::default()
        };
        let found = match catch_unwind(AssertUnwindSafe(|| act(&recipe, &bindings, &policy))) {
            // The libraries that decode such files panic for some that are broken.
            Err(_) if matches!(self.adapter, Adapter::Parquet | Adapter::Arrow) => {
                json!(["panic"])
            }
            Err(panic) => std::panic::resume_unwind(panic),
            Ok(Err(error)) => json!(["error", error]),
            Ok(Ok(found)) => json!(["read", found]),
        };
        // What says where the files are differs from run to run.
        let mut text = found.to_string();
        for (id, binding) in &bindings {
            text = text.replace(
                &binding_identity(binding).unwrap(),
                &format!("<binding {id}>"),
            );
        }
        text = text.replace(root.to_str().unwrap(), "<root>");
        serde_json::from_str(&text).unwrap()
    }
}

/// Every record that `recipe` reads, on so many threads, or one record after another.
fn read_with(
    recipe: &Recipe,
    bindings: &Bindings,
    policy: &Policy,
    threads: Option<usize>,
) -> Result<Json> {
    let plan = crate::placement::plan(recipe, bindings, policy).unwrap();
    let run = SourceReader {
        cloud: &CloudInputs::default(),
        recipe,
        bindings,
        policy,
        plan: &plan,
        cancel: &AtomicBool::new(false),
    };
    let hashing = Hashing::new(threads.unwrap_or(1) - 1);
    let by_column = threads.map_or_else(BTreeMap::new, |threads| {
        by_column::read(&run, threads, Sizes::SMALL, &hashing)
    });
    let mut kept = read_all(&run, by_column)?;
    kept.late.settle(&mut kept.reads);
    let sources = recipe.sources.iter().map(|source| {
        let mut read = json!(kept.reads[&source.id]);
        for volatile in ["access_us", "parse_us"] {
            read.as_object_mut().unwrap().remove(volatile);
        }
        let rows = kept.rows[&source.id].iter();
        let rows = rows.map(|row| json!([row.reference(), row.location(), row.row()]));
        json!([source.id, read, rows.collect::<Vec<_>>()])
    });
    Ok(sources.collect())
}

/// The first half of a digest of `value`.
fn short(value: &Json) -> String {
    sha256_hex(value.to_string().as_bytes())[..16].to_owned()
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The line that each case has.
fn expected() -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(fixtures().join("expected_reads.txt")).unwrap_or_default();
    let lines = text.lines().map(|line| line.split_once(": ").unwrap());
    lines
        .map(|(name, line)| (name.into(), line.into()))
        .collect()
}

fn writes() -> bool {
    std::env::var_os("IRESIPHI_WRITE_EXPECTED").is_some()
}

/// Give what `check` makes of each of `names`, several at a time, and compare that with the
/// lines that are kept. `check` gets the line of a case, when there is one.
fn check_all(kind: &str, names: Vec<String>, check: impl Fn(&str, Option<&str>) -> String + Sync) {
    let expected = expected();
    let (next, found) = (AtomicUsize::new(0), Mutex::new(BTreeMap::new()));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let line = check(name, expected.get(name).map(String::as_str));
                    found.lock().unwrap().insert(name.clone(), line);
                }
            });
        }
    });
    let found = found.into_inner().unwrap();
    let of_kind = |name: &String| name.starts_with(kind);
    if writes() {
        // The tests write the file one after another.
        static WRITING: Mutex<()> = Mutex::new(());
        let _writing = WRITING.lock().unwrap();
        let mut all = self::expected();
        all.retain(|name, _| !of_kind(name));
        all.extend(found);
        let lines = all.iter().map(|(name, line)| format!("{name}: {line}\n"));
        let file = fixtures().join("expected_reads.txt");
        std::fs::write(file, lines.collect::<String>()).unwrap();
        return;
    }
    let kept: Vec<_> = expected.keys().filter(|name| of_kind(name)).collect();
    assert!(kept.iter().copied().eq(found.keys()), "not the same cases");
    let differ = found
        .iter()
        .filter(|(name, line)| expected[*name] != **line);
    let differ: Vec<_> = differ.map(|(name, _)| name).collect();
    assert!(differ.is_empty(), "these give something else: {differ:?}");
}

/// Leave what a case gave in the folder that was asked for.
fn leave(name: &str, how: &str, found: &Json) {
    if let Some(folder) = std::env::var_os("IRESIPHI_CASES_TO") {
        let text = serde_json::to_string_pretty(found).unwrap();
        std::fs::write(Path::new(&folder).join(format!("{name}, {how}.json")), text).unwrap();
    }
}

/// What `input` gives, which has to be the same on one thread and on three. When the lines are
/// written, that is also what reading one record after another gives.
fn read_every_way(name: &str, input: &Input, limits: &Limits) -> Json {
    let first = input.read(limits, Some(1));
    let mut others = vec![("three threads", input.read(limits, Some(3)))];
    if writes() && !by_column::has_one_reader(input.adapter) {
        others.push(("one by one", input.read(limits, None)));
    }
    leave(name, "one thread", &first);
    for (how, found) in others {
        if found != first {
            leave(name, how, &found);
            panic!("{name}: {how} give something else than one");
        }
    }
    first
}

fn check_reads(kind: &str, names: Vec<String>) {
    check_all(kind, names, |name, _| {
        let input = input_of(name);
        let found = read_every_way(name, &input, &limits());
        format!("{} {}", input.digest(), short(&found))
    });
}

fn names(kind: &str, seeds: u64) -> impl Iterator<Item = String> + use<> {
    let kind = kind.to_owned();
    (0..seeds).map(move |seed| format!("{kind} {seed}"))
}

#[test]
fn texts_are_read_as_they_were() {
    let kinds = (0..KINDS).flat_map(|kind| names(&format!("kind {kind}"), 220));
    check_reads("kind ", kinds.collect());
}

/// Files in which much is wrong, with limits that some of them are beyond.
fn check_faulty(kind: &str, limits_of: impl Fn(u64) -> Vec<(&'static str, usize)> + Sync) {
    let seeds = std::env::var("IRESIPHI_CASES").map_or(800, |count| count.parse().unwrap());
    let names = names(kind, seeds).collect();
    check_all(&format!("{kind} "), names, |name, _| {
        let input = input_of(name);
        let mut limits = limits();
        for (limit, to) in limits_of(name.rsplit(' ').next().unwrap().parse().unwrap()) {
            let mut all = LIMITS.iter().chain(&OTHER_LIMITS);
            let (_, set) = all.find(|(own, _)| *own == limit).unwrap();
            set(&mut limits, to);
        }
        let found = read_every_way(name, &input, &limits);
        format!("{} {}", input.digest(), short(&found))
    });
}

#[test]
fn faulty_csv_files_are_refused_as_they_were() {
    check_faulty("faulty csv", |seed| faulty(seed).1);
}

#[test]
fn faulty_json_files_are_refused_as_they_were() {
    check_faulty("faulty json", |seed| faulty_json(seed).1);
}

#[test]
fn faulty_arrays_are_refused_as_they_were() {
    check_faulty("faulty arrays", |seed| faulty_arrays(seed).1);
}

#[test]
fn faulty_tables_are_refused_as_they_were() {
    check_faulty("faulty tables", |seed| faulty_tables(seed).1);
}

#[test]
fn faulty_books_are_refused_as_they_were() {
    check_faulty("faulty books", |seed| faulty_books(seed).1);
}

#[test]
fn arrays_are_read_as_they_were() {
    check_reads("arrays ", names("arrays", 800).collect());
}

#[test]
fn tables_are_read_as_they_were() {
    check_reads("tables ", names("tables", 400).collect());
}

#[test]
fn inspections_find_what_they_found() {
    let kinds = (0..KINDS).flat_map(|kind| names(&format!("inspected kind {kind}"), 20));
    let others = names("inspected arrays", 80).chain(names("inspected tables", 40));
    check_all("inspected ", kinds.chain(others).collect(), |name, _| {
        let input = input_of(name.strip_prefix("inspected ").unwrap());
        let found = input.inspect(&limits(), true);
        leave(name, "found", &found);
        format!("{} {}", input.digest(), short(&found))
    });
}

#[test]
fn limits_are_kept_as_they_were() {
    let sets: [Set; 6] = [
        |limits, to| limits.engine_bytes = to,
        |limits, to| limits.field_bytes = to / 4,
        |limits, to| limits.lookup_rows = to / 50,
        |limits, to| limits.batch_rows = to / 100,
        |limits, to| limits.input_bytes = to,
        |limits, to| limits.file_bytes = to,
    ];
    let kinds = ["limited arrays", "limited tables"];
    let names = kinds.into_iter().flat_map(|kind| names(kind, 120));
    check_all("limited ", names.collect(), |name, _| {
        let input = input_of(name.strip_prefix("limited ").unwrap());
        let seed: usize = name.rsplit(' ').next().unwrap().parse().unwrap();
        let to = [100, 1_000, 10_000, 100_000, 1_000_000][seed / 4 % 5];
        let found = sets.iter().enumerate().map(|(at, set)| {
            let mut limits = limits();
            set(&mut limits, to);
            read_every_way(&format!("{name} {at}"), &input, &limits)
        });
        let found = Json::Array(found.collect());
        format!("{} {}", input.digest(), short(&found))
    });
}

/// Each limit has a value that a file just stays within. One less is refused, always in the
/// same words.
#[test]
fn the_least_that_each_limit_allows_is_what_it_was() {
    let texts = (0..KINDS).map(|kind| (format!("kind {kind}"), 0));
    let arrays = [0, 4, 12].map(|first| ("arrays".to_owned(), first));
    let kinds = texts.chain(arrays).chain([("tables".to_owned(), 0)]);
    let kinds = kinds.flat_map(|(kind, first)| {
        // Plain files with some records.
        let seeds = (first..).step_by(16);
        let mut plain = seeds.map(|seed| format!("{kind} {seed}")).filter(|name| {
            let found = input_of(name).read(&limits(), Some(1));
            let sources = found[1].as_array().filter(|_| found[0] == "read");
            sources.is_some_and(|all| {
                all.iter()
                    .all(|source| source[2].as_array().unwrap().len() > 2)
            })
        });
        let name = plain.next().unwrap();
        let ways = [format!("least {name}"), format!("least inspected {name}")];
        ways.into_iter()
            .flat_map(|name| LIMITS.map(|(limit, _)| format!("{name} {limit}")))
    });
    check_all("least ", kinds.collect(), |name, line| {
        let (of, limit) = name.rsplit_once(' ').unwrap();
        let of = of.strip_prefix("least ").unwrap();
        let inspected = of.strip_prefix("inspected ");
        let input = input_of(inspected.unwrap_or(of));
        let (_, set) = LIMITS.iter().find(|(own, _)| *own == limit).unwrap();
        let read = |to: usize| {
            let mut limits = limits();
            set(&mut limits, to);
            let name = format!("{name} {to}");
            if inspected.is_some() {
                let found = input.inspect(&limits, false);
                leave(&name, "found", &found);
                return found;
            }
            let one = input.read(&limits, Some(1));
            leave(&name, "one thread", &one);
            // How much memory the records take can depend on how the file is split.
            if limit != "retained_bytes" || by_column::has_one_reader(input.adapter) {
                assert_eq!(one, input.read(&limits, Some(3)), "{name}");
            }
            one
        };
        let passes = |found: &Json| found[0] == "read";
        let least = match line.filter(|_| !writes()) {
            Some(line) => line.split(' ').nth(1).unwrap().parse().unwrap(),
            None => {
                if passes(&read(0)) {
                    return format!("{} 0 any", input.digest());
                }
                let (mut refused, mut enough) = (0, 1);
                while !passes(&read(enough)) {
                    (refused, enough) = (enough, enough * 2);
                }
                while enough - refused > 1 {
                    let middle = (refused + enough) / 2;
                    match passes(&read(middle)) {
                        true => enough = middle,
                        false => refused = middle,
                    }
                }
                enough
            }
        };
        assert!(passes(&read(least)), "{name}: {least} is not enough");
        let refused = match least {
            0 => "any".to_owned(),
            _ => {
                let refused = read(least - 1);
                assert_eq!(refused[0][1]["code"], "RESOURCE_LIMIT", "{name}: {least}");
                short(&refused)
            }
        };
        format!("{} {least} {refused}", input.digest())
    });
}

/// The smallest files that gave each error, whatever writes such files now.
#[test]
fn broken_files_are_refused_as_they_were() {
    let file = fixtures().join("broken_files.json");
    let kept = std::fs::read(&file).ok();
    let mut kept: BTreeMap<String, Json> =
        kept.map_or_else(BTreeMap::new, |kept| serde_json::from_slice(&kept).unwrap());
    let input = |case: &Json| Input {
        sources: serde_json::from_value(case["sources"].clone()).unwrap(),
        adapter: serde_json::from_value(case["adapter"].clone()).unwrap(),
        settings: case["settings"].clone(),
        files: serde_json::from_value::<Vec<String>>(case["files"].clone())
            .unwrap()
            .iter()
            .map(|text| bytes_of(text))
            .collect(),
    };
    if writes() {
        for (name, input, code) in smallest_broken() {
            let hex = |file: &Vec<u8>| crate::validation::hex(file);
            // A file that is there stays, so that it outlives what wrote it.
            kept.entry(format!("{name} {code}")).or_insert_with(|| {
                json!({
                    "sources": input.sources, "adapter": input.adapter, "settings": input.settings,
                    "files": input.files.iter().map(hex).collect::<Vec<_>>(),
                })
            });
        }
        for (name, case) in &mut kept {
            case["gives"] = read_every_way(name, &input(case), &limits());
            case["finds"] = json!(short(&input(case).inspect(&limits(), true)));
        }
        std::fs::write(&file, serde_json::to_string_pretty(&kept).unwrap() + "\n").unwrap();
    }
    assert!(!kept.is_empty());
    for (name, case) in &kept {
        let found = read_every_way(name, &input(case), &limits());
        assert_eq!(found, case["gives"], "{name}");
        let found = short(&input(case).inspect(&limits(), true));
        assert_eq!(found, case["finds"], "{name}, inspected");
    }
}

fn bytes_of(hex: &str) -> Vec<u8> {
    let digits = hex.as_bytes().chunks_exact(2);
    let byte = |pair: &[u8]| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16);
    digits.map(|pair| byte(pair).unwrap()).collect()
}

/// Of the random files that libraries write, the smallest for each adapter and error.
fn smallest_broken() -> Vec<(String, Input, String)> {
    let books = (SHEETS..KINDS).flat_map(|kind| names(&format!("kind {kind}"), 220));
    let all = books
        .chain(names("arrays", 800))
        .chain(names("tables", 400));
    let mut smallest: BTreeMap<(String, String), (usize, Input)> = BTreeMap::new();
    for name in all {
        let input = input_of(&name);
        let found = input.read(&limits(), Some(1));
        let code = match (&found[0], &found[0][1]["code"]) {
            (_, Json::String(code)) => code.clone(),
            (Json::String(what), _) if what == "panic" => what.clone(),
            _ => continue,
        };
        let size = input.files.iter().map(Vec::len).sum();
        let adapter = json!(input.adapter).as_str().unwrap().to_owned();
        let best = smallest.entry((adapter, code));
        let best = best.or_insert_with(|| (usize::MAX, input_of(&name)));
        if size < best.0 {
            *best = (size, input);
        }
    }
    let smallest = smallest.into_iter();
    smallest
        .map(|((adapter, code), (_, input))| (adapter, input, code))
        .collect()
}
