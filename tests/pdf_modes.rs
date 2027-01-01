//! Lines and blocks of a PDF, read through the public API: their text and boxes, and that they
//! are made of the same words, with the same numbers, as when each word is a record.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::model::*;
use iresiphi::validation::{DataChecks, validate_bound};
use serde_json::json;
use support::*;

/// Each record of `bytes` in this mode as its text and its box.
fn read(bytes: &[u8], mode: &str) -> Vec<(String, String)> {
    let rows = Case::new(bytes).mode(mode).read().unwrap();
    let record = |row: &Row| (text(row, "text").to_owned(), bbox(row).join(" "));
    rows.iter().map(record).collect()
}

fn said(records: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = |(text, bbox): &(&str, &str)| ((*text).to_owned(), (*bbox).to_owned());
    records.iter().map(owned).collect()
}

fn two_columns() -> String {
    let parts = [
        at(72, 200, "Total 12.50"),
        at(300, 89, "Dock"),
        at(300, 75, "Ship to"),
        at(72, 86, "Acme"),
        at(72, 72, "Bill to"),
    ];
    parts.concat()
}

fn uneven() -> String {
    [
        at(72, 100, "left"),
        at(200, 106, "right"),
        at(300, 107, "low"),
    ]
    .concat()
}

fn mixed_sizes() -> String {
    [
        "BT /F1 12 Tf 72 692 Td (12.50) Tj /F1 6 Tf 4 Ts (2) Tj 0 Ts ET ".to_owned(),
        "BT /F1 24 Tf 200 692 Td (Large) Tj ET ".to_owned(),
        at(72, 120, "small"),
    ]
    .concat()
}

#[test]
fn columns_beside_each_other_are_read_across() {
    // Text of 12 points goes from 8.62 above its baseline to 2.48 below it.
    let bytes = page(&two_columns());
    let lines = [
        ("Bill to Ship to", "72.00 63.38 337.36 77.48"),
        ("Acme Dock", "72.00 77.38 327.34 91.48"),
        ("Total 12.50", "72.00 191.38 132.04 202.48"),
    ];
    assert_eq!(read(&bytes, "lines"), said(&lines));
    let blocks = [
        ("Bill to Ship to\nAcme Dock", "72.00 63.38 337.36 91.48"),
        lines[2],
    ];
    assert_eq!(read(&bytes, "blocks"), said(&blocks));
}

#[test]
fn a_line_has_the_words_at_almost_the_same_height() {
    // Six points are half the size, and seven are more.
    let lines = [
        ("left right", "72.00 91.38 223.34 108.48"),
        ("low", "300.00 98.38 318.00 109.48"),
    ];
    assert_eq!(read(&page(&uneven()), "lines"), said(&lines));
}

#[test]
fn a_line_is_as_tall_as_its_largest_word() {
    let bytes = page(&mixed_sizes());
    let lines = [
        ("12.50 2 Large", "72.00 82.77 261.37 104.97"),
        ("small", "72.00 111.38 100.00 122.48"),
    ];
    assert_eq!(read(&bytes, "lines"), said(&lines));
    let block = [("12.50 2 Large\nsmall", "72.00 82.77 261.37 122.48")];
    assert_eq!(read(&bytes, "blocks"), said(&block));
}

/// The smallest left and top edges of `rows`, and the largest right and bottom ones.
fn around(rows: &[&Row]) -> [String; 4] {
    ["x0", "y0", "x1", "y1"].map(|name| {
        let edges = rows.iter().map(|row| text(row, name));
        let by_size = |a: &&str, b: &&str| {
            let number = |text: &str| text.parse::<f64>().unwrap();
            number(a).total_cmp(&number(b))
        };
        let found = match name {
            "x0" | "y0" => edges.min_by(by_size),
            _ => edges.max_by(by_size),
        };
        found.unwrap().to_owned()
    })
}

