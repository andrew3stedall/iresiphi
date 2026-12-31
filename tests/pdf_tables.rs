//! Tables of a PDF whose cells are divided by lines, read through the public API: how the lines
//! can be drawn, what the rows and names are, merged cells, and what is refused and not guessed.
#![cfg(feature = "pdf")]
#[path = "support/pdf_tables.rs"]
mod drawn;
#[path = "support/pdf.rs"]
mod support;
use drawn::*;
use iresiphi::validation::{DataChecks, validate_bound};
use serde_json::json;
use support::{HELVETICA, page, pages};

const ALL: [&str; 3] = ["Item", "Qty", "Amount"];

fn expected() -> Vec<Vec<String>> {
    said(&[&["Hex bolt", "4", "1,250.50"], &["Washer", "10", "3.00"]])
}

fn simple() -> Vec<u8> {
    page(&(grid(&XS, &DOWNS) + &content()))
}

#[test]
fn each_row_is_a_record_with_typed_values() {
    let case = Tables::new(&simple(), &[])
        .typed(&[
            ("Item", "string", false),
            ("Qty", "int64", false),
            ("Amount", "decimal", false),
        ])
        .setting("number_format", json!({"thousands": ","}));
    assert_eq!(
        case.rows(),
        said(&[&["Hex bolt", "4", "1250.50"], &["Washer", "10", "3.00"]])
    );
    let (rows, read) = case.observed().unwrap();
    let locations: Vec<_> = rows.iter().map(|row| &*row.reference.location).collect();
    assert_eq!(locations, ["page:1 table:1 row:2", "page:1 table:1 row:3"]);
    let place = |name: &str| support::text(&rows[1], name).to_owned();
    assert_eq!(
        ["file", "page", "table", "row"].map(place),
        ["1", "1", "1", "3"]
    );
    assert_eq!(json!(read.tables), json!({"read": 1, "passed_over": 0}));
    assert_eq!(case.run().status.as_str(), "succeeded");
    let formats = read.formats.unwrap();
    assert_eq!(formats["snap_tolerance"], 3);
    assert_eq!(formats["vertical_strategy"], "lines");
}

#[test]
fn evidence_has_the_box_of_each_cell() {
    let case = Tables::new(&simple(), &ALL);
    let rows = case.read().unwrap();
    let bbox = |field: &str| {
        let found = &rows[0].field_locations.as_ref().unwrap()[field];
        assert_eq!((found.len(), found[0].page), (1, 1));
        found[0].bbox.join(" ")
    };
    assert_eq!(bbox("f0"), "50.00 120.00 150.00 140.00");
    assert_eq!(bbox("f2"), "250.00 120.00 350.00 140.00");
    assert_eq!(bbox("row"), "50.00 120.00 350.00 140.00");
    let normalized = Tables::new(&simple(), &ALL).setting("units", json!("normalized"));
    let rows = normalized.read().unwrap();
    let place = &rows[0].field_locations.as_ref().unwrap()["f0"][0];
    assert_eq!(place.bbox.join(" "), "0.081699 0.151515 0.245098 0.176768");
    let without = Tables::new(&simple(), &ALL).setting("field_bboxes", json!(false));
    assert!(without.read().unwrap()[0].field_locations.is_none());
}

/// The table drawn with thin filled rectangles, whose middle is where the line is.
fn thin(thickness: f64) -> String {
    let half = thickness / 2.0;
    let level = DOWNS
        .iter()
        .map(|down| format!("50 {} 300 {thickness} re f ", 792.0 - down - half));
    let upright = XS
        .iter()
        .map(|x| format!("{} 632 {thickness} 60 re f ", x - half));
    level.chain(upright).collect()
}

