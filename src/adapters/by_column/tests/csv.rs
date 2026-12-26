//! A CSV file gives the same however it is cut and whichever thread is faster.
use super::*;
use crate::adapters::files::CloudInputs;
use serde_json::{Value as Json, json};

/// Files of one source, read in pieces of any size.
struct Files {
    _dir: tempfile::TempDir,
    recipe: Recipe,
    bindings: Bindings,
    policy: Policy,
}

impl Files {
    /// A source of the columns A, a text that identifies the record, and B, a whole number.
    fn new(files: &[&[u8]], settings: Json) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = files.iter().enumerate().map(|(at, bytes)| {
            let path = root.join(format!("{at}.csv"));
            std::fs::write(&path, bytes).unwrap();
            SourceFile::from(path)
        });
        let paths = paths.collect::<Vec<_>>();
        let field = |path: &str, kind: &str| json!({"path": path, "data_type": {"kind": kind}});
        let recipe = json!({
            "format_version": "0.1", "name": "cut", "outputs": [], "sources": [{
                "id": "s", "identity": ["a"], "grain": ["a"],
                "projection": {"fields": {"a": field("/A", "string"), "b": field("/B", "int64")}},
            }],
        });
        let binding = Binding {
            path: SourceFiles::try_from(paths).unwrap(),
            adapter: Adapter::Csv,
            settings: serde_json::from_value(settings).unwrap(),
        };
        Self {
            _dir: dir,
            recipe: serde_json::from_value(recipe).unwrap(),
            bindings: [("s".to_owned(), binding)].into(),
            policy: Policy {
                allowed_read_roots: vec![root],
                ..Policy::default()
            },
        }
    }

    /// The records and their places, or what is wrong, with the files cut into parts of so
    /// many bytes.
    fn read(&self, part: usize, threads: usize) -> std::result::Result<Vec<String>, String> {
        let (recipe, bindings, policy) = (&self.recipe, &self.bindings, &self.policy);
        let plan = crate::placement::plan(recipe, bindings, policy).unwrap();
        let run = SourceReader {
            cloud: &CloudInputs::default(),
            recipe,
            bindings,
            policy,
            plan: &plan,
            snapshots: &BTreeMap::new(),
            json: &BTreeMap::new(),
            cancel: &AtomicBool::new(false),
        };
        let sizes = Sizes {
            thread: 1,
            whole: 0,
            together: 1,
            part,
            sample: 1,
        };
        let hashing = Hashing::new(threads - 1);
        let kept = read_all(&run, read(&run, threads, sizes, &hashing));
        let kept = kept.map_err(|error| format!("{}: {}", error.code, error.message))?;
        let rows = kept.rows["s"].iter().map(|row| {
            let (a, b) = (row.value("a").to_value(), row.value("b").to_value());
            let plain = |value| crate::adapters::values::plain_value(&value);
            format!("{} {} {}", row.location(), plain(a), plain(b))
        });
        Ok(rows.collect())
    }

    /// Expect the same of the files cut in every way.
    fn gives(&self, expected: std::result::Result<&[&str], &str>) {
        let expected = expected
            .map(|rows| rows.iter().map(ToString::to_string).collect::<Vec<_>>())
            .map_err(ToOwned::to_owned);
        for part in 1..60 {
            for threads in [2, 5] {
                assert_eq!(self.read(part, threads), expected, "in parts of {part}");
            }
        }
    }
}

const TOTALS: &str = "A,B\r\n\"p\nq\",1\r\nTotal\n\"a\"\"b\",2\n";

#[test]
fn a_file_can_be_cut_at_every_byte() {
    let without = || json!({"leave_out": {"A": "Total"}});
    let good: &[&str] = &["record:2 \"p\\nq\" \"1\"", "record:4 \"a\\\"b\" \"2\""];
    Files::new(&[TOTALS.as_bytes()], without()).gives(Ok(good));
    let wrong = TOTALS.replace(",2", ",x");
    let value = "INVALID_VALUE: record 4, field b: expected a whole number";
    Files::new(&[wrong.as_bytes()], without()).gives(Err(value));
    // What cannot be read at all is worse than a value before it. Quotes are counted from the
    // start of the file, and those after this one say nothing about where records end.
    let worse = wrong + "bad\"\n\"z\n";
    let stray = "INVALID_CSV: quote in unquoted field at byte 32";
    Files::new(&[worse.as_bytes()], without()).gives(Err(stray));
}

#[test]
fn a_row_is_left_out_before_its_fields_are_counted() {
    let settings = json!({"leave_out": {"A": {"starts_with": "Tot"}}});
    let rows = b"A,B\nTotal,1,2\nx,3";
    Files::new(&[rows], settings.clone()).gives(Ok(&["record:3 \"x\" \"3\""]));
    Files::new(&[rows], json!({}))
        .gives(Err("INVALID_CSV: record 2 has 3 fields; header declares 2"));
    // The limit on a field holds for a row that is left out too.
    let mut files = Files::new(&[rows], settings);
    files.policy.limits.field_bytes = 4;
    files.gives(Err("RESOURCE_LIMIT: CSV field bytes"));
}

#[test]
fn the_first_file_with_something_wrong_is_named() {
    let good = b"A,B\n1,1\n2,2\n".as_slice();
    let values = b"A,B\n3,x\n4,4\n5,y\n".as_slice();
    let worst = b"A,C\n".as_slice();
    Files::new(&[good, values, worst], json!({})).gives(Err(
        "INVALID_VALUE: file 2, record 2, field b: expected a whole number; 2 records failed",
    ));
    // A limit on the records counts those that can be used, one file after another.
    let mut files = Files::new(&[good, values, worst], json!({}));
    files.policy.limits.lookup_rows = 2;
    files.gives(Err("RESOURCE_LIMIT: file 2 of 3: source row count"));
    files.policy.limits.lookup_rows = 3;
    files.gives(Err(
        "INVALID_VALUE: file 2, record 2, field b: expected a whole number; 2 records failed",
    ));
}

/// The memory that counts is that of the finished table up to what is wrong, so it depends
/// neither on the cuts nor on how far other threads got.
#[test]
fn memory_is_judged_the_same_however_a_file_is_cut() {
    let line = |n: usize| format!("text number {n},{n}\n");
    let text =
        |lines: std::ops::Range<usize>| "A,B\n".to_owned() + &lines.map(line).collect::<String>();
    let whole = text(0..40);
    let mut files = Files::new(&[whole.as_bytes()], json!({}));
    let fits = |files: &mut Files, room| {
        files.policy.limits.retained_bytes = room;
        files.read(1 << 20, 1).is_ok()
    };
    let least = (0..1 << 14).find(|room| fits(&mut files, *room)).unwrap();
    let rows = files.read(1 << 20, 1).unwrap();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    files.gives(Ok(&rows));
    let no_room = "RESOURCE_LIMIT: the sources take more memory than limits.retained_bytes";
    files.policy.limits.retained_bytes = least - 1;
    files.gives(Err(no_room));
    // The same records, and then something wrong.
    let wrong = whole + "\"";
    let mut files = Files::new(&[wrong.as_bytes()], json!({}));
    files.policy.limits.retained_bytes = least;
    let end = format!(
        "INVALID_CSV: unterminated quoted field at byte {}",
        wrong.len()
    );
    files.gives(Err(&end));
    files.policy.limits.retained_bytes = least - 1;
    files.gives(Err(no_room));
}
