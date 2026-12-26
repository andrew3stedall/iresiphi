//! Random SQLite databases.
use super::*;
use rusqlite::{Connection, ffi, params_from_iter, types::Value as Stored};

/// The columns that a source can read, and the types that a table can declare for each:
/// first those that keep the usual values as they are.
const COLUMNS: [(&str, &[&str], &[&str]); 9] = [
    (
        "id",
        &["INTEGER PRIMARY KEY", "INTEGER", "", "INT PRIMARY KEY"],
        &["INTEGER PRIMARY KEY DESC", "NUMERIC UNIQUE", "BIGINT"],
    ),
    (
        "name",
        &["TEXT", "VARCHAR(20)", ""],
        &["TEXT COLLATE NOCASE", "DOUBLE PRECISION", "BLOB"],
    ),
    ("amount", &["TEXT", ""], &["INTEGER", "DECIMAL(10,2)"]),
    ("day", &["TEXT", "DATE", ""], &["REAL"]),
    ("open", &["INTEGER", "BOOLEAN", ""], &["FLOAT"]),
    ("when", &["TEXT", "DATETIME", ""], &["ANY"]),
    ("age", &["INTEGER", "INT", "BIGINT", ""], &["REAL", "TEXT"]),
    ("note", &["TEXT", ""], &["TEXT DEFAULT 'none'"]),
    ("unread", &["BLOB", "", "TEXT"], &["REAL"]),
];

fn text(text: &str) -> Stored {
    Stored::Text(text.into())
}

/// A value for the column `name`.
fn value(writer: &mut Writer, name: &str, number: i64) -> Stored {
    let long = "a text, é, that needs more pages than one. ".repeat(1 + writer.random.below(90));
    let random = &mut writer.random;
    let (usual, odd, wrong): (Stored, Vec<Stored>, Vec<Stored>) = match name {
        "id" => return Stored::Integer(number),
        "name" => (
            text(&format!("name {}", random.below(30))),
            vec![
                Stored::Null,
                text(""),
                text("a\"b\\c\n"),
                text("\\N"),
                text("a\0b"),
                text("é, ü"),
                text(&long),
            ],
            vec![
                Stored::Integer(7),
                Stored::Real(1.5),
                Stored::Blob(vec![0xff, 1]),
            ],
        ),
        "amount" => (
            match random.below(3) {
                0 => Stored::Integer(random.below(5000) as i64),
                1 => text(&format!("{}.{:02}", random.below(5000), random.below(100))),
                _ => text(&format!("-{}.5", random.below(500))),
            },
            vec![
                Stored::Null,
                text("0.000"),
                text("+7.10"),
                text("007"),
                text("-0.0"),
                Stored::Integer(999_999_999_999_999_999),
                // More digits than a column has room for.
                match random.below(12) {
                    0 => Stored::Integer(-1_000_000_000_000_000_000),
                    1 => text("1234567890123456789.5"),
                    _ => Stored::Integer(-999_999_999_999_999_999),
                },
            ],
            vec![
                text("1e3"),
                text(""),
                Stored::Real(12.5),
                Stored::Blob(vec![]),
            ],
        ),
        "day" => (
            text(&format!(
                "2024-0{}-1{}",
                1 + random.below(9),
                random.below(10)
            )),
            vec![Stored::Null, text("2024-02-29")],
            vec![text("2023-02-29"), Stored::Integer(20240101), text("")],
        ),
        "open" => (
            Stored::Integer(random.below(2) as i64),
            vec![Stored::Null],
            vec![Stored::Integer(2), text("true"), Stored::Integer(-1)],
        ),
        "when" => (
            text(&format!("2024-01-02T03:04:{}Z", 10 + random.below(50))),
            vec![Stored::Null, text("2024-01-02T03:04:05.120+02:00")],
            vec![text("x"), Stored::Integer(3)],
        ),
        "age" => (
            // Numbers of every size that a record can hold, but not too long for a decimal.
            Stored::Integer((random.next() << 20) as i64 >> (5 + random.below(59))),
            vec![
                Stored::Null,
                Stored::Integer(i64::MIN),
                Stored::Integer(i64::MAX),
                Stored::Integer(0),
                Stored::Integer(1),
            ],
            vec![text("12"), Stored::Real(2.5), text("x")],
        ),
        "note" => (
            text(&format!("note {number}")),
            vec![Stored::Null, text(&long)],
            vec![Stored::Blob(vec![1])],
        ),
        _ => (
            Stored::Blob(vec![7; random.below(40)]),
            vec![
                Stored::Null,
                Stored::Real(1.25),
                Stored::Blob(vec![0xfe; 3000]),
            ],
            vec![Stored::Real(f64::MAX)],
        ),
    };
    let nth = |random: &mut Random, all: Vec<Stored>| all[random.below(all.len())].clone();
    if writer.wrong() {
        nth(&mut writer.random, wrong)
    } else if writer.odd() {
        nth(&mut writer.random, odd)
    } else {
        usual
    }
}