#[test]
fn lines_are_found_however_they_are_drawn() {
    let each_cell = |paint: &str| -> String {
        let cells = (0..3).flat_map(|row| (0..3).map(move |column| (row, column)));
        cells
            .map(|(row, column)| {
                format!(
                    "{} {} 100 20 re {paint} ",
                    50 + 100 * column,
                    672 - 20 * row
                )
            })
            .collect()
    };
    let dashes = |from: f64, to: f64| {
        (0..((to - from) / 4.0) as usize).map(move |at| from + at as f64 * 4.0)
    };
    let dashed: String = DOWNS
        .iter()
        .flat_map(|down| dashes(50.0, 350.0).map(|x| level(*down, x, x + 2.0)))
        .chain(
            XS.iter()
                .flat_map(|x| dashes(100.0, 160.0).map(|down| upright(*x, down, down + 2.0))),
        )
        .collect();
    let whole = grid(&XS, &DOWNS);
    let drawings = [
        ("thin rectangles", thin(0.5)),
        ("thicker rectangles", thin(2.5)),
        ("a rectangle for each cell", each_cell("S")),
        ("rectangles in one path", each_cell("") + "S "),
        ("dashes", dashed),
        ("a dash pattern", format!("[3 2] 0 d {whole}[] 0 d ")),
        ("white lines", format!("1 1 1 RG {whole}")),
        ("thick lines", format!("5 w {whole}1 w ")),
        (
            "lines drawn twice, close beside each other",
            format!("{whole}1 0 0 1 1 1 cm {whole}1 0 0 1 -1 -1 cm "),
        ),
        (
            "a scale",
            format!(
                "q 2 0 0 2 0 0 cm {} Q ",
                grid(&XS.map(|x| x / 2.0), &DOWNS.map(|down| 396.0 + down / 2.0))
            ),
        ),
        (
            "a clip around it",
            format!("q 40 620 320 80 re W n {whole} Q "),
        ),
        (
            "lines on the edges of clips",
            format!("q 50 632 300 60 re W n {whole} Q "),
        ),
    ];
    for (name, lines) in drawings {
        for strategy in ["lines", "lines_strict"] {
            let case = Tables::new(&page(&(lines.clone() + &content())), &ALL)
                .setting("vertical_strategy", json!(strategy))
                .setting("horizontal_strategy", json!(strategy));
            assert_eq!(case.rows(), expected(), "{name} with {strategy}");
        }
    }
}

#[test]
fn lines_in_a_form_and_on_turned_pages_are_found() {
    let form = support::stream(
        "/Type/XObject/Subtype/Form/BBox[0 0 612 792]",
        &grid(&XS, &DOWNS),
    );
    let content = "/X Do ".to_owned() + &content();
    let bytes = pages(HELVETICA, &[("", &content)], &[form]);
    assert_eq!(Tables::new(&bytes, &ALL).rows(), expected());
    // The same table as it is seen on a page that is turned, larger and cut.
    let drawn = grid(&XS, &DOWNS) + &drawn::content();
    for (rotation, matrix) in [
        (0, "1 0 0 1 0 0"),
        (90, "0 1 -1 0 792 0"),
        (180, "-1 0 0 -1 612 792"),
        (270, "0 -1 1 0 0 612"),
    ] {
        let side = if rotation % 180 == 0 {
            "0 0 612 792"
        } else {
            "0 0 792 612"
        };
        let content = format!("q {matrix} cm {drawn} Q");
        let entries = format!("/Rotate {rotation}/MediaBox[{side}]/UserUnit 2");
        let case = Tables::new(&pages(HELVETICA, &[(&entries, &content)], &[]), &ALL);
        let rows = case.read().unwrap();
        let place = &rows[0].field_locations.as_ref().unwrap()["f0"][0];
        assert_eq!(
            place.bbox.join(" "),
            "100.00 240.00 300.00 280.00",
            "{rotation}"
        );
        assert_eq!(case.rows(), expected(), "{rotation}");
    }
}

#[test]
fn sides_of_filled_areas_are_lines_unless_strict() {
    // Each cell has a color, and there are no lines. The page has a background too.
    let cells = (0..3).flat_map(|row| (0..3).map(move |column| (row, column)));
    let shades: String = cells
        .map(|(row, column)| {
            format!(
                "0.9 0.{column} 0.{row} rg {} {} 100 20 re f ",
                50 + 100 * column,
                672 - 20 * row
            )
        })
        .collect();
    let bytes = page(&format!("0.8 g 0 0 612 792 re f {shades}0 g {}", content()));
    assert_eq!(Tables::new(&bytes, &ALL).rows(), expected());
    let strict = |axis: &str| Tables::new(&bytes, &ALL).setting(axis, json!("lines_strict"));
    for axis in ["vertical_strategy", "horizontal_strategy"] {
        let error = strict(axis).error();
        assert_eq!(error.code, "INVALID_PDF");
        assert!(
            error.message.contains("there is no table with drawn lines"),
            "{error:?}"
        );
    }
    // A shade that does not fit the cells makes rows of its own, which strict lines do not have.
    let shade = "0.9 g 50 678 300 10 re f 0 g ";
    let bytes = page(&(shade.to_owned() + &grid(&XS, &DOWNS) + &content()));
    let strict = Tables::new(&bytes, &ALL)
        .setting("vertical_strategy", json!("lines_strict"))
        .setting("horizontal_strategy", json!("lines_strict"));
    assert_eq!(strict.rows(), expected());
}