#[test]
fn all_modes_have_the_same_words_and_numbers() {
    let contents = [two_columns(), String::new(), uneven(), mixed_sizes()];
    let turned = ("/MediaBox[-20 30 592 700]/Rotate 90", &*contents[0]);
    let upright = contents.iter().map(|content| ("", content.as_str()));
    let bytes = pages(HELVETICA, &upright.chain([turned]).collect::<Vec<_>>(), &[]);
    for units in ["points", "normalized"] {
        let read = |mode: &str| {
            let case = Case::new(&bytes).mode(mode).setting("units", json!(units));
            case.read().unwrap()
        };
        let words = read("words");
        let number = |row: &Row, name: &str| text(row, name).to_owned();
        for (mode, id) in [("lines", "line_id"), ("blocks", "block_id")] {
            let of_record = |row: &Row| (number(row, "page"), number(row, id));
            let groups: Vec<Vec<&Row>> = words
                .chunk_by(|a, b| of_record(a) == of_record(b))
                .map(|group| group.iter().collect())
                .collect();
            let records = read(mode);
            assert_eq!(records.len(), groups.len());
            for (record, group) in records.iter().zip(groups) {
                assert_eq!(of_record(record), of_record(group[0]));
                assert_eq!(number(record, "block_id"), number(group[0], "block_id"));
                assert_eq!(bbox(record).map(str::to_owned), around(&group));
                let joined = group.iter().map(|word| text(word, "text"));
                let joined: Vec<_> = joined.collect();
                assert_eq!(text(record, "text").replace('\n', " "), joined.join(" "));
                assert_eq!(record.fields["confidence"], Value::Null);
                assert_eq!(text(record, "origin"), "native");
            }
        }
    }
}

#[test]
fn lines_do_not_depend_on_when_they_are_drawn() {
    let parts = [
        at(72, 100, "left"),
        at(200, 106, "right"),
        at(72, 120, "next"),
    ];
    let reversed: Vec<_> = parts.iter().rev().cloned().collect();
    for mode in ["lines", "blocks"] {
        let read = |parts: &[String]| read(&page(&parts.concat()), mode);
        assert_eq!(read(&parts), read(&reversed));
    }
}

#[test]
fn evidence_points_to_the_line_or_block() {
    let content = two_columns();
    let bytes = pages(HELVETICA, &[("", ""), ("", &content)], &[]);
    for (mode, location) in [("lines", "page:2 line:3"), ("blocks", "page:2 block:2")] {
        let case = Case::new(&bytes).mode(mode);
        let report = case.run();
        assert_eq!(report.manifest["sources"]["words"]["formats"]["mode"], mode);
        let last = report.evidence.last().unwrap();
        assert_eq!(last["source"]["location"], location);
        let row = case.read().unwrap().pop().unwrap();
        assert_eq!(row.reference.location, location);
        let place = json!([{"page":2,"bbox":bbox(&row),"origin":"native"}]);
        for name in ["text", "x0", "block_id"] {
            assert_eq!(last["field_locations"][name], place);
        }
        let bare = case.setting("field_bboxes", json!(false)).run();
        let last = bare.evidence.last().unwrap();
        assert_eq!(last["source"]["location"], location);
        assert!(last.get("field_locations").is_none());
    }
}

#[test]
fn a_column_that_a_mode_does_not_have_is_refused() {
    for (mode, column) in [
        ("lines", "word_id"),
        ("blocks", "word_id"),
        ("blocks", "line_id"),
    ] {
        // The file is not needed for this.
        let mut case = Case::new(b"never read").mode(mode);
        let source = &mut case.recipe.sources[0];
        let read = source.projection.fields.get_mut("block_id").unwrap();
        read.path = format!("/{column}");
        let error = case.error();
        assert_eq!(error.code, "INVALID_PROJECTION");
        let says = format!("block_id reads {column}, which the {mode} of a PDF do not have");
        assert!(error.message.contains(&says), "{}", error.message);
        let remedy = error.remediation.unwrap();
        assert!(
            remedy.contains("block_id") && !remedy.contains(column),
            "{remedy}"
        );
        let report = validate_bound(&case.recipe, &case.bindings, &case.policy, DataChecks::None);
        let mut found = report
            .checks
            .iter()
            .filter_map(|check| check.diagnostic.as_ref());
        assert!(found.any(|error| error.code == "INVALID_PROJECTION"));
    }
}

#[test]
fn the_limit_of_a_field_holds_for_all_the_text_of_a_record() {
    let bytes = page(&[at(72, 72, "one two"), at(72, 86, "ten")].concat());
    let limited = |mode: &str, most: usize| {
        let mut case = Case::new(&bytes).mode(mode);
        case.policy.limits.field_bytes = most;
        case
    };
    for (mode, longest) in [("words", 3), ("lines", 7), ("blocks", 11)] {
        assert!(limited(mode, longest).read().is_ok(), "{mode}");
        let error = limited(mode, longest - 1).error();
        assert_eq!(error.code, "RESOURCE_LIMIT", "{mode}");
        assert!(!format!("{error:?}").contains("two"));
        // Text that nothing reads is not put together.
        let mut without = limited(mode, longest - 1);
        let source = &mut without.recipe.sources[0];
        source.projection.fields.remove("text");
        assert!(without.read().is_ok(), "{mode}");
    }
}
