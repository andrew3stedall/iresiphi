//! Parts of a sheet that are read by column.
use super::cuts::Files;
use super::*;
use crate::adapters::reader_cases::SHEETS;

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

/// A range in the middle of a sheet, with other things on every side of it.
#[test]
fn a_range_is_read_without_what_is_around_it() {
    let text = |at: &str, text: &str| format!("<c r=\"{at}\" t=\"str\"><v>{text}</v></c>");
    let number = |at: &str, number: &str| format!("<c r=\"{at}\"><v>{number}</v></c>");
    let row = |row: usize, cells: &[String]| format!("<row r=\"{row}\">{}</row>", cells.concat());
    let rows = [
        row(1, &[text("A1", "Report"), text("H1", "id")]),
        // The names of another table have the same texts as those of the range.
        row(
            4,
            &[
                text("A4", "id"),
                text("C4", "id"),
                text("D4", "name"),
                text("E4", "count"),
                text("G4", "name"),
            ],
        ),
        row(
            5,
            &[
                number("A5", "9"),
                text("C5", "a"),
                text("D5", "one"),
                number("E5", "1"),
                text("G5", "x"),
            ],
        ),
        row(6, &[text("C6", "b"), number("E6", "2"), text("G6", "y")]),
        // Nothing of the range is in these.
        row(7, &[text("G7", "z")]),
        row(8, &[text("A8", "z")]),
        row(9, &[text("C9", "below"), text("E9", "no number")]),
    ];
    let sheet = format!(
        "<worksheet xmlns=\"{MAIN}\"><sheetData>{}</sheetData></worksheet>",
        rows.concat()
    );
    let mut name = field("name", "string");
    name["nullable"] = true.into();
    let fields = serde_json::json!({
        "id": field("id", "string"), "name": name, "count": field("count", "int64"),
    });
    let case = Case {
        files: vec![sheet],
        sources: vec![
            serde_json::json!({"id": "flat", "projection": {"fields": fields}, "identity": ["id"], "grain": ["id"]}),
        ],
        adapter: Adapter::Xlsx,
        settings: serde_json::json!({"range": "Middle", "header_row": 1}),
    };
    for threads in [1, 3] {
        // Both ways to read it find the same, and the faster one did not give it up.
        assert_eq!(compare(&case, &Policy::default(), threads), Some(1));
    }
}

/// Something that the faster way to read a sheet has no case for changes nothing.
#[test]
fn whole_columns_hold_what_single_records_do() {
    let mut read = 0;
    for kind in SHEETS..KINDS {
        for seed in 0..60 {
            let mut case = seeded(kind, seed);
            let files = |case: &Case| {
                let (written, encoded) = ((case.adapter, case.settings.clone()), case.encoded());
                let encoded: Vec<_> = encoded.iter().map(Vec::as_slice).collect();
                Files::new(written, &case.sources, &encoded)
            };
            let columns = files(&case).read(1 << 20, 1);
            for text in &mut case.files {
                *text = text.replacen("<sheetData>", "<sheetData><!-- one -->", 1);
            }
            let records = files(&case).read(1 << 20, 1);
            read += usize::from(columns.is_ok());
            // What is said of a file that is broken can name a place in it.
            if columns.is_ok() || records.is_ok() {
                assert_eq!(columns, records, "kind {kind}, seed {seed}");
            }
        }
    }
    assert!(read > 250, "{read}");
}