#[test]
fn what_is_not_to_be_seen_is_no_line() {
    let hidden = [
        ("clipped", "q 400 0 10 10 re W n "),
        ("transparent", "q /G gs "),
        ("beside the page", "q 1 0 0 1 700 0 cm "),
    ];
    let whole = grid(&XS, &DOWNS);
    for (name, before) in hidden {
        let extra = format!("{before}{} Q ", level(130.0, 50.0, 350.0));
        let content = whole.clone() + &extra + &content();
        let entries = "/Resources<</Font<</F1<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>/ExtGState<</G<</CA 0/ca 0>>>>>>";
        let bytes = pages(HELVETICA, &[(entries, &content)], &[]);
        assert_eq!(Tables::new(&bytes, &ALL).rows(), expected(), "{name}");
    }
}

#[test]
fn a_table_without_outer_lines_is_closed() {
    let levels: String = DOWNS.iter().map(|down| level(*down, 50.0, 350.0)).collect();
    let uprights: String = XS[1..3].iter().map(|x| upright(*x, 100.0, 160.0)).collect();
    let open = page(&(levels.clone() + &uprights + &content()));
    assert_eq!(Tables::new(&open, &ALL).rows(), expected());
    // No line above and below either.
    let inner: String = DOWNS[1..3]
        .iter()
        .map(|down| level(*down, 50.0, 350.0))
        .collect();
    let open = page(&(inner + &uprights + &content()));
    assert_eq!(Tables::new(&open, &ALL).rows(), expected());
    let error = Tables::new(&page(&(levels + &content())), &ALL).error();
    assert_eq!(error.code, "INVALID_PDF");
}

#[test]
fn a_last_row_with_text_beside_one_line_is_not_lost() {
    // Two cells of the last row are merged, so only one line reaches its end.
    let levels: String = DOWNS[1..3]
        .iter()
        .map(|down| level(*down, 50.0, 350.0))
        .collect();
    let uprights = upright(150.0, 100.0, 140.0) + &upright(250.0, 100.0, 160.0);
    let case = Tables::new(&page(&(levels.clone() + &uprights + &content())), &ALL);
    assert_eq!(case.rows()[1], ["Washer 10", "-", "3.00"]);
    // A line that goes on where nothing is written makes no row.
    let uprights = upright(150.0, 100.0, 160.0) + &upright(250.0, 100.0, 200.0);
    let whole = levels + &level(100.0, 50.0, 350.0) + &level(160.0, 50.0, 350.0) + &uprights;
    let case = Tables::new(&page(&(whole + &content())), &ALL);
    assert_eq!(case.rows(), expected());
}

#[test]
fn each_tolerance_counts_up_to_what_it_says() {
    let case = |lines: String| Tables::new(&page(&(lines + &content())), &ALL);
    let levels =
        |from: f64| -> String { DOWNS.iter().map(|down| level(*down, from, 350.0)).collect() };
    let uprights: String = XS.iter().map(|x| upright(*x, 100.0, 160.0)).collect();
    // Level lines that start after the first upright one.
    let short = |by: f64| levels(50.0 + by) + &uprights;
    assert_eq!(case(short(3.0)).rows(), expected());
    assert_eq!(
        case(short(4.0))
            .setting("intersection_tolerance", json!(4))
            .rows(),
        expected()
    );
    let first = |case: Tables| case.read().map(|_| case.rows()[0][0].clone());
    // The first line is then not one of the table, which is closed where its lines start.
    let rows = case(short(4.0)).read().unwrap();
    let place = &rows[0].field_locations.as_ref().unwrap()["f0"][0];
    assert_eq!(place.bbox.join(" "), "54.00 120.00 150.00 140.00");
    // A gap in an upright line.
    let gap = |by: f64| {
        let others: String = [50.0, 250.0, 350.0]
            .map(|x| upright(x, 100.0, 160.0))
            .concat();
        levels(50.0) + &others + &upright(150.0, 100.0, 130.0) + &upright(150.0, 130.0 + by, 160.0)
    };
    assert_eq!(case(gap(3.0)).rows(), expected());
    assert_eq!(
        case(gap(7.0))
            .setting("join_tolerance", json!("7.0"))
            .rows(),
        expected()
    );
    assert_ne!(first(case(gap(7.0))).ok().as_deref(), Some("Hex bolt"));
    // Double lines.
    let double = |by: f64| grid(&XS, &DOWNS) + &level(120.0 + by, 50.0, 350.0);
    assert_eq!(case(double(3.0)).rows(), expected());
    assert_eq!(
        case(double(4.0)).rows().len(),
        3,
        "a row without text between them"
    );
    assert_eq!(
        case(double(4.0)).setting("snap_tolerance", json!(4)).rows(),
        expected()
    );
    // A short line at the side.
    let stub = grid(&XS, &DOWNS) + &level(130.0, 50.0, 58.0);
    assert_eq!(case(stub.clone()).rows(), expected());
    assert_eq!(
        case(stub).setting("edge_min_length", json!(9)).rows(),
        expected()
    );
}