/// Make the table `name` with random records.
fn table(writer: &mut Writer, conn: &Connection, name: &str) {
    let mut columns: Vec<(&str, &str)> = COLUMNS
        .iter()
        .map(|(column, usual, odd)| {
            let is_odd = writer.odd() && *column != "id" || writer.random.one_in(9) && writer.odd();
            let kinds = if is_odd { odd } else { usual };
            (*column, writer.random.pick(kinds))
        })
        .collect();
    let by = writer.random.below(columns.len());
    columns.rotate_left(by);
    // Some records are from before a column was added.
    let later = writer.random.one_in(3).then(|| {
        let at = columns.iter().position(|(column, _)| *column == "note");
        columns.remove(at.unwrap())
    });
    let generated = writer.odd() && writer.random.one_in(4);
    let declared = columns
        .iter()
        .map(|(column, kind)| format!("\"{column}\" {kind}"));
    let mut declared: Vec<_> = declared.collect();
    if generated {
        let kind = writer.random.pick(&["VIRTUAL", "STORED"]);
        let at = writer.random.below(declared.len());
        declared.insert(at, format!("made TEXT AS (name || '!') {kind}"));
    }
    conn.execute_batch(&format!(
        "CREATE TABLE \"{name}\" ({})",
        declared.join(", ")
    ))
    .unwrap();
    if writer.random.one_in(4) {
        let by = writer.random.pick(&["name", "age, id", "unread"]);
        conn.execute_batch(&format!("CREATE INDEX \"by {name}\" ON \"{name}\" ({by})"))
            .unwrap();
    }
    let rows = match writer.random.one_in(30) {
        true => 2500,
        false => writer.random.pick(&[0, 1, 3, 12, 40, 200]),
    };
    // Rowids are given, or are what SQLite makes of them.
    let given = writer.random.one_in(3);
    let mut rowid = match writer.random.below(8) {
        0 => i64::MAX - 1_000_000_000,
        1 if writer.odd() => -5,
        _ => 1,
    };
    let mut number = 0;
    let add_at = later.map(|_| writer.random.below(rows + 1));
    for nth in 0..=rows {
        if add_at == Some(nth) {
            let (column, kind) = later.unwrap();
            conn.execute_batch(&format!(
                "ALTER TABLE \"{name}\" ADD COLUMN \"{column}\" {kind}"
            ))
            .unwrap();
            columns.push(later.unwrap());
        }
        if nth == rows {
            break;
        }
        number += i64::from(!writer.wrong()) * writer.random.pick(&[1, 1, 1, 2]);
        rowid += writer.random.pick(&[1, 1, 1, 1, 1, 2, 300]);
        let mut names = columns
            .iter()
            .map(|(column, _)| format!("\"{column}\""))
            .collect::<Vec<_>>();
        let mut values: Vec<Stored> = columns
            .iter()
            .map(|(column, _)| value(writer, column, number))
            .collect();
        if given {
            names.push("rowid".into());
            values.push(Stored::Integer(rowid));
        }
        let marks = vec!["?"; values.len()].join(", ");
        let insert = format!(
            "INSERT INTO \"{name}\" ({}) VALUES ({marks})",
            names.join(", ")
        );
        // A key that is there already is not one of the things to test here.
        let _ = conn
            .prepare_cached(&insert)
            .unwrap()
            .execute(params_from_iter(values));
        if writer.wrong() {
            // A text that is not valid.
            let wrong = "SET name = CAST(x'6180ff' AS TEXT) WHERE rowid = last_insert_rowid()";
            conn.execute_batch(&format!("UPDATE \"{name}\" {wrong}"))
                .unwrap();
        }
    }
    if writer.random.one_in(4) {
        let every = writer.random.pick(&[2, 3, 50]);
        conn.execute_batch(&format!("DELETE FROM \"{name}\" WHERE rowid % {every} = 1"))
            .unwrap();
    }
}

