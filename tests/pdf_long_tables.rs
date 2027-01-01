//! Tables of a PDF that go on over several pages, read through the public API: joined where the
//! binding says how, with rows and merged cells that a page break cuts, and ended by the texts
//! that the binding names. A page that does not fit is never joined.
#![cfg(feature = "pdf")]
#[path = "support/pdf_tables.rs"]
mod drawn;
#[path = "support/pdf.rs"]
mod support;
use drawn::*;
use iresiphi::model::Row;
use serde_json::{Value as Json, json};
use support::{HELVETICA, at, pages};

const NAMES: [&str; 3] = ["Order", "Item", "Amount"];
const LEFTS: [f64; 4] = [50.0, 150.0, 350.0, 450.0];

/// A table with a line around each cell, of which the first row is at `top`.
fn boxed(top: f64, rows: &[[&str; 3]]) -> String {
    let downs: Vec<f64> = (0..=rows.len()).map(|at| top + 20.0 * at as f64).collect();
    grid(&LEFTS, &downs) + &spaced(top as i32 + 14, rows)
}

/// The same without lines.
fn spaced(first: i32, rows: &[[&str; 3]]) -> String {
    let rows = (0..).zip(rows).map(|(down, row)| {
        let down = first + 20 * down;
        let own = [55, 155, 355].into_iter().zip(row);
        let own = own.filter(|(_, text)| !text.is_empty());
        own.map(|(x, text)| at(x, down, text)).collect::<String>()
    });
    rows.collect()
}

fn file(contents: &[String]) -> Vec<u8> {
    let all: Vec<_> = contents.iter().map(|page| ("", page.as_str())).collect();
    pages(HELVETICA, &all, &[])
}

/// A source that joins tables by this rule, of tables with lines or without.
fn joined(contents: &[String], rule: &str, has_lines: bool) -> Tables {
    let case = Tables::new(&file(contents), &NAMES).setting("continuation", json!(rule));
    match has_lines {
        true => case,
        false => case
            .setting("vertical_strategy", json!("text"))
            .setting("horizontal_strategy", json!("text")),
    }
}

fn table(has_lines: bool, rows: &[[&str; 3]]) -> String {
    match has_lines {
        true => boxed(100.0, rows),
        false => spaced(114, rows),
    }
}

fn code(case: &Tables, wanted: &str, message: &str) {
    let error = case.error();
    assert_eq!(error.code, wanted, "{error:?}");
    assert!(error.message.contains(message), "{error:?}");
}

/// The page, table and row that each record says, and where it is.
fn places(rows: &[Row]) -> Vec<(String, String)> {
    let text = |row: &Row, name: &str| match &row.fields[name] {
        iresiphi::model::Value::Int64 { value } => value.to_string(),
        other => panic!("{other:?}"),
    };
    let place = |row: &Row| {
        let own = ["page", "table", "row"].map(|name| text(row, name));
        (own.join(" "), row.reference.location.clone())
    };
    rows.iter().map(place).collect()
}

fn counts(case: &Tables) -> Json {
    json!(case.observed().unwrap().1.tables.unwrap())
}

const HEAD: [&str; 3] = NAMES;

#[test]
fn parts_with_the_same_names_are_one_table() {
    for has_lines in [true, false] {
        let own = |rows: &[[&str; 3]]| table(has_lines, &[&[HEAD], rows].concat());
        let contents = [
            own(&[["A1", "Bolt", "1.00"], ["A2", "Nut", "2.00"]]),
            own(&[["A3", "Nail", "3.00"]]),
            own(&[["A4", "Tape", "4.00"]]) + &at(50, 700, "Page 3 of 3"),
        ];
        let case = joined(&contents, "repeated_header", has_lines);
        let (rows, _) = case.observed().unwrap();
        let wanted = [
            ("1 1 2", "page:1 table:1 row:2"),
            ("1 1 3", "page:1 table:1 row:3"),
            ("1 1 4", "page:2 table:1 row:2"),
            ("1 1 5", "page:3 table:1 row:2"),
        ];
        let wanted = wanted.map(|(own, place)| (own.to_owned(), place.to_owned()));
        assert_eq!(places(&rows), wanted, "{has_lines}");
        let counts = counts(&case);
        let of = |name: &str| counts[name].clone();
        assert_eq!(
            [
                of("read"),
                of("continued_parts"),
                of("repeated_headers"),
                of("joined_rows")
            ],
            [json!(1), json!(2), json!(2), json!(0)]
        );
        // Without the setting each page has a table of its own, and nothing else is said.
        let apart = case.setting("continuation", json!("none"));
        let (rows, read) = apart.observed().unwrap();
        assert_eq!(places(&rows)[3].0, "3 1 2");
        let read = json!(read.tables.unwrap());
        assert_eq!(read["read"], 3);
        assert!(read.get("continued_parts").is_none(), "{read}");
    }
}