#[test]
fn merged_headings_and_cells_follow_the_rules() {
    let columns = ["Order", "Price / Unit", "Price / Total"];
    let case = || Tables::new(&merged(), &columns).setting("header_rows", json!(2));
    let once = said(&[
        &["A1", "2.00", "10.00"],
        &["-", "1.00", "5.00"],
        &["Subtotal A1", "-", "15.00"],
    ]);
    assert_eq!(case().rows(), once);
    let without = case()
        .setting("repeated_columns", json!(["Order"]))
        .setting("leave_out", json!({"Order": {"starts_with": "Subtotal"}}));
    assert_eq!(
        without.rows(),
        said(&[&["A1", "2.00", "10.00"], &["A1", "1.00", "5.00"]])
    );
    let (rows, read) = without.observed().unwrap();
    assert_eq!(read.left_out, Some(1));
    let place = |row: usize| {
        rows[row].field_locations.as_ref().unwrap()["f0"][0]
            .bbox
            .join(" ")
    };
    assert_eq!([place(0), place(1)], ["50.00 140.00 150.00 180.00"; 2]);
    // A row is left out by what its merged cell says also where that is not first.
    let all = case()
        .setting("repeated_columns", json!(["Order"]))
        .setting("leave_out", json!({"Order": "A1"}));
    assert_eq!(all.rows(), said(&[&["Subtotal A1", "-", "15.00"]]));
    // A missing value of a field that needs one is said, and not filled in.
    let needed = case().typed(&[("Order", "string", false)]);
    assert_eq!(needed.error().code, "NULL_REQUIRED");
}

#[test]
fn a_merged_cell_on_striped_rows_is_whole() {
    let stripe = |down: i32| format!("0.9 g 50 {} 300 20 re f 0 g ", 792 - down - 20);
    let bytes = page(&(stripe(140) + &stripe(180) + &merged_content()));
    let case = Tables::new(&bytes, &["Order", "Price / Total"])
        .setting("header_rows", json!(2))
        .setting("repeated_columns", json!(["Order"]));
    let rows = said(&[&["A1", "10.00"], &["A1", "5.00"], &["Subtotal A1", "15.00"]]);
    assert_eq!(case.rows(), rows);
    // Only stripes divide these rows, also where a part of one has a line above a total.
    let uprights: String = XS.iter().map(|x| upright(*x, 100.0, 160.0)).collect();
    let above_total = level(140.0, 250.0, 350.0);
    let bytes = page(&(stripe(100) + &stripe(140) + &uprights + &above_total + &content()));
    assert_eq!(Tables::new(&bytes, &ALL).rows(), expected());
}

#[test]
fn a_heading_that_goes_below_the_names_is_refused() {
    let case = Tables::new(&merged(), &["Order"]);
    let error = case.error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error
            .message
            .contains("page 1: table 1: a heading covers more rows"),
        "{error:?}"
    );
    let error = Tables::new(&merged(), &["Price / Unit"]).error();
    assert_eq!(error.code, "INVALID_PROJECTION");
    assert!(error.remediation.unwrap().contains("header_rows"));
}

#[test]
fn columns_can_be_named_by_position() {
    let bytes = page(&(grid(&XS, &[120.0, 140.0, 160.0]) + &content()));
    let named = |names| Tables::new(&bytes, &["what", "cost"]).setting("columns", names);
    let rows = said(&[&["Hex bolt", "1,250.50"], &["Washer", "3.00"]]);
    assert_eq!(named(json!(["what", null, "cost"])).rows(), rows);
    assert_eq!(
        named(json!(["what", null, "cost"])).read().unwrap()[0]
            .reference
            .location,
        "page:1 table:1 row:1"
    );
    let error = named(json!(["what", "cost"])).error();
    assert_eq!(error.code, "INVALID_PROJECTION");
    assert!(error.message.contains("no table is as wide"), "{error:?}");
}

#[test]
fn names_can_be_below_a_title() {
    let downs = [80.0, 100.0, 120.0, 140.0, 160.0];
    let lines: String = downs.map(|down| level(down, 50.0, 350.0)).concat()
        + &upright(50.0, 80.0, 160.0)
        + &upright(350.0, 80.0, 160.0)
        + &upright(150.0, 100.0, 160.0)
        + &upright(250.0, 100.0, 160.0);
    let bytes = page(&(lines + &content() + &texts(&[(55, 94, "Price list 7")])));
    assert_eq!(
        Tables::new(&bytes, &ALL)
            .setting("header_row", json!(2))
            .rows(),
        expected()
    );
    let error = Tables::new(&bytes, &ALL).error();
    assert_eq!(error.code, "INVALID_PROJECTION");
    assert!(!format!("{error:?}").contains("Price list"), "{error:?}");
}