/// A random database, and sources that read its tables. The second value says that nothing in
/// it is unusual.
pub(in crate::adapters) fn database(seed: u64) -> (Vec<serde_json::Value>, Vec<u8>, bool) {
    let odd = match seed % 4 {
        0 => usize::MAX,
        1 | 3 => 40,
        _ => 8,
    };
    let mut writer = Writer {
        random: Random((seed + 1) * 6_700_417),
        style: Style {
            odd,
            wrong: if seed % 4 == 3 { 300 } else { usize::MAX },
        },
        text: String::new(),
    };
    (0..3).for_each(|_| _ = writer.random.next());
    let (sources, bytes) = made(&mut writer, if seed % 4 == 3 { 2 } else { usize::MAX }, "");
    (sources, bytes, odd == usize::MAX)
}

/// A random database, one in `damaged` of which has some wrong bytes, and sources that read
/// its tables. `more` is done with the database last.
fn made(writer: &mut Writer, damaged: usize, more: &str) -> (Vec<serde_json::Value>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.db");
    let conn = Connection::open(&path).unwrap();
    let size = writer.random.pick(&[512, 512, 1024, 4096, 65536]);
    if writer.random.one_in(5) {
        let mut reserved: std::ffi::c_int = writer.random.pick(&[1, 8, 32]);
        // SAFETY: the connection is open, and SQLite reads and writes one int.
        let code = unsafe {
            ffi::sqlite3_file_control(
                conn.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_RESERVE_BYTES,
                (&raw mut reserved).cast(),
            )
        };
        assert_eq!(code, ffi::SQLITE_OK);
    }
    let encoding = match writer.odd() && writer.random.one_in(4) {
        true => "UTF-16le",
        false => "UTF-8",
    };
    let vacuum = writer.random.pick(&[0, 0, 1, 2]);
    conn.execute_batch(&format!(
        "PRAGMA page_size = {size}; PRAGMA encoding = '{encoding}';
         PRAGMA auto_vacuum = {vacuum}; PRAGMA synchronous = OFF; BEGIN"
    ))
    .unwrap();
    let ids = &["flat", "other", "third"][..writer.random.pick(&[1, 1, 2, 3])];
    for id in ids {
        table(writer, &conn, id);
    }
    conn.execute_batch(more).unwrap();
    conn.execute_batch("COMMIT").unwrap();
    if writer.random.one_in(4) {
        conn.execute_batch("VACUUM").unwrap();
    }
    if writer.wrong() {
        conn.execute_batch("PRAGMA journal_mode = WAL").unwrap();
    }
    conn.close().unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    if damaged < usize::MAX && writer.random.one_in(damaged) {
        damage(&mut writer.random, &mut bytes, size);
    }
    let sources = ids.iter().map(|id| {
        let mut source = flat(id, None);
        let fields = source["projection"]["fields"].as_object_mut().unwrap();
        for field in fields.values_mut() {
            let name = field["path"].as_str().unwrap().rsplit('/').next().unwrap();
            field["path"] = name.into();
        }
        if writer.random.one_in(2) {
            fields.insert("note".into(), field("note", "string"));
        }
        if writer.random.one_in(4) {
            fields.insert("again".into(), field("age", "decimal"));
        }
        if writer.random.one_in(4) {
            fields.retain(|name, _| ["id", "open"].contains(&name.as_str()));
        }
        source
    });
    (sources.collect(), bytes)
}

/// A database in which much is wrong, and what reads it.
pub(in crate::adapters) struct TablesCase {
    pub(in crate::adapters) sources: Vec<serde_json::Value>,
    pub(in crate::adapters) settings: serde_json::Value,
    pub(in crate::adapters) file: Vec<u8>,
}

