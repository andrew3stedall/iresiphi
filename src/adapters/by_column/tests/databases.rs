//! Tables of SQLite databases give the same however their pages are shared out, and whether
//! they are read from their pages or through SQLite.
use super::cuts::Files;
use super::*;
use crate::adapters::reader_cases::databases::database;

fn read_both_ways(
    sources: &[serde_json::Value],
    bytes: Vec<u8>,
    policy: &Policy,
    threads: usize,
) -> Option<usize> {
    let written = (Adapter::Sqlite, &serde_json::json!({}));
    compare_files(sources, written, &[bytes], policy, threads)
}

#[test]
fn tables_are_read_the_same_however_they_are_split() {
    const THREADS: u64 = 4;
    std::thread::scope(|scope| {
        for first in 0..THREADS {
            scope.spawn(move || {
                let (mut read, mut cases) = (0, 0);
                for seed in (0..400u64).skip(first as usize).step_by(THREADS as usize) {
                    let (sources, bytes, plain) = database(seed);
                    let threads = [1, 3][seed as usize / 16 % 2];
                    let policy = Policy::default();
                    let by_column = read_both_ways(&sources, bytes, &policy, threads);
                    assert!(!plain || by_column == Some(sources.len()), "seed {seed}");
                    cases += usize::from(by_column.is_some());
                    read += usize::from(by_column.is_some_and(|read| read > 0));
                }
                assert!(read * 10 > cases * 7, "{read} of {cases}");
            });
        }
    });
}

#[test]
fn tables_count_toward_the_limits_however_they_are_split() {
    let mut within = [0; 4];
    for seed in 0..120u64 {
        let (sources, bytes, _) = database(seed);
        for (at, within) in within.iter_mut().enumerate() {
            let size = [100, 1_000, 10_000, 100_000, 1_000_000][seed as usize / 4 % 5];
            let mut policy = Policy::default();
            let limits = &mut policy.limits;
            match at {
                0 => limits.file_bytes = size,
                1 => limits.field_bytes = size / 4,
                2 => limits.lookup_rows = size / 50,
                _ => limits.batch_rows = size / 100,
            }
            let read = read_both_ways(&sources, bytes.clone(), &policy, 2);
            *within += usize::from(read.is_some_and(|read| read > 0));
        }
    }
    // Each of the limits allowed some of the tables.
    assert!(within.iter().all(|count| *count > 10), "{within:?}");
}

/// A database that `made` makes, and the sources that read the tables named like them: each
/// field from the column with its name, and of the type that comes with it.
fn tables(made: &str, sources: &[(&str, &[(&str, &str)])]) -> Files {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(made).unwrap();
    conn.close().unwrap();
    let declared = sources.iter().map(|(id, fields)| {
        let fields = fields.iter().map(|(name, kind)| {
            let nullable = *name != "id";
            let field = serde_json::json!({
                "path": name, "data_type": {"kind": kind}, "nullable": nullable,
            });
            ((*name).to_owned(), field)
        });
        let fields: serde_json::Map<_, _> = fields.collect();
        serde_json::json!({
            "id": id, "identity": ["id"], "grain": ["id"], "projection": {"fields": fields},
        })
    });
    let declared: Vec<_> = declared.collect();
    let bytes = std::fs::read(&path).unwrap();
    let written = (Adapter::Sqlite, serde_json::json!({}));
    let mut files = Files::new(written, &declared, &[&bytes]);
    for (id, _) in sources {
        let binding = files.bindings.get_mut(*id).unwrap();
        binding.settings.insert("table".into(), (*id).into());
    }
    files
}

const ID: (&str, &str) = ("id", "int64");