#[test]
fn names_that_are_not_clear_are_refused() {
    let twice = content().replace("(Qty)", "(Item)");
    let bytes = page(&(grid(&XS, &DOWNS) + &twice));
    let error = Tables::new(&bytes, &["Item"]).error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error.message.contains("several columns named Item"),
        "{error:?}"
    );
    // What nothing reads may have any name.
    assert_eq!(Tables::new(&bytes, &["Amount"]).rows().len(), 2);
    let own = content().replace("(Qty)", "(page)");
    let bytes = page(&(grid(&XS, &DOWNS) + &own));
    let error = Tables::new(&bytes, &["Item"]).error();
    assert_eq!(error.code, "INVALID_PROJECTION");
    assert!(
        error.message.contains("both a column of the table"),
        "{error:?}"
    );
    let renamed =
        Tables::new(&bytes, &["Item", "sheet"]).setting("columns", json!(["Item", "sheet", null]));
    assert_eq!(renamed.rows().len(), 3);
    let missing = Tables::new(&simple(), &["Item", "Price"]).error();
    assert_eq!(missing.code, "INVALID_PROJECTION");
    assert!(
        missing.message.contains("the closest does not have Price"),
        "{missing:?}"
    );
}

#[test]
fn a_row_of_one_cell_is_refused_unless_it_is_left_out() {
    let lines = grid(&XS, &DOWNS)
        + &level(180.0, 50.0, 350.0)
        + &upright(50.0, 160.0, 180.0)
        + &upright(350.0, 160.0, 180.0);
    let bytes = page(&(lines + &content() + &texts(&[(200, 174, "Thank you")])));
    let error = Tables::new(&bytes, &ALL).error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error
            .message
            .contains("page 1: table 1 row 4: one cell goes across"),
        "{error:?}"
    );
    let left_out = Tables::new(&bytes, &ALL).setting("leave_out", json!({"Item": "Thank you"}));
    assert_eq!(left_out.rows(), expected());
}

#[test]
fn text_that_is_in_no_clear_cell_is_refused() {
    let whole = grid(&XS, &DOWNS);
    // It goes over the line between two columns.
    let over = content().replace("(Hex bolt)", "(Hexagonbolt-with-flange)");
    let bytes = page(&(whole.clone() + &over));
    let error = Tables::new(&bytes, &ALL).error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error
            .message
            .contains("table 1 row 2: text goes over the line"),
        "{error:?}"
    );
    assert!(!format!("{error:?}").contains("Hexagon"));
    assert_eq!(Tables::new(&bytes, &["Amount"]).rows().len(), 2);
    // Two numbers so close to each other that they look like one word.
    let close = content()
        .replace("155 638 Td (10)", "237 638 Td (10)")
        .replace("255 638 Td (3.00)", "250.5 638 Td (3.00)");
    assert_eq!(
        Tables::new(&page(&(whole.clone() + &close)), &ALL)
            .error()
            .code,
        "INVALID_PDF"
    );
    // The line between two rows is missing for one cell, and the one beside it goes on below.
    let lines = [
        level(100.0, 50.0, 350.0),
        level(120.0, 50.0, 350.0),
        level(140.0, 50.0, 250.0),
        level(160.0, 50.0, 350.0),
        upright(50.0, 100.0, 160.0),
        upright(150.0, 100.0, 160.0),
        upright(250.0, 100.0, 140.0),
        upright(350.0, 100.0, 160.0),
    ]
    .concat();
    let error = Tables::new(&page(&(lines + &content())), &ALL).error();
    assert!(error.message.contains("text is in no cell"), "{error:?}");
}

#[test]
fn text_in_a_cell_is_joined_with_spaces() {
    let downs = [100.0, 120.0, 160.0];
    let texts = texts(&[
        (55, 114, "Item"),
        (155, 114, "Unit"),
        (155, 118, ""),
        (255, 114, "Amount"),
        (55, 134, "Hex bolt"),
        (55, 150, "with washer"),
        (155, 142, "box"),
        (255, 142, "4.00"),
    ]);
    let bytes = page(&(grid(&XS, &downs) + &texts));
    assert_eq!(
        Tables::new(&bytes, &["Item", "Unit", "Amount"]).rows(),
        said(&[&["Hex bolt with washer", "box", "4.00"]])
    );
    let limited = |bytes_of: usize| {
        let mut case = Tables::new(&bytes, &["Item"]);
        case.policy.limits.field_bytes = bytes_of;
        case.read()
    };
    assert!(limited(20).is_ok());
    assert_eq!(limited(19).unwrap_err().code, "RESOURCE_LIMIT");
}