#[test]
fn a_part_without_names_goes_on_at_the_same_places() {
    for has_lines in [true, false] {
        let first = table(
            has_lines,
            &[HEAD, ["A1", "Bolt", "1.00"], ["A2", "Nut", "2.00"]],
        );
        let more = match has_lines {
            true => boxed(60.0, &[["A3", "Nail", "3.00"], ["A4", "Tape", "4.00"]]),
            false => {
                at(50, 30, "Example Pty Ltd, page 2")
                    + &spaced(
                        74,
                        &[["A3", "Nail with a long name", "3.00"], ["A4", "", "4.00"]],
                    )
            }
        };
        let contents = [first, more];
        let case = joined(&contents, "same_columns", has_lines);
        let rows = case.rows();
        assert_eq!(rows.len(), 4, "{has_lines} {rows:?} {}", counts(&case));
        assert_eq!(rows[2][0], "A3");
        assert_eq!(rows[3][2], "4.00");
        let (rows, _) = case.observed().unwrap();
        assert_eq!(
            places(&rows)[2],
            ("1 1 4".into(), "page:2 table:1 row:1".into())
        );
        let counts = counts(&case);
        assert_eq!(counts["continued_parts"], 1);
        assert_eq!(counts["repeated_headers"], 0);
        if !has_lines {
            assert_eq!(counts["lines_above"], 1);
        }
        // Nothing is joined by a rule that does not hold.
        let case = case.setting("continuation", json!("repeated_header"));
        code(&case, "INVALID_PROJECTION", "page 2");
        let case = case.setting("continuation", json!("none"));
        code(&case, "INVALID_PROJECTION", "page 2");
        // Names that are there again are no record.
        let again = table(has_lines, &[HEAD, ["A3", "Nail", "3.00"]]);
        let case = joined(&[contents[0].clone(), again], "same_columns", has_lines);
        assert_eq!(case.rows().len(), 3);
        // And neither are names of which some changed.
        let changed = table(
            has_lines,
            &[["Order", "Item", "Total"], ["A3", "Nail", "3.00"]],
        );
        let case = joined(&[contents[0].clone(), changed], "same_columns", has_lines);
        code(&case, "INVALID_PDF", "some of the names");
    }
}

#[test]
fn columns_at_other_places_are_not_joined() {
    let first = boxed(100.0, &[HEAD, ["A1", "Bolt", "1.00"]]);
    let moved = |by: i32| {
        let rows = &[["A2", "Nut", "2.00"], ["A3", "Nail", "3.00"]];
        format!("q 1 0 0 1 {by} 0 cm {}Q ", boxed(100.0, rows))
    };
    let near = joined(&[first.clone(), moved(3)], "same_columns", true);
    assert_eq!(near.rows().len(), 3);
    let far = joined(&[first.clone(), moved(4)], "same_columns", true);
    code(&far, "INVALID_PROJECTION", "page 2: table 1 is as wide");
    // One with other columns is no part, and what is below it can be.
    let letter = grid(&[50.0, 150.0, 250.0], &[20.0, 40.0])
        + &texts(&[(55, 34, "Date"), (155, 34, "7 May")]);
    let case = joined(
        &[first.clone(), letter.clone() + &moved(0)],
        "same_columns",
        true,
    );
    assert_eq!(case.rows().len(), 3);
    assert_eq!(counts(&case)["passed_over"], 1);
    // A page without a part ends the table.
    let case = joined(&[first.clone(), letter, moved(0)], "same_columns", true);
    code(&case, "INVALID_PROJECTION", "page 3: table 1 is as wide");
    // Pages that are not read are not between them.
    let case = case.setting("pages", json!([1, 3]));
    assert_eq!(case.rows().len(), 3);
}

