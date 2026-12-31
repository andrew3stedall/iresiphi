//! Tables of a PDF that have few or no lines, read through the public API: found by the names of
//! their columns, divided by the space between texts or by places that the binding gives. What
//! does not make clear which column or row a text belongs to is refused.
#![cfg(feature = "pdf")]
#[path = "support/pdf_tables.rs"]
mod drawn;
#[path = "support/pdf.rs"]
mod support;
use drawn::*;
use serde_json::{Value as Json, json};
use support::{HELVETICA, at, page, pages};

/// A number whose right edge is at `x`, in the font of the other texts.
fn right(x: f64, down: i32, text: &str) -> String {
    let width = |letter: char| {
        if letter.is_ascii_digit() {
            6.672
        } else {
            3.336
        }
    };
    let width: f64 = text.chars().map(width).sum();
    let moved = x - width;
    format!("q 1 0 0 1 {moved:.3} 0 cm {}Q ", at(0, down, text))
}

fn spaced(bytes: &[u8], columns: &[&'static str]) -> Tables {
    Tables::new(bytes, columns)
        .setting("vertical_strategy", json!("text"))
        .setting("horizontal_strategy", json!("text"))
}

const NAMES: [&str; 4] = ["Item", "Description", "Qty", "Amount"];

/// The names at the left of columns whose numbers are at the right.
fn names(down: i32) -> String {
    let left = texts(&[(50, down, "Item"), (110, down, "Description")]);
    left + &texts(&[(300, down, "Qty"), (360, down, "Amount")])
}

fn row(down: i32, item: &str, description: &str, quantity: &str, amount: &str) -> String {
    let left = texts(&[(50, down, item), (110, down, description)]);
    left + &right(322.0, down, quantity) + &right(402.0, down, amount)
}

fn invoice() -> String {
    let above = texts(&[
        (50, 40, "Example Pty Ltd"),
        (50, 60, "Item prices and the Amount of each line are below"),
        (300, 80, "Order"),
        (360, 80, "PO-7"),
    ]);
    let rows = [
        row(120, "A1", "Hex bolt M8", "4", "10.00"),
        row(140, "B2", "Washer", "150", "1,250.50"),
        row(160, "C3", "Wall anchor", "12", "3.00"),
    ];
    above + &names(100) + &rows.concat()
}

fn three() -> Vec<Vec<String>> {
    said(&[
        &["A1", "Hex bolt M8", "4", "10.00"],
        &["B2", "Washer", "150", "1,250.50"],
        &["C3", "Wall anchor", "12", "3.00"],
    ])
}

fn code(case: &Tables, wanted: &str, message: &str) {
    let error = case.error();
    assert_eq!(error.code, wanted, "{error:?}");
    assert!(error.message.contains(message), "{error:?}");
}

#[test]
fn a_table_is_found_by_the_names_that_are_read() {
    let bytes = page(&(invoice() + &texts(&[(300, 700, "Page 1 of 1")])));
    let case = spaced(&bytes, &NAMES);
    assert_eq!(case.rows(), three());
    let (rows, read) = case.observed().unwrap();
    assert_eq!(rows[2].reference.location, "page:1 table:1 row:4");
    let place = &rows[1].field_locations.as_ref().unwrap()["f1"][0];
    let [left, top, right, bottom] = [0, 1, 2, 3].map(|at| place.bbox[at].parse::<f64>().unwrap());
    assert!(
        left > 65.0 && left < 110.0 && right > 151.0 && right < 300.0,
        "{place:?}"
    );
    assert!(top > 120.0 && bottom < 153.0, "{place:?}");
    let tables = json!({"read": 1, "passed_over": 0, "lines_below": 1});
    assert_eq!(json!(read.tables), tables);
    let formats = read.formats.unwrap();
    assert_eq!(formats["vertical_strategy"], "text");
    assert!(formats.get("snap_tolerance").is_none() && formats.get("header_row").is_none());
    // The columns that nothing reads still have their own space.
    for (columns, rows) in [
        (
            vec!["Item", "Amount"],
            vec![["A1", "10.00"], ["B2", "1,250.50"], ["C3", "3.00"]],
        ),
        (
            vec!["Qty", "Description"],
            vec![
                ["4", "Hex bolt M8"],
                ["150", "Washer"],
                ["12", "Wall anchor"],
            ],
        ),
    ] {
        assert_eq!(json!(spaced(&bytes, &columns).rows()), json!(rows));
    }
    let typed = spaced(&bytes, &[])
        .typed(&[("Qty", "int64", false), ("Amount", "decimal", false)])
        .setting("number_format", json!({"thousands": ","}));
    assert_eq!(typed.rows()[1], ["150", "1250.50"]);
    assert_eq!(typed.run().status.as_str(), "succeeded");
}

#[test]
fn texts_find_their_column_however_they_are_aligned() {
    let line = |down, a: &str, b: &str, c: &str| {
        texts(&[(50, down, a)]) + &right(260.0, down, b) + &right(400.0, down, c)
    };
    let below = [
        line(120, "A1", "5", "10.00"),
        line(140, "B2", "7", "1,000,000.00"),
    ]
    .concat();
    let rows = said(&[&["A1", "5", "10.00"], &["B2", "7", "1,000,000.00"]]);
    let columns = ["Item", "Qty", "Amount"];
    // At the right of the numbers, over their middle, and far to the left of them.
    for (quantity, amount) in [(240, 358), (230, 330), (205, 300), (180, 290)] {
        let names = texts(&[
            (50, 100, "Item"),
            (quantity, 100, "Qty"),
            (amount, 100, "Amount"),
        ]);
        let case = spaced(&page(&(names + &below)), &columns);
        assert_eq!(case.rows(), rows, "{quantity} {amount}");
    }
}

#[test]
fn a_column_can_be_empty_and_a_text_can_have_gaps() {
    let names = names(100);
    let rows = [
        row(120, "A1", "Hex", "4", ""),
        row(140, "B2", "", "150", ""),
        row(160, "", "Wall anchor", "12", ""),
    ];
    let bytes = page(&(names.clone() + &rows.concat()));
    let all = said(&[
        &["A1", "Hex", "4", "-"],
        &["B2", "-", "150", "-"],
        &["-", "Wall anchor", "12", "-"],
    ]);
    assert_eq!(spaced(&bytes, &NAMES).rows(), all);
    let gap = row(120, "A1", "Hex", "4", "1.00") + &at(160, 120, "bolt");
    let bytes = page(&(names + &gap + &row(140, "B2", "Long washer of steel", "1", "2.00")));
    assert_eq!(spaced(&bytes, &NAMES).rows()[0][1], "Hex bolt");
}

#[test]
fn a_long_text_keeps_its_last_word_when_most_rows_lack_a_value() {
    let content = texts(&[
        (50, 100, "Item"),
        (220, 100, "Code"),
        (280, 100, "Place"),
        (50, 120, "bolt of zinc coated steel"),
        (220, 120, "C1"),
        (50, 140, "nut"),
        (220, 140, "C2"),
        (280, 140, "P2"),
        (50, 160, "nylon nut"),
        (280, 160, "P3"),
    ]);
    let case = spaced(&page(&content), &["Item", "Code", "Place"]);
    let wanted = said(&[
        &["bolt of zinc coated steel", "C1", "-"],
        &["nut", "C2", "P2"],
        &["nylon nut", "-", "P3"],
    ]);
    assert_eq!(case.rows(), wanted);
}

#[test]
fn names_that_are_close_to_each_other_are_told_apart() {
    let content = texts(&[
        (50, 100, "Item"),
        (110, 100, "Qty Unit price"),
        (50, 120, "A1"),
        (112, 120, "5"),
    ]) + &right(188.0, 120, "10.00");
    let case = spaced(&page(&content), &["Item", "Qty", "Unit price"]);
    assert_eq!(case.rows(), said(&[&["A1", "5", "10.00"]]));
    code(
        &spaced(&page(&content), &["Item", "Qty"]),
        "INVALID_PROJECTION",
        "no line has the names",
    );
}

#[test]
fn what_is_not_clear_is_refused() {
    let over = row(
        120,
        "A1",
        "A description that goes on up to the quantity",
        "4",
        "10.00",
    );
    let bytes = page(&(names(100) + &over));
    code(
        &spaced(&bytes, &NAMES),
        "INVALID_PDF",
        "between Description and Qty",
    );
    // Nothing that the recipe does not read is said.
    let error = spaced(&bytes, &["Item", "Amount"]).error();
    assert!(
        error.message.contains("between column 2 and column 3"),
        "{error:?}"
    );
    let explicit = spaced(&bytes, &["Item", "Amount"])
        .setting("vertical_strategy", json!("explicit"))
        .setting("explicit_vertical_lines", json!([40, 100, 350, 410]));
    assert_eq!(explicit.rows(), said(&[&["A1", "10.00"]]));
    let explicit = explicit.setting("columns", json!(["Item", null, "Amount"]));
    assert_eq!(
        explicit.setting("crop", json!([0, 105, 612, 792])).rows(),
        said(&[&["A1", "10.00"]])
    );
    // One row where texts touch, among others where they do not.
    let close = row(
        140,
        "B2",
        "Hex bolt of the best steel",
        "40000000000,",
        "10.00",
    );
    let bytes = page(&(names(100) + &row(120, "A1", "Bolt", "4", "1.00") + &close));
    let error = spaced(&bytes, &NAMES).error();
    assert_eq!(error.code, "INVALID_PDF", "{error:?}");
    let beside = page(&(invoice() + &at(520, 140, "note")));
    code(
        &spaced(&beside, &NAMES),
        "INVALID_PDF",
        "table 1 row 3: text is beside the table",
    );
    assert_eq!(
        spaced(&beside, &NAMES)
            .setting("crop", json!([0, 0, 500, 792]))
            .rows(),
        three()
    );
}

#[test]
fn totals_are_left_out_by_a_blank_column() {
    let total = |down, name: &str, amount: &str| at(215, down, name) + &right(402.0, down, amount);
    let bytes = page(
        &(invoice() + &total(178, "Subtotal", "1,263.50") + &total(196, "Total due", "1,389.85")),
    );
    code(&spaced(&bytes, &NAMES), "INVALID_PDF", "row 5");
    let case = spaced(&bytes, &NAMES).setting("leave_out", json!({"Item": ""}));
    assert_eq!(case.rows(), three());
    assert_eq!(case.observed().unwrap().1.left_out, Some(2));
}

#[test]
fn text_below_the_table_is_counted_or_refused() {
    // Far below, and like a row of the table.
    let bytes = page(&(invoice() + &row(300, "D4", "Tape", "1", "2.00")));
    code(
        &spaced(&bytes, &NAMES),
        "INVALID_PDF",
        "a line below it fits its columns",
    );
    let cropped = spaced(&bytes, &NAMES).setting("crop", json!([0, 0, 612, 250]));
    assert_eq!(cropped.rows(), three());
    // A footer with as many texts as the table has does not change its columns.
    let footer = texts(&[
        (80, 400, "Bank 1"),
        (170, 400, "BSB 2 is what you pay to"),
        (330, 400, "Account 3"),
    ]);
    let case = spaced(&page(&(invoice() + &footer)), &NAMES);
    assert_eq!(case.rows(), three());
    assert_eq!(
        case.observed().unwrap().1.tables.unwrap().lines_below,
        Some(1)
    );
}

fn wrapped(downs: [i32; 5]) -> Vec<u8> {
    let [first, more, second, third, last] = downs;
    let content = [
        names(100),
        row(first, "A1", "Hex bolt", "4", "1.00"),
        at(110, more, "with washer"),
        row(second, "B2", "Tape", "5", "2.00"),
        row(third, "C3", "Anchor", "6", "3.00"),
        at(110, last, "of nylon"),
    ];
    page(&content.concat())
}

#[test]
fn text_can_go_on_over_several_lines_of_a_row() {
    let rows = said(&[
        &["A1", "Hex bolt with washer", "4", "1.00"],
        &["B2", "Tape", "5", "2.00"],
        &["C3", "Anchor of nylon", "6", "3.00"],
    ]);
    // As far apart as the rows, and closer than these.
    for downs in [[120, 134, 148, 162, 176], [120, 132, 152, 172, 184]] {
        let bytes = wrapped(downs);
        code(
            &spaced(&bytes, &NAMES),
            "INVALID_PDF",
            "row 3: only one column has text",
        );
        let case = spaced(&bytes, &NAMES).setting("wrapped_columns", json!(["Description"]));
        assert_eq!(case.rows(), rows, "{downs:?}");
        let (read, _) = case.observed().unwrap();
        let numbers: Vec<_> = read.iter().map(|row| &*row.reference.location).collect();
        assert_eq!(
            numbers,
            [
                "page:1 table:1 row:2",
                "page:1 table:1 row:3",
                "page:1 table:1 row:4"
            ]
        );
        let each = spaced(&bytes, &NAMES).setting("wrapped_columns", json!([]));
        assert_eq!(each.rows().len(), 5);
        // Blank text would leave out what goes on.
        let blank = spaced(&bytes, &NAMES).setting("leave_out", json!({"Item": ""}));
        code(&blank, "INVALID_PDF", "only one column has text");
        assert_eq!(
            blank
                .setting("wrapped_columns", json!(["Description"]))
                .rows(),
            rows
        );
    }
    // The text starts above the numbers, and goes on below them.
    let around = [
        names(100),
        at(110, 120, "Hex bolt"),
        row(130, "A1", "", "4", "1.00"),
        at(110, 140, "with washer"),
        at(110, 160, "Tape"),
        row(170, "B2", "", "5", "2.00"),
        at(110, 180, "of paper"),
    ];
    let case =
        spaced(&page(&around.concat()), &NAMES).setting("wrapped_columns", json!(["Description"]));
    let rows = [
        ["A1", "Hex bolt with washer", "4", "1.00"],
        ["B2", "Tape of paper", "5", "2.00"],
    ];
    assert_eq!(json!(case.rows()), json!(rows));
}

#[test]
fn a_remark_is_no_part_of_the_row_above() {
    let bytes = page(&(invoice() + &at(110, 190, "Thank you")));
    let case = || spaced(&bytes, &NAMES).setting("wrapped_columns", json!(["Description"]));
    code(&case(), "INVALID_PDF", "row 5: only one column has text");
    let without = case().setting("leave_out", json!({"Description": "Thank you"}));
    assert_eq!(without.rows(), three());
    // One between rows goes to neither.
    let section = [
        names(100),
        row(120, "A1", "Bolt", "4", "1.00"),
        at(110, 134, "Section 2"),
        row(148, "B2", "Tape", "5", "2.00"),
    ];
    let case = spaced(&page(&section.concat()), &NAMES)
        .setting("wrapped_columns", json!(["Description"]))
        .setting(
            "leave_out",
            json!({"Description": {"starts_with": "Section"}}),
        );
    assert_eq!(case.rows().len(), 2);
    assert_eq!(case.rows()[0][1], "Bolt");
}

#[test]
fn names_can_take_several_lines() {
    let below = [120, 140].map(|down| {
        texts(&[(50, down, "A1")])
            + &right(200.0, down, "2.00")
            + &right(280.0, down, "9.00")
            + &right(360.0, down, "0.90")
    });
    let below = below.concat();
    // A name on two lines, with the others at its top, its bottom, or between.
    for down in [88, 94, 100] {
        let names = texts(&[
            (50, down, "Item"),
            (170, 88, "Unit"),
            (170, 100, "price"),
            (240, down, "Total"),
            (330, down, "Tax"),
        ]);
        let case = spaced(
            &page(&(names + &below)),
            &["Item", "Unit price", "Total", "Tax"],
        )
        .setting("header_rows", json!(2));
        assert_eq!(case.rows()[0], ["A1", "2.00", "9.00", "0.90"], "{down}");
    }
    // One name over two others, with or without a line below it.
    for (x, line, down) in [
        (205, "", 100),
        (205, "", 94),
        (170, "165 696 m 285 696 l S ", 100),
    ] {
        let names = texts(&[
            (50, down, "Item"),
            (x, 88, "Price"),
            (170, 100, "Unit"),
            (240, 100, "Total"),
            (330, down, "Tax"),
        ]);
        let columns = ["Item", "Price / Unit", "Price / Total", "Tax"];
        let bytes = page(&(names + line + &below));
        let case = spaced(&bytes, &columns).setting("header_rows", json!(2));
        assert_eq!(case.rows()[0], ["A1", "2.00", "9.00", "0.90"], "{x} {down}");
        let found = json!(
            spaced(&bytes, &[])
                .setting("header_rows", json!(2))
                .inspect(&[])
        );
        assert_eq!(
            found["tables"][0]["columns"][5]["name"], "Price / Unit",
            "{x} {down}"
        );
    }
    let names = texts(&[
        (50, 100, "Item"),
        (170, 100, "Unit"),
        (240, 100, "Unit"),
        (330, 100, "Tax"),
    ]);
    code(
        &spaced(&page(&(names + &below)), &["Item", "Unit"]),
        "INVALID_PDF",
        "several columns named Unit",
    );
}

#[test]
fn an_empty_cell_can_have_the_value_above_it() {
    let rows = [
        row(120, "A1", "Bolt", "4", "1.00"),
        row(140, "", "Tape", "5", "2.00"),
        row(160, "Subtotal", "", "9", "3.00"),
        row(180, "B2", "Nut", "1", "1.00"),
        row(200, "", "Nail", "2", "2.00"),
    ];
    let bytes = page(&(names(100) + &rows.concat()));
    let case = spaced(&bytes, &["Item", "Amount"])
        .setting("repeated_columns", json!(["Item"]))
        .setting("leave_out", json!({"Item": {"starts_with": "Subtotal"}}));
    let all = [
        ["A1", "1.00"],
        ["A1", "2.00"],
        ["B2", "1.00"],
        ["B2", "2.00"],
    ];
    assert_eq!(json!(case.rows()), json!(all));
    let (rows, _) = case.observed().unwrap();
    let place = |row: usize, field: &str| {
        rows[row].field_locations.as_ref().unwrap()[field][0]
            .bbox
            .clone()
    };
    assert_eq!(place(0, "f0"), place(1, "f0"), "where the value stands");
    assert_ne!(place(0, "f1"), place(1, "f1"));
    // The text of a row that is left out says nothing of those below it.
    let forward = [
        row(120, "Forward", "", "", "9.00"),
        row(140, "A1", "Bolt", "4", "1.00"),
        row(160, "Subtotal", "", "4", "1.00"),
        row(180, "", "Nail", "2", "2.00"),
    ];
    let forward = page(&(names(100) + &forward.concat()));
    let case = spaced(&forward, &["Item", "Amount"])
        .setting("repeated_columns", json!(["Item"]))
        .setting("leave_out", json!({"Item": ["Forward", "Subtotal"]}));
    assert_eq!(case.rows(), said(&[&["A1", "1.00"], &["A1", "2.00"]]));
    // Nothing is filled that the binding does not name.
    let case = spaced(&bytes, &["Item"]).setting("wrapped_columns", json!([]));
    assert_eq!(case.rows()[1], ["-"]);
}

#[test]
fn columns_can_be_named_by_position() {
    let rows = row(120, "A1", "Bolt", "4", "1.00") + &row(140, "B2", "Tape", "5", "2.00");
    let bytes = page(&(at(50, 60, "A letter") + &rows));
    let case = |names: Json| spaced(&bytes, &["what", "cost"]).setting("columns", names);
    let named = case(json!([null, "what", null, "cost"]));
    assert_eq!(named.rows(), said(&[&["Bolt", "1.00"], &["Tape", "2.00"]]));
    assert_eq!(
        named.read().unwrap()[0].reference.location,
        "page:1 table:1 row:1"
    );
    code(
        &case(json!(["what", "cost"])),
        "INVALID_PROJECTION",
        "no line has as many texts",
    );
    // A first row with an empty cell is not left out without a word.
    let bytes = page(&(row(100, "A0", "", "4", "1.00") + &rows));
    let case = spaced(&bytes, &["what"]).setting("columns", json!([null, "what", null, null]));
    code(&case, "INVALID_PDF", "is below another line of texts");
}

#[test]
fn several_tables_and_pages_are_read_or_refused() {
    let other = texts(&[
        (50, 300, "Item"),
        (200, 300, "Weight"),
        (50, 320, "A1"),
        (200, 320, "7 kg"),
    ]);
    let again = names(400) + &row(420, "D4", "Tape", "1", "2.00");
    let first = invoice() + &other + &again;
    let bytes = pages(HELVETICA, &[("", &first), ("", &invoice())], &[]);
    let (rows, read) = spaced(&bytes, &NAMES).observed().unwrap();
    assert_eq!(rows.len(), 7);
    assert_eq!(rows[3].reference.location, "page:1 table:2 row:2");
    assert_eq!(read.tables.unwrap().lines_below, Some(2));
    // A table that goes on without its names, also many pages later and on several threads.
    let more = row(60, "D4", "Tape", "1", "2.00") + &row(80, "E5", "Nail", "1", "2.00");
    for before in [1, 8, 9] {
        let whole = invoice();
        let mut all = vec![("", whole.as_str()); before];
        all.push(("", &more));
        let case = spaced(&pages(HELVETICA, &all, &[]), &NAMES);
        let said = format!("page {}: lines fit the columns", before + 1);
        code(&case, "INVALID_PROJECTION", &said);
        let without = case.setting("pages", json!([format!("1-{before}")]));
        assert_eq!(without.rows().len(), 3 * before);
    }
    let text = at(50, 60, "Terms and conditions of the sale are that you pay");
    let bytes = pages(HELVETICA, &[("", &invoice()), ("", &text), ("", "")], &[]);
    assert_eq!(spaced(&bytes, &NAMES).rows(), three());
}

#[test]
fn places_that_the_binding_gives_divide_cells() {
    let bytes = page(
        &(names(100) + &row(120, "A1", "Bolt", "4", "1.00") + &row(140, "B2", "Tape", "5", "2.00")),
    );
    let rows = said(&[&["A1", "Bolt", "4", "1.00"], &["B2", "Tape", "5", "2.00"]]);
    let columns = json!([45, "100.5", 290, 340, 410]);
    let levels = json!([88, 105, 125, 145]);
    let both = Tables::new(&bytes, &NAMES)
        .setting("vertical_strategy", json!("explicit"))
        .setting("horizontal_strategy", json!("explicit"))
        .setting("explicit_vertical_lines", columns.clone())
        .setting("explicit_horizontal_lines", levels.clone());
    assert_eq!(both.rows(), rows);
    let read = both.read().unwrap();
    let place = &read[0].field_locations.as_ref().unwrap()["f1"][0];
    assert_eq!(place.bbox.join(" "), "100.50 105.00 290.00 125.00");
    let texts = spaced(&bytes, &NAMES)
        .setting("vertical_strategy", json!("explicit"))
        .setting("explicit_vertical_lines", columns);
    assert_eq!(texts.rows(), rows);
    let levels = spaced(&bytes, &NAMES)
        .setting("horizontal_strategy", json!("explicit"))
        .setting("explicit_horizontal_lines", levels);
    assert_eq!(levels.rows(), rows);
    let parts = Tables::new(&bytes, &["Item"])
        .setting("units", json!("normalized"))
        .setting("vertical_strategy", json!("explicit"))
        .setting("horizontal_strategy", json!("explicit"))
        .setting("explicit_vertical_lines", json!([0, "0.17", 1]))
        .setting(
            "explicit_horizontal_lines",
            json!(["0.111111", "0.132576", "0.157828", "0.183081"]),
        );
    assert_eq!(parts.rows(), said(&[&["A1"], &["B2"]]));
    let beyond = parts
        .setting("units", json!("points"))
        .setting("explicit_vertical_lines", json!([0, 50, 613]))
        .setting("explicit_horizontal_lines", json!([0, 50, 700]));
    code(
        &beyond,
        "INVALID_PDF",
        "page 1: the page is not large enough for the places in explicit_vertical_lines",
    );
}

#[test]
fn lines_can_divide_only_the_rows_or_the_columns() {
    let rows = said(&[
        &["A1", "Hex bolt with washer", "4", "1.00"],
        &["B2", "Tape", "5", "2.00"],
    ]);
    let content = [
        names(100),
        row(120, "A1", "Hex bolt", "4", "1.00"),
        at(110, 134, "with washer"),
        row(156, "B2", "Tape", "5", "2.00"),
    ]
    .concat();
    let levels = |downs: &[f64]| {
        downs
            .iter()
            .map(|down| level(*down, 45.0, 410.0))
            .collect::<String>()
    };
    let between_lines = |lines: &str| {
        let bytes = page(&(content.clone() + lines + &at(50, 300, "Page 1")));
        Tables::new(&bytes, &NAMES).setting("vertical_strategy", json!("text"))
    };
    for downs in [
        &[88.0, 105.0, 140.0, 165.0][..],
        &[105.0, 140.0, 165.0],
        &[140.0, 165.0],
    ] {
        assert_eq!(between_lines(&levels(downs)).rows(), rows, "{downs:?}");
    }
    code(
        &between_lines(&levels(&[105.0])),
        "INVALID_PDF",
        "text below the last one fits the columns",
    );
    code(
        &between_lines(""),
        "INVALID_PDF",
        "no line below the headings",
    );
    // Upright lines only, and a row for each line of text.
    let uprights: String = [45.0, 100.0, 290.0, 340.0, 410.0]
        .iter()
        .map(|x| upright(*x, 85.0, 165.0))
        .collect();
    let bytes = page(&(content.clone() + &uprights));
    let case = Tables::new(&bytes, &NAMES)
        .setting("horizontal_strategy", json!("text"))
        .setting("wrapped_columns", json!(["Description"]));
    assert_eq!(case.rows(), rows);
    // A box around one text is no table.
    let boxed = upright(45.0, 185.0, 205.0) + &upright(200.0, 185.0, 205.0) + &at(50, 200, "Paid");
    let bytes = page(&(content.clone() + &uprights + &boxed));
    let case = Tables::new(&bytes, &NAMES)
        .setting("horizontal_strategy", json!("text"))
        .setting("wrapped_columns", json!(["Description"]));
    assert_eq!(case.rows(), rows);
    // Places for the columns, and lines between the rows.
    let guided = |downs: &[f64]| {
        Tables::new(&page(&(content.clone() + &levels(downs))), &NAMES)
            .setting("vertical_strategy", json!("explicit"))
            .setting("explicit_vertical_lines", json!([45, 100, 290, 340, 410]))
    };
    assert_eq!(guided(&[88.0, 105.0, 140.0, 165.0]).rows(), rows);
    assert_eq!(
        guided(&[105.0, 140.0, 165.0]).rows(),
        rows,
        "the names are above the first line"
    );
    let case = Tables::new(&bytes, &NAMES)
        .setting("horizontal_strategy", json!("explicit"))
        .setting("explicit_horizontal_lines", json!([85, 105, 140, 165]));
    assert_eq!(case.rows(), rows);
}

#[test]
fn settings_are_checked_without_the_file() {
    let wrong = |case: Tables, key: &str| {
        let error = case.error();
        assert_eq!(error.code, "INVALID_BINDING");
        assert!(error.message.contains(key), "{key}: {error:?}");
    };
    let case = || spaced(b"", &["a"]);
    let cases = [
        ("header_row", json!(1)),
        ("snap_tolerance", json!(1)),
        ("wrapped_columns", json!("a")),
        ("wrapped_columns", json!(["a", "a"])),
        ("columns", json!(["a"])),
        ("explicit_vertical_lines", json!([1, 2])),
        ("vertical_strategy", json!("explicit")),
    ];
    for (key, value) in cases {
        wrong(case().setting(key, value), key);
    }
    wrong(
        Tables::new(b"", &["a"]).setting("wrapped_columns", json!(["a"])),
        "wrapped_columns",
    );
    for places in [
        json!([1]),
        json!([2, 1]),
        json!([1, 1]),
        json!([1, 2.5]),
        json!(["x", 3]),
    ] {
        let case = case().setting("vertical_strategy", json!("explicit"));
        wrong(
            case.setting("explicit_vertical_lines", places),
            "explicit_vertical_lines",
        );
    }
    let unnamed = case()
        .setting("columns", json!(["a", "b"]))
        .setting("wrapped_columns", json!(["c"]));
    wrong(unnamed, "c is not one of the columns");
}

#[test]
fn inspect_proposes_the_names() {
    let wide = texts(&[(300, 700, "Page 1 of 1")]);
    let bytes = page(&(invoice() + &wide));
    let found = json!(spaced(&bytes, &[]).inspect(&["page", "table", "row"]));
    let table = &found["tables"][0];
    let names: Vec<_> = table["columns"].as_array().unwrap()[4..]
        .iter()
        .map(|c| c["name"].clone())
        .collect();
    assert_eq!(names, NAMES);
    assert_eq!(
        (&table["rows"], &table["key"]["unique"]),
        (&json!(3), &json!(true))
    );
    assert_eq!(table["columns"][7]["reads_as"][0]["type"], "decimal");
    let codes: Vec<_> = table["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["code"].clone())
        .collect();
    assert_eq!(codes, ["HEADINGS_PROPOSED", "TEXT_BELOW_TABLE"]);
    // Prose is no table.
    let prose: String = (0..20)
        .map(|at| {
            support::at(
                50,
                100 + 14 * at,
                "These are the terms of the sale, and they are long",
            )
        })
        .collect();
    let found = json!(spaced(&page(&prose), &[]).inspect(&[]));
    assert_eq!(found["tables"][0]["notes"][0]["code"], "NO_TABLE");
    // The names of the binding find the table, and what a run refuses is noted.
    let case = spaced(&wrapped([120, 134, 148, 162, 176]), &[]);
    let codes = |case: &Tables| json!(case.inspect(&[]))["tables"][0]["notes"].to_string();
    assert!(codes(&case).contains("ONE_TEXT_IN_ROW"));
    assert!(
        !codes(&case.setting("wrapped_columns", json!(["Description"])))
            .contains("ONE_TEXT_IN_ROW")
    );
}

#[test]
fn hostile_text_stops_at_a_limit() {
    // Names that can be divided in very many ways, and as many lines that could be a table.
    let many: String = (0..150)
        .map(|down| at(20, 20 + 5 * down, &"a ".repeat(40)))
        .collect();
    let mut case = spaced(&page(&many), &["a", "a a", "a a a", "a a a a", "b"]);
    code(&case, "INVALID_PROJECTION", "no line has the names");
    case.policy.limits.pdf_tokens = Some(13_000);
    code(&case, "RESOURCE_LIMIT", "PDF tokens");
    let several: String = (0..150)
        .flat_map(|down| (0..10).map(move |x| at(20 + 60 * x, 20 + 5 * down, "a")))
        .collect();
    let mut case = spaced(&page(&several), &[]);
    case.policy.limits.pdf_tokens = Some(2_000);
    let error = iresiphi::inspect(&case.binding, &[], &case.policy).unwrap_err();
    assert_eq!(error.code, "RESOURCE_LIMIT");
    let guides: Vec<_> = (0..600).collect();
    let mut case = Tables::new(&page(&at(20, 20, "a")), &["a"])
        .setting("vertical_strategy", json!("explicit"))
        .setting("horizontal_strategy", json!("explicit"))
        .setting("explicit_vertical_lines", json!(guides))
        .setting("explicit_horizontal_lines", json!(guides));
    case.policy.limits.pdf_tokens = Some(100_000);
    code(&case, "RESOURCE_LIMIT", "PDF tokens");
}
