//! A CSV file gives the same however it is cut and whichever thread is faster.
use super::cuts::Files;
use super::*;
use serde_json::{Value as Json, json};

/// A source of the columns A, a text that identifies the record, and B, a whole number.
fn files_of(files: &[&[u8]], settings: Json) -> Files {
    let fields = json!({"a": field("/A", "string"), "b": field("/B", "int64")});
    let source = json!({
        "id": "s", "identity": ["a"], "grain": ["a"], "projection": {"fields": fields},
    });
    Files::new((Adapter::Csv, settings), &[source], files)
}

const TOTALS: &str = "A,B\r\n\"p\nq\",1\r\nTotal\n\"a\"\"b\",2\n";

#[test]
fn a_file_can_be_cut_at_every_byte() {
    let without = || json!({"leave_out": {"A": "Total"}});
    let good: &[&str] = &["record:2 \"p\\nq\" \"1\"", "record:4 \"a\\\"b\" \"2\""];
    files_of(&[TOTALS.as_bytes()], without()).gives(Ok(good));
    let wrong = TOTALS.replace(",2", ",x");
    let value = "INVALID_VALUE: record 4, field b: expected a whole number";
    files_of(&[wrong.as_bytes()], without()).gives(Err(value));
    // What cannot be read at all is worse than a value before it. Quotes are counted from the
    // start of the file, and those after this one say nothing about where records end.
    let worse = wrong + "bad\"\n\"z\n";
    let stray = "INVALID_CSV: quote in unquoted field at byte 32";
    files_of(&[worse.as_bytes()], without()).gives(Err(stray));
}

#[test]
fn a_row_is_left_out_before_its_fields_are_counted() {
    let settings = json!({"leave_out": {"A": {"starts_with": "Tot"}}});
    let rows = b"A,B\nTotal,1,2\nx,3";
    files_of(&[rows], settings.clone()).gives(Ok(&["record:3 \"x\" \"3\""]));
    files_of(&[rows], json!({}))
        .gives(Err("INVALID_CSV: record 2 has 3 fields; header declares 2"));
    // The limit on a field holds for a row that is left out too.
    let mut files = files_of(&[rows], settings);
    files.policy.limits.field_bytes = 4;
    files.gives(Err("RESOURCE_LIMIT: CSV field bytes"));
}

#[test]
fn the_first_file_with_something_wrong_is_named() {
    let good = b"A,B\n1,1\n2,2\n".as_slice();
    let values = b"A,B\n3,x\n4,4\n5,y\n".as_slice();
    let worst = b"A,C\n".as_slice();
    files_of(&[good, values, worst], json!({})).gives(Err(
        "INVALID_VALUE: file 2, record 2, field b: expected a whole number; 2 records failed",
    ));
    // A limit on the records counts those that can be used, one file after another.
    let mut files = files_of(&[good, values, worst], json!({}));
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
    let mut files = files_of(&[whole.as_bytes()], json!({}));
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
    let mut files = files_of(&[wrong.as_bytes()], json!({}));
    files.policy.limits.retained_bytes = least;
    let end = format!(
        "INVALID_CSV: unterminated quoted field at byte {}",
        wrong.len()
    );
    files.gives(Err(&end));
    files.policy.limits.retained_bytes = least - 1;
    files.gives(Err(no_room));
}