#[test]
fn a_title_above_the_names_need_not_be_there_again() {
    let title = ["", "Items of the order", ""];
    let first = boxed(100.0, &[title, HEAD, ["A1", "Bolt", "1.00"]]);
    let more = boxed(100.0, &[HEAD, ["A2", "Nut", "2.00"]]);
    for rule in ["repeated_header", "same_columns"] {
        let case = joined(&[first.clone(), more.clone()], rule, true);
        let case = case.setting("header_row", json!(2));
        assert_eq!(
            case.rows(),
            said(&[&["A1", "Bolt", "1.00"], &["A2", "Nut", "2.00"]])
        );
    }
}

#[test]
fn only_the_last_table_of_a_page_goes_on() {
    for has_lines in [true, false] {
        let own = |top: i32, rows: &[[&str; 3]]| match has_lines {
            true => boxed(f64::from(top), rows),
            false => spaced(top + 14, rows),
        };
        let first =
            own(100, &[HEAD, ["A1", "Bolt", "1.00"]]) + &own(300, &[HEAD, ["B1", "Nut", "2.00"]]);
        let second = own(60, &[["B2", "Nail", "3.00"], ["B3", "Tape", "4.00"]])
            + &own(300, &[HEAD, ["C1", "Glue", "5.00"]]);
        let case = joined(&[first, second], "same_columns", has_lines);
        let (rows, _) = case.observed().unwrap();
        let own: Vec<_> = places(&rows).into_iter().map(|(own, _)| own).collect();
        assert_eq!(
            own,
            ["1 1 2", "1 2 2", "1 2 3", "1 2 4", "2 2 2"],
            "{has_lines}"
        );
        // Rows above the names of another table are not lost without the setting either.
        let case = case.setting("continuation", json!("none"));
        code(&case, "INVALID_PROJECTION", "page 2");
    }
}

#[test]
fn a_text_ends_the_table() {
    for has_lines in [true, false] {
        let rows = [
            HEAD,
            ["A1", "Bolt", "1.00"],
            ["Subtotal", "", "1.00"],
            ["GST", "", "0.10"],
        ];
        let page = table(has_lines, &rows);
        let stop = json!({"Order": {"starts_with": "Subtotal"}});
        let case = joined(&[page.clone(), page.clone()], "repeated_header", has_lines)
            .setting("stop_at", stop.clone());
        // Two complete tables with the same names stay apart.
        let (rows, _) = case.observed().unwrap();
        let own: Vec<_> = places(&rows).into_iter().map(|(own, _)| own).collect();
        assert_eq!(own, ["1 1 2", "2 1 2"], "{has_lines}");
        let found = counts(&case);
        assert_eq!(found["stopped"], 2);
        assert_eq!(found["stopped_rows"], 4);
        assert_eq!(found["continued_parts"], 0);
        // It also holds for a table on one page, and for one that never has the text.
        let case = case.setting("continuation", json!("none"));
        assert_eq!(case.rows().len(), 2);
        let case = case.setting("stop_at", json!({"Order": "Sum"}));
        assert_eq!(case.rows().len(), 6);
        // A total by itself below the table ends it too.
        let below = table(has_lines, &[HEAD, ["A1", "Bolt", "1.00"]])
            + &texts(&[(55, 414, "Subtotal"), (355, 414, "1.00")]);
        let case =
            joined(&[below.clone(), below], "repeated_header", has_lines).setting("stop_at", stop);
        assert_eq!(counts(&case)["continued_parts"], 0);
        assert_eq!(counts(&case)["stopped"], 2);
        assert_eq!(case.rows().len(), 2);
    }
    // What the row is otherwise does not matter: here it is one cell across the table.
    let lines = level(140.0, 50.0, 450.0) + &level(160.0, 50.0, 450.0);
    let sides = upright(50.0, 140.0, 160.0) + &upright(450.0, 140.0, 160.0);
    let across = boxed(100.0, &[HEAD, ["A1", "Bolt", "1.00"]]) + &lines + &sides;
    let across = across + &at(55, 154, "Total of all orders of this month 1.00");
    let case = Tables::new(&file(&[across]), &NAMES);
    code(&case, "INVALID_PDF", "one cell goes across");
    let case = case.setting("stop_at", json!({"Order": {"starts_with": "Total"}}));
    assert_eq!(case.rows().len(), 1);
}