/// Totals in a box under the last two columns, with a remark beside it.
#[test]
fn totals_below_a_table_are_rows_of_it() {
    let below = level(180.0, 150.0, 350.0)
        + &[150.0, 250.0, 350.0]
            .map(|x| upright(x, 160.0, 180.0))
            .concat();
    let total = texts(&[(155, 174, "Total"), (255, 174, "1,253.50")]);
    let content = grid(&XS, &DOWNS) + &below + &content() + &total;
    let case = Tables::new(&page(&content), &ALL);
    assert_eq!(case.rows()[2], ["-", "Total", "1,253.50"]);
    let remark = content + &texts(&[(55, 174, "Pay soon")]);
    let error = Tables::new(&page(&remark), &ALL).error();
    assert!(
        error.message.contains("row 4: text is in no cell"),
        "{error:?}"
    );
    let left_out = Tables::new(&page(&remark), &ALL).setting("leave_out", json!({"Qty": "Total"}));
    assert_eq!(left_out.rows(), expected());
}

fn moved(by: f64, content: &str) -> String {
    format!("q 1 0 0 1 0 {} cm {content} Q ", -by)
}

#[test]
fn every_table_with_the_columns_is_read_and_others_are_counted() {
    let table = grid(&XS, &DOWNS) + &content();
    let small = grid(&[400.0, 450.0, 500.0], &[100.0, 120.0, 140.0])
        + &texts(&[(405, 114, "No"), (405, 134, "7")]);
    let first = small.clone() + &table + &moved(200.0, &table);
    let bytes = pages(HELVETICA, &[("", &first), ("", ""), ("", &table)], &[]);
    let case = Tables::new(&bytes, &ALL);
    let (rows, read) = case.observed().unwrap();
    let locations: Vec<_> = rows.iter().map(|row| &*row.reference.location).collect();
    assert_eq!(
        locations,
        [
            "page:1 table:1 row:2",
            "page:1 table:1 row:3",
            "page:1 table:3 row:2",
            "page:1 table:3 row:3",
            "page:3 table:1 row:2",
            "page:3 table:1 row:3",
        ]
    );
    assert_eq!(json!(read.tables), json!({"read": 3, "passed_over": 1}));
    // Of the same width and without the names, it can be the rest of the one before.
    let rest = grid(&XS, &[120.0, 140.0, 160.0]) + &content();
    let bytes = pages(HELVETICA, &[("", &table), ("", &rest)], &[]);
    let error = Tables::new(&bytes, &ALL).error();
    assert_eq!(error.code, "INVALID_PROJECTION");
    assert!(
        error
            .message
            .contains("page 2: table 1 is as wide as one that is read"),
        "{error:?}"
    );
    assert_eq!(
        Tables::new(&bytes, &ALL)
            .setting("pages", json!([1]))
            .rows(),
        expected()
    );
    let third =
        Tables::new(&pages(HELVETICA, &[("", &first)], &[]), &ALL).setting("table_index", json!(3));
    assert_eq!(third.rows(), expected());
    let fourth =
        Tables::new(&pages(HELVETICA, &[("", &first)], &[]), &ALL).setting("table_index", json!(4));
    assert!(
        fourth
            .error()
            .message
            .contains("page 1: there is no table 4, as the page has 3")
    );
}

#[test]
fn a_table_in_a_cell_of_another_is_one_of_its_own() {
    let outer = grid(&[20.0, 400.0, 500.0], &[60.0, 200.0, 220.0]);
    let bytes = page(&(outer + &grid(&XS, &DOWNS) + &content()));
    let (rows, read) = Tables::new(&bytes, &ALL).observed().unwrap();
    assert_eq!(rows[0].reference.location, "page:1 table:2 row:2");
    assert_eq!(read.tables.unwrap().passed_over, 1);
}

#[test]
fn pages_and_boxes_limit_what_is_read() {
    let table = grid(&XS, &DOWNS) + &content();
    let note = texts(&[(360, 134, "beside")])
        + &level(140.0, 350.0, 500.0)
        + &level(120.0, 350.0, 500.0)
        + &upright(500.0, 120.0, 140.0);
    let with_note = table.clone() + &note;
    let bytes = pages(
        HELVETICA,
        &[("", &with_note), ("", &table), ("", &table)],
        &[],
    );
    let case = || Tables::new(&bytes, &ALL);
    assert_eq!(case().setting("pages", json!(["2-"])).rows().len(), 4);
    assert_eq!(case().setting("pages", json!([2, "3-3"])).rows().len(), 4);
    let error = case().setting("pages", json!([4])).error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(
        error.message.contains("names page 4, and the file has 3"),
        "{error:?}"
    );
    let first = || case().setting("pages", json!([1]));
    assert_eq!(first().rows().len(), 2, "the names and rows are as before");
    for (key, area) in [
        ("crop", json!([40, 90, 350, 170])),
        ("within_bbox", json!([50, 100, 350, "160.0"])),
        ("outside_bbox", json!([350, 0, 612, 792])),
    ] {
        let within = if key == "within_bbox" {
            "the long lines are not within"
        } else {
            ""
        };
        let read = first().setting(key, area).read();
        match within {
            "" => assert_eq!(read.unwrap().len(), 2, "{key}"),
            _ => drop(read),
        }
    }
    let normalized = Tables::new(&page(&table), &ALL)
        .setting("units", json!("normalized"))
        .setting("crop", json!([0, 0, 1, "0.5"]));
    assert_eq!(normalized.rows(), expected());
    let below = Tables::new(&page(&table), &ALL).setting("crop", json!([0, 300, 612, 792]));
    assert_eq!(below.error().code, "INVALID_PDF");
}