#[test]
fn rowids_below_zero_are_places_too() {
    let made = "CREATE TABLE items (id INTEGER PRIMARY KEY, amount TEXT);
        INSERT INTO items VALUES (-9223372036854775808, '1'), (-7, '2.5'), (-1, NULL), (0, '3'),
            (8, '4')";
    let source: (&str, &[_]) = ("items", &[ID, ("amount", "decimal")]);
    tables(made, &[source]).gives(Ok(&[
        "rowid:-9223372036854775808 \"1\" \"-9223372036854775808\"",
        "rowid:-7 \"2.5\" \"-7\"",
        "rowid:-1 null \"-1\"",
        "rowid:0 \"3\" \"0\"",
        "rowid:8 \"4\" \"8\"",
    ]));
    let made = format!("{made}; UPDATE items SET amount = 'x' WHERE id = -7");
    tables(&made, &[source]).gives(Err(
        "INVALID_DECIMAL: rowid -7, field amount: expected a decimal number such as 12.50",
    ));
}

#[test]
fn tables_of_one_database_can_be_read_in_different_ways() {
    let made = "CREATE TABLE plain (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE made (id INTEGER PRIMARY KEY, name TEXT, loud TEXT AS (upper(name)));
        INSERT INTO plain VALUES (1, 'a'), (2, 'b');
        INSERT INTO made (id, name) VALUES (3, 'c'), (4, NULL)";
    let sources: [(&str, &[_]); 3] = [
        ("made", &[ID, ("loud", "string")]),
        ("plain", &[ID, ("name", "string")]),
        ("none", &[ID]),
    ];
    let files = tables(made, &sources[..2]);
    files.gives(Ok(&[
        "rowid:3 \"3\" \"C\"",
        "rowid:4 \"4\" null",
        "rowid:1 \"1\" \"a\"",
        "rowid:2 \"2\" \"b\"",
    ]));
    // What is wrong with one source is not wrong for the others.
    let says = "INVALID_BINDING in none: declared SQLite table none does not exist";
    tables(made, &sources).gives(Err(says));
}

#[test]
fn a_table_without_records_is_read() {
    let made = "CREATE TABLE items (id INTEGER PRIMARY KEY); CREATE TABLE more (id INT);
        INSERT INTO more VALUES (1), (2)";
    let sources: [(&str, &[_]); 2] = [("items", &[ID]), ("more", &[ID])];
    tables(made, &sources).gives(Ok(&["rowid:1 \"1\"", "rowid:2 \"2\""]));
}

#[test]
fn a_text_that_is_too_long_is_worse_than_a_wrong_value() {
    let made = "CREATE TABLE items (id INTEGER PRIMARY KEY, amount, name TEXT);
        INSERT INTO items VALUES (100, 200, 'abc'), (101, 1.5, 'abcd')";
    let fields: &[_] = &[ID, ("amount", "decimal"), ("name", "string")];
    let mut files = tables(made, &[("items", fields)]);
    files.gives(Err(
        "INVALID_VALUE: rowid 101, field amount: expected a decimal number such as 12.50, not a REAL, which is not exact",
    ));
    // The length of a whole number does not count.
    files.policy.limits.field_bytes = 3;
    files.gives(Err("RESOURCE_LIMIT: single SQLite text value bytes"));
    files.policy.limits.field_bytes = 2;
    files.gives(Err("RESOURCE_LIMIT: single SQLite text value bytes"));
}

#[test]
fn sources_share_what_memory_there_is_in_their_order() {
    let rows = "WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 500)
        SELECT id * 1000003, 'some text ' || id FROM n";
    let made = format!(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO a {rows};
         CREATE TABLE b (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO b {rows}"
    );
    let fields: &[_] = &[ID, ("name", "string")];
    let mut files = tables(&made, &[("a", fields), ("b", fields)]);
    let mut subjects = std::collections::BTreeSet::new();
    let mut last = String::new();
    for most in (0..100_000).step_by(2_000) {
        files.policy.limits.retained_bytes = most;
        let whole = files.read(1 << 20, 1);
        assert_eq!(whole.is_ok(), files.read(700, 4).is_ok(), "{most}");
        if let Err(error) = whole {
            assert_eq!(Err(&error), files.read(700, 4).as_ref(), "{most}");
            // First there is no room for the first source, and then for the second.
            assert!(error >= last, "{last} and then {error}");
            subjects.insert(error.clone());
            last = error;
        }
    }
    assert_eq!(subjects.len(), 2, "{subjects:?}");
}