#[test]
fn a_repeated_value_goes_on_over_the_page_break() {
    for has_lines in [true, false] {
        // The order is one cell over both pages, and with lines each page has its part.
        let page = |first: bool| {
            let rows: &[[&str; 3]] = match first {
                true => &[HEAD, ["A1", "Bolt", "1.00"]],
                false => &[
                    HEAD,
                    ["", "Nut", "2.00"],
                    ["", "Nail", "3.00"],
                    ["", "Tape", "4.00"],
                ],
            };
            if first || !has_lines {
                return table(has_lines, rows);
            }
            let downs = [100.0, 120.0, 160.0, 180.0];
            let left = downs.iter().map(|down| level(*down, 50.0, 150.0));
            let right = (0..5).map(|at| level(100.0 + 20.0 * f64::from(at), 150.0, 450.0));
            let sides = LEFTS.iter().map(|x| upright(*x, 100.0, 180.0));
            left.chain(right).chain(sides).collect::<String>() + &spaced(114, rows)
        };
        let contents = [page(true), page(false)];
        let case = joined(&contents, "repeated_header", has_lines);
        assert_eq!(
            case.rows()[1][0],
            "-",
            "only for the columns that the binding names"
        );
        let case = case
            .setting("repeated_columns", json!(["Order"]))
            .setting("field_bboxes", json!(true));
        let orders: Vec<_> = case.rows().into_iter().map(|row| row[0].clone()).collect();
        // With lines, an empty cell below the merged one is its own.
        let wanted = match has_lines {
            true => ["A1", "A1", "A1", "-"],
            false => ["A1"; 4],
        };
        assert_eq!(orders, wanted, "{has_lines}");
        let (rows, _) = case.observed().unwrap();
        let place = |row: usize, name: &str| {
            let places = &rows[row].field_locations.as_ref().unwrap()[name];
            places.iter().map(|place| place.page).collect::<Vec<_>>()
        };
        assert_eq!(place(1, "f0"), [1], "where the value stands");
        assert_eq!(place(1, "f1"), [2]);
        // It goes on over a page more, and what is carried forward is no value.
        let forward = table(
            has_lines,
            &[HEAD, ["Forward", "", "9.00"], ["", "Glue", "5.00"]],
        );
        let case = joined(
            &[contents[0].clone(), forward],
            "repeated_header",
            has_lines,
        )
        .setting("repeated_columns", json!(["Order"]))
        .setting("leave_out", json!({"Order": "Forward"}));
        assert_eq!(case.rows()[1], ["A1", "Glue", "5.00"], "{has_lines}");
    }
}

#[test]
fn a_row_can_go_on_over_the_page_break() {
    for has_lines in [true, false] {
        for names in [true, false] {
            let first = table(
                has_lines,
                &[HEAD, ["A1", "Bolt", "1.00"], ["A2", "Long nut", "2.00"]],
            );
            let rows = [HEAD, ["", "with a thread", ""], ["A3", "Nail", "3.00"]];
            let more = match (names, has_lines) {
                (true, _) => table(has_lines, &rows),
                (false, true) => boxed(60.0, &rows[1..]),
                (false, false) => spaced(74, &rows[1..]),
            };
            let rule = if names {
                "repeated_header"
            } else {
                "same_columns"
            };
            let case = joined(&[first, more], rule, has_lines)
                .setting("wrapped_columns", json!(["Item"]))
                .setting("field_bboxes", json!(true));
            let wanted = said(&[
                &["A1", "Bolt", "1.00"],
                &["A2", "Long nut with a thread", "2.00"],
                &["A3", "Nail", "3.00"],
            ]);
            assert_eq!(case.rows(), wanted, "{has_lines} {names}");
            assert_eq!(counts(&case)["joined_rows"], 1);
            let (rows, _) = case.observed().unwrap();
            let pages = |name: &str| {
                let places = &rows[1].field_locations.as_ref().unwrap()[name];
                places.iter().map(|place| place.page).collect::<Vec<_>>()
            };
            assert_eq!(pages("f1"), [1, 2], "the text is on both");
            assert_eq!(pages("f2"), [1]);
            assert_eq!(pages("row"), [1, 2], "the record is on both");
            assert_eq!(rows[1].reference.location, "page:1 table:1 row:3");
            let own: Vec<_> = places(&rows).into_iter().map(|(own, _)| own).collect();
            assert_eq!(own, ["1 1 2", "1 1 3", "1 1 4"]);
            // The other places are only of the records that have them.
            let other = &rows[2].field_locations.as_ref().unwrap()["f1"];
            assert_eq!(other.len(), 1);
            // Without the columns that go on, such a row can be one or not.
            let mut without = case;
            without.binding.settings.remove("wrapped_columns");
            let message = match (names, has_lines) {
                (false, false) => "text just above the first row",
                _ => "only one column has text",
            };
            code(&without, "INVALID_PDF", message);
            let each = without.setting("wrapped_columns", json!([]));
            assert_eq!(each.rows()[2], ["-", "with a thread", "-"]);
        }
    }
}