#[test]
fn settings_are_checked_without_the_file() {
    let wrong = [
        ("vertical_strategy", json!("words")),
        ("snap_tolerance", json!(2.5)),
        ("join_tolerance", json!("-1")),
        ("join_tolerance", json!(101)),
        ("edge_min_length", json!("1.2345678")),
        ("pages", json!([])),
        ("pages", json!([2, 1])),
        ("pages", json!(["2-4", 4])),
        ("pages", json!(["3-", 5])),
        ("pages", json!([0])),
        ("crop", json!([0, 0, 10])),
        ("crop", json!([10, 0, 10, 10])),
        ("within_bbox", json!([0, 0, 10.5, 10])),
        ("table_index", json!(0)),
        ("header_row", json!("1")),
        ("columns", json!([null])),
        ("columns", json!(["a", "a"])),
        ("columns", json!(["a", " "])),
        ("repeated_columns", json!("Item")),
        ("leave_out", json!(["Item"])),
        ("table", json!({})),
    ];
    let checked = |case: &Tables| {
        validate_bound(
            &case.recipe(),
            &case.bindings(),
            &case.policy,
            DataChecks::None,
        )
    };
    for (key, value) in wrong {
        let case = Tables::new(b"", &ALL).setting(key, value.clone());
        assert_eq!(case.error().code, "INVALID_BINDING", "{key} {value}");
        assert!(!checked(&case).valid, "{key} {value}");
    }
    let both = Tables::new(b"", &["a"])
        .setting("columns", json!(["a"]))
        .setting("header_rows", json!(2));
    assert_eq!(both.error().code, "INVALID_BINDING");
    let words = Tables::new(b"", &["text"])
        .setting("mode", json!("words"))
        .setting("crop", json!([0, 0, 1, 1]));
    assert!(words.error().message.contains("only for mode"));
    let format = Tables::new(b"", &ALL).setting("date_format", json!("no"));
    assert_eq!(format.error().code, "INVALID_BINDING");
    assert!(!checked(&format).valid);
    let unnamed = Tables::new(b"", &["b"]).setting("columns", json!(["a"]));
    assert!(!checked(&unnamed).valid);
    assert!(checked(&Tables::new(b"", &ALL)).valid);
}

#[test]
fn several_files_are_one_source() {
    let table = page(&(grid(&XS, &DOWNS) + &content()));
    let (rows, read) = Tables::files(&[table.clone(), table.clone()], &ALL)
        .observed()
        .unwrap();
    assert_eq!(rows[2].reference.location, "file:2 page:1 table:1 row:2");
    assert_eq!(read.tables.unwrap().read, 2);
    let error = Tables::files(&[table, page("")], &ALL).error();
    assert!(
        error.message.starts_with("file 2 of 2: there is no table"),
        "{error:?}"
    );
}