/// What a source can be bound to beside an ordinary table: something that has no rowids, or
/// hides them.
const OTHERS: [&str; 4] = [
    "CREATE VIEW \"flat view\" AS SELECT * FROM flat",
    "CREATE TABLE \"rowless\" (id INTEGER PRIMARY KEY, name TEXT) WITHOUT ROWID",
    "CREATE TABLE \"hidden\" (id INTEGER, rowid TEXT, _rowid_ TEXT, oid TEXT)",
    "CREATE TABLE \"half hidden\" (id INTEGER, rowid TEXT);
     INSERT INTO \"half hidden\" VALUES (3, 'x'), (4, NULL)",
];

/// A database in which much is wrong, and limits that some of them are beyond.
pub(in crate::adapters) fn faulty_tables(seed: u64) -> (TablesCase, Vec<(&'static str, usize)>) {
    let mut random = Random((seed + 1) * 32_452_843);
    (0..3).for_each(|_| _ = random.next());
    let wrong = random.pick(&[20, 100, 1000, 100_000]);
    let mut writer = Writer {
        random,
        style: Style { odd: 12, wrong },
        text: String::new(),
    };
    let more = writer.random.pick(&OTHERS);
    let (mut sources, mut file) = made(&mut writer, 4, more);
    let random = &mut writer.random;
    for source in &mut sources {
        let fields = source["projection"]["fields"].as_object_mut().unwrap();
        for field in fields.values_mut() {
            if random.one_in(12) {
                field["nullable"] = (field["nullable"] != true).into();
            }
            if random.one_in(60) {
                let kind = ["string", "int64", "decimal", "date", "boolean", "timestamp"];
                field["data_type"]["kind"] = random.pick(&kind).into();
            }
            if random.one_in(300) {
                field["header"] = true.into();
            }
            if random.one_in(300) {
                field["path"] = "missing".into();
            }
        }
        if random.one_in(100) {
            source["projection"]["array"] = "/items".into();
        }
    }
    if random.one_in(12) {
        let id = more.split('"').nth(1).unwrap();
        let mut source = flat(random.pick(&[id, id, "none"]), None);
        let id = field("id", "int64");
        source["projection"]["fields"] = serde_json::json!({ "id": id });
        let at = random.below(sources.len() + 1);
        sources.insert(at, source);
    }
    match random.below(80) {
        0 => file.clear(),
        1 => file.truncate(random.below(file.len()).max(1)),
        2 => file[..16].copy_from_slice(b"not a database, "),
        _ => {}
    }
    let mut limits = Vec::new();
    if random.one_in(2) {
        limits.push(random.pick(&[
            ("field_bytes", 4),
            ("field_bytes", 9),
            ("field_bytes", 16),
            ("field_bytes", 100),
            ("field_bytes", 1000),
            ("lookup_rows", 2),
            ("lookup_rows", 20),
            ("lookup_rows", 100),
            ("file_bytes", file.len().saturating_sub(1)),
            ("batch_rows", 7),
        ]));
        if random.one_in(8) {
            limits.push(("input_bytes", file.len().saturating_sub(1)));
        }
    }
    let settings = match random.below(20) {
        0 => serde_json::json!({"unknown": 1}),
        1 => serde_json::json!({"timezone": "Europe/Nowhere"}),
        2..6 => serde_json::json!({"timezone": "Europe/Amsterdam"}),
        _ => serde_json::json!({}),
    };
    let case = TablesCase {
        sources,
        settings,
        file,
    };
    (case, limits)
}

/// Change a few bytes of a database, mostly those that say where other things are.
fn damage(random: &mut Random, bytes: &mut Vec<u8>, page: usize) {
    for _ in 0..random.pick(&[1, 1, 3]) {
        let start = random.below(bytes.len().div_ceil(page).max(1)) * page;
        let within = match random.below(4) {
            0 => random.below(page),
            1 => random.below(12),
            _ => random.below(60),
        };
        let Some(byte) = bytes.get_mut(start + within) else {
            continue;
        };
        *byte = match random.below(3) {
            0 => random.next() as u8,
            1 => byte.wrapping_add(1),
            _ => *byte ^ 1 << random.below(8),
        };
    }
    if random.one_in(12) {
        bytes.truncate(random.below(bytes.len()));
    }
}