#[test]
fn what_can_belong_to_two_rows_is_refused() {
    let first = spaced(114, &[HEAD])
        + &texts(&[
            (155, 134, "Long"),
            (55, 146, "A1"),
            (155, 146, "bolt"),
            (355, 146, "1.00"),
            (155, 174, "Long"),
            (55, 186, "A2"),
            (155, 186, "nut"),
            (355, 186, "2.00"),
        ]);
    let second = spaced(114, &[HEAD])
        + &texts(&[
            (155, 134, "Long"),
            (55, 146, "A3"),
            (155, 146, "nail"),
            (355, 146, "3.00"),
        ]);
    let case = joined(&[first, second], "repeated_header", false)
        .setting("wrapped_columns", json!(["Item"]));
    code(
        &case,
        "INVALID_PDF",
        "page 2: table 1 row 2: it is not clear",
    );
    let each = case.setting("continuation", json!("none"));
    assert_eq!(each.rows()[2], ["A3", "Long nail", "3.00"]);
}

#[test]
fn a_page_with_too_few_texts_to_tell_is_not_passed_over() {
    let first = table(
        false,
        &[HEAD, ["A1", "Bolt", "1.00"], ["A2", "Long nut", "2.00"]],
    );
    let read = |page: String| {
        joined(&[first.clone(), page], "same_columns", false)
            .setting("wrapped_columns", json!(["Item"]))
    };
    // The rest of a row by itself, and a row that lacks a text.
    for rows in [["", "with a thread", ""], ["A3", "Nail", ""]] {
        let case = read(spaced(74, &[rows]));
        code(&case, "INVALID_PDF", "page 2: text is where the columns");
    }
    // Text that starts elsewhere, or where the first column does, is any text.
    for page in [
        at(100, 74, "Pay within thirty days of this date"),
        at(55, 74, "Thank you"),
    ] {
        let case = read(page);
        assert_eq!(case.rows().len(), 2);
        assert_eq!(counts(&case)["lines_below"], 1);
    }
}

#[test]
fn a_text_far_below_the_rows_is_not_a_record() {
    let rows = [
        HEAD,
        ["A1", "Bolt", "1.00"],
        ["", "Nut", "2.00"],
        ["", "Nail", "3.00"],
    ];
    let read = |down: i32| {
        let page = table(false, &rows) + &at(355, down, "4.00");
        joined(&[page], "same_columns", false)
            .setting("wrapped_columns", json!(["Item"]))
            .setting("repeated_columns", json!(["Order"]))
    };
    assert_eq!(read(194).rows().len(), 4);
    code(&read(202), "INVALID_PDF", "only one column has text");
}