#[test]
fn inspect_says_which_tables_there_are() {
    let table = grid(&XS, &DOWNS) + &content();
    let small = grid(&[400.0, 450.0, 500.0], &[100.0, 120.0, 140.0])
        + &texts(&[(405, 114, "No"), (405, 134, "7")]);
    let bytes = pages(HELVETICA, &[("", &table), ("", &(small + &table))], &[]);
    let found = Tables::new(&bytes, &[]).inspect(&["page", "table", "row"]);
    let found = json!(found);
    assert_eq!(found["pages"]["count"], 2);
    let first = &found["tables"][0];
    assert_eq!(first["rows"], 4);
    assert_eq!(
        first["drawn"][1],
        json!({"file": 1, "page": 2, "table": 1, "rows": 3, "columns": 3,
        "bbox": ["50.00", "100.00", "350.00", "160.00"]})
    );
    let names: Vec<_> = first["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].clone())
        .collect();
    assert_eq!(
        names,
        ["file", "page", "table", "row", "Item", "Qty", "Amount"]
    );
    assert_eq!(first["columns"][6]["reads_as"][0]["type"], "decimal");
    assert_eq!(
        first["columns"][6]["reads_as"][0]["number_format"]["thousands"],
        ","
    );
    assert_eq!(first["key"]["unique"], true);
    assert_eq!(found["tables"][1]["drawn"][0]["table"], 2);
    let case = Tables::new(&bytes, &[]);
    let layout = iresiphi::inspect_with_layout(
        &case.binding,
        &[],
        &case.policy,
        &std::sync::atomic::AtomicBool::new(false),
        true,
    )
    .unwrap()
    .layout
    .unwrap();
    let boxes = json!(layout.pages[0].boxes);
    let boxes = boxes.as_array().unwrap();
    assert_eq!(boxes.iter().filter(|own| own["kind"] == "cell").count(), 9);
    let columns: Vec<_> = boxes.iter().filter(|own| own["kind"] == "column").collect();
    assert_eq!(columns.len(), 3);
    assert_eq!(columns[0]["name"], "Item");
    assert_eq!(columns[0]["table"], 1);
    assert_eq!(columns[0]["column"], 1);
    assert_eq!(columns[2]["name"], "Amount");
    assert_eq!(columns[2]["column"], 3);
    let first_cell = boxes.iter().find(|own| own["kind"] == "cell").unwrap();
    assert_eq!(first_cell["table"], 1);
    assert_eq!(first_cell["column"], 1);
    assert_eq!(first_cell["row"], 1);
    assert_eq!(first_cell["name"], "Item");
    // Without diagnostic_values, cell text is not exposed.
    assert!(first_cell.get("text").is_none());
    let mut with_values = case.policy.clone();
    with_values.diagnostic_values = true;
    let layout_values = iresiphi::inspect_with_layout(
        &case.binding,
        &[],
        &with_values,
        &std::sync::atomic::AtomicBool::new(false),
        true,
    )
    .unwrap()
    .layout
    .unwrap();
    let value_boxes = json!(layout_values.pages[0].boxes);
    let value_cell = value_boxes
        .as_array()
        .unwrap()
        .iter()
        .find(|own| own["kind"] == "cell" && own["row"] == 2 && own["column"] == 1)
        .unwrap();
    assert_eq!(value_cell["text"], "Hex bolt");
    assert!(
        boxes
            .iter()
            .any(|own| own["kind"] == "table" && own["bbox"] == first["drawn"][0]["bbox"])
    );

    let notes = |case: Tables| -> Vec<String> {
        let found = json!(case.inspect(&[]));
        let notes = found["tables"][0]["notes"].as_array().unwrap().clone();
        notes
            .iter()
            .map(|note| note["code"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(notes(Tables::new(&page(&content()), &[])), ["NO_TABLE"]);
    assert_eq!(
        notes(Tables::new(&merged(), &[])),
        [
            "DUPLICATE_HEADER",
            "HEADER_ROWS",
            "MERGED_CELLS",
            "POSSIBLE_TOTAL"
        ]
    );
    assert!(
        notes(Tables::new(&merged(), &[]).setting("header_rows", json!(2)))
            .contains(&"MERGED_CELLS".into())
    );
}

#[test]
fn hostile_drawings_stop_at_a_limit() {
    // Boxes that touch at their corners have few lines and very many places between them.
    let stairs: String = (0..150)
        .map(|at| format!("{} {} 4 4 re S ", at * 4, at * 4))
        .collect();
    let mut case = Tables::new(&page(&stairs), &ALL);
    case.policy.limits.pdf_tokens = Some(20_000);
    assert_eq!(case.error().code, "RESOURCE_LIMIT");
    // As many crossings as two times so many lines can have.
    let mesh: String = (0..150)
        .map(|at| level(5.0 * at as f64, 0.0, 600.0) + &upright(4.0 * at as f64, 0.0, 700.0))
        .collect();
    let mut case = Tables::new(&page(&mesh), &ALL);
    case.policy.limits.pdf_tokens = Some(20_000);
    let error = case.error();
    assert_eq!(error.code, "RESOURCE_LIMIT");
    assert!(error.message.contains("PDF tokens"), "{error:?}");
    let many = "0 0 9 9 re S ".repeat(20_000);
    let mut case = Tables::new(&page(&many), &ALL);
    case.policy.limits.pdf_stream_bytes = Some(1 << 20);
    assert_eq!(case.error().code, "RESOURCE_LIMIT");
}

#[test]
fn too_many_records_are_what_is_said() {
    let mut case = Tables::new(&simple(), &ALL);
    case.policy.limits.anchor_rows = 1;
    let error = case.error();
    assert_eq!(
        (
            error.code.as_str(),
            error.message.contains("source row count")
        ),
        ("RESOURCE_LIMIT", true),
        "{error:?}"
    );
}