#[test]
fn many_pages_give_the_same_on_every_thread() {
    for has_lines in [true, false] {
        for count in [8, 9, 17, 70] {
            let numbers: Vec<_> = (0..count).map(|page| format!("A{page}")).collect();
            let contents: Vec<_> = (numbers.iter())
                .map(|own| {
                    table(
                        has_lines,
                        &[HEAD, [own, "Bolt", "1.00"], ["", "Nut", "2.00"]],
                    )
                })
                .collect();
            let case = joined(&contents, "repeated_header", has_lines)
                .setting("repeated_columns", json!(["Order"]));
            let (rows, _) = case.observed().unwrap();
            let own: Vec<_> = places(&rows).into_iter().map(|(own, _)| own).collect();
            let wanted: Vec<_> = (2..2 + 2 * count).map(|row| format!("1 1 {row}")).collect();
            assert_eq!(own, wanted);
        }
    }
    // The first page with something wrong is named, and files are never joined.
    let good = boxed(100.0, &[HEAD, ["A1", "Bolt", "1.00"]]);
    let bad = boxed(100.0, &[HEAD, ["A1", "", ""], ["", "Nut", ""]]);
    let contents: Vec<_> = (0..20)
        .map(|page| if page < 5 { good.clone() } else { bad.clone() })
        .collect();
    let case = joined(&contents, "repeated_header", true);
    code(
        &case,
        "INVALID_PDF",
        "page 6: table 1 row 2: only one column",
    );
    let one = file(&[good.clone()]);
    let case = Tables::files(&[one.clone(), one], &NAMES)
        .setting("continuation", json!("repeated_header"));
    let (rows, read) = case.observed().unwrap();
    assert_eq!(places(&rows)[1].0, "1 1 2");
    assert_eq!(read.tables.unwrap().read, 2);
}

#[test]
fn settings_are_checked_without_the_file() {
    let bytes = file(&[boxed(100.0, &[HEAD, ["A1", "Bolt", "1.00"]])]);
    let case = || Tables::new(&bytes, &NAMES);
    for (key, value, message) in [
        (
            "continuation",
            json!("always"),
            "none, repeated_header, same_columns",
        ),
        (
            "continuation",
            json!(true),
            "none, repeated_header, same_columns",
        ),
        ("stop_at", json!({"Order": ""}), "stop_at needs texts"),
        (
            "stop_at",
            json!({"Order": {"starts_with": ""}}),
            "stop_at of Order",
        ),
        ("stop_at", json!("Total"), "stop_at must map"),
        ("wrapped_columns", json!(["Item"]), "continuation"),
    ] {
        code(&case().setting(key, value), "INVALID_BINDING", message);
    }
    let named = case()
        .setting("columns", json!(NAMES))
        .setting("continuation", json!("repeated_header"));
    code(&named, "INVALID_BINDING", "no names of its own");
    let named = named.setting("continuation", json!("same_columns"));
    assert_eq!(named.rows().len(), 2);
    let lacks = case().setting("stop_at", json!({"Sum": "Total"}));
    code(&lacks, "INVALID_PROJECTION", "does not have Sum");
}

#[test]
fn inspect_shows_the_parts_of_a_table_together() {
    for has_lines in [true, false] {
        let first = table(
            has_lines,
            &[HEAD, ["A1", "Bolt", "1.00"], ["A2", "Long nut", "2.00"]],
        );
        let rows = [
            ["", "with a thread", ""],
            ["A3", "Nail", "3.00"],
            ["Total", "", "6.00"],
        ];
        let more = match has_lines {
            true => boxed(60.0, &rows),
            false => spaced(74, &rows),
        };
        let case = joined(&[first, more], "same_columns", has_lines)
            .setting("wrapped_columns", json!(["Item"]))
            .setting("stop_at", json!({"Order": "Total"}));
        let found = case.inspect(&["page", "table", "row"]);
        assert_eq!(found.tables.len(), 1, "{has_lines} {found:?}");
        assert_eq!(found.tables[0].rows, 3);
        assert_eq!(found.tables[0].drawn.len(), 2);
        // Its records say the same places as those of a run.
        let of = |name: &str| {
            let mut columns = found.tables[0].columns.iter();
            columns.find(|column| column.name == name)
        };
        let distinct = ["page", "table", "row"].map(|name| of(name).unwrap().distinct);
        assert_eq!(json!(distinct), json!([1, 1, 3]));
        assert_eq!(places(&case.observed().unwrap().0)[2].0, "1 1 4");
    }
}
