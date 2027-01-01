//! Places of words on pages that are rotated, cropped, moved or scaled, read through the
//! public API: pages that look the same give the same, in points and as parts of the page.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::draw;
use iresiphi::model::*;
use iresiphi::validation::explain_bound;
use serde_json::{Value as Json, json};
use support::*;

/// How the content of a page becomes what a person sees.
struct Look {
    /// What the page says of it, for a visible page of 612 by 792 points.
    entries: &'static str,
    /// Where the top left of the visible page is in the coordinates of the content.
    corner: [f64; 2],
    /// Which way they go for each point to the right, and for each point up.
    right: [f64; 2],
    up: [f64; 2],
}

const PLAIN: Look = look("", [0.0, 792.0], [1.0, 0.0], [0.0, 1.0]);

const fn look(entries: &'static str, corner: [f64; 2], right: [f64; 2], up: [f64; 2]) -> Look {
    Look {
        entries,
        corner,
        right,
        up,
    }
}

/// Other ways to make the same visible page.
fn looks() -> [Look; 11] {
    let quarter = ([0.0, 1.0], [-1.0, 0.0]);
    let half = ([-1.0, 0.0], [0.0, -1.0]);
    let three = ([0.0, -1.0], [1.0, 0.0]);
    let upright = ([1.0, 0.0], [0.0, 1.0]);
    let scaled = 1.0 / 1.5;
    [
        look(
            "/MediaBox[0 0 792 612]/Rotate 90",
            [0.0, 0.0],
            quarter.0,
            quarter.1,
        ),
        look("/Rotate 180", [612.0, 0.0], half.0, half.1),
        look(
            "/MediaBox[0 0 792 612]/Rotate 270",
            [792.0, 612.0],
            three.0,
            three.1,
        ),
        look(
            "/MediaBox[0 0 792 612]/Rotate -90.0",
            [792.0, 612.0],
            three.0,
            three.1,
        ),
        look(
            "/MediaBox[0 0 792 612]/Rotate 450",
            [0.0, 0.0],
            quarter.0,
            quarter.1,
        ),
        // The visible page is what both boxes have.
        look(
            "/MediaBox[-50 -50 900 900]/CropBox[33.3 41.7 645.3 833.7]",
            [33.3, 833.7],
            upright.0,
            upright.1,
        ),
        look(
            "/MediaBox[-100.1 7 511.9 799]/CropBox[-900 -900 900 900]",
            [-100.1, 799.0],
            upright.0,
            upright.1,
        ),
        look("/MediaBox[612 792 0 0]", [0.0, 792.0], upright.0, upright.1),
        look(
            "/MediaBox[0 0 408 528]/UserUnit 1.5",
            [0.0, 528.0],
            [scaled, 0.0],
            [0.0, scaled],
        ),
        look(
            "/MediaBox[0 0 306 396]/UserUnit 2",
            [0.0, 396.0],
            [0.5, 0.0],
            [0.0, 0.5],
        ),
        look(
            "/MediaBox[10 20 406 326]/UserUnit 2/Rotate 90",
            [10.0, 20.0],
            [0.0, 0.5],
            [-0.5, 0.0],
        ),
    ]
}

/// Text as a person sees it: its size, its start on the baseline from the top left, whether
/// it runs up the page, and what it says.
type Seen = (f64, [f64; 2], bool, &'static str);

/// What draws `text` on a page that has this look.
fn drawn(look: &Look, text: &[Seen]) -> String {
    let show = |(size, [x, down], runs_up, text): &Seen| {
        let Look {
            corner, right, up, ..
        } = look;
        let at = |axis: usize| corner[axis] + x * right[axis] - down * up[axis];
        let (along, above) = match runs_up {
            true => (*up, right.map(|each| -each)),
            false => (*right, *up),
        };
        format!(
            "BT /F1 {size} Tf {} {} {} {} {:.6} {:.6} Tm {text} ET ",
            along[0],
            along[1],
            above[0],
            above[1],
            at(0),
            at(1)
        )
    };
    text.iter().map(show).collect()
}

/// All that a run says of the words of a page, but not of its file.
fn read(look: &Look, text: &[Seen], units: &str) -> Vec<(Json, Json)> {
    let bytes = pages(HELVETICA, &[(look.entries, &drawn(look, text))], &[]);
    let case = Case::new(&bytes).setting("units", json!(units));
    let rows = case.read().unwrap();
    let report = case.run();
    assert_eq!(report.evidence.len(), rows.len());
    let places = report.evidence.iter();
    let places = places.map(|record| record["field_locations"]["text"][0]["bbox"].clone());
    let words = rows.iter().map(|row| json!(row.fields));
    words.zip(places).collect()
}

#[test]
fn a_word_is_where_it_is_seen() {
    let hi: [Seen; 1] = [(12.0, [72.0, 72.0], false, "(Hi) Tj")];
    for look in looks().iter().chain([&PLAIN]) {
        let bytes = pages(HELVETICA, &[(look.entries, &drawn(look, &hi))], &[]);
        let rows = Case::new(&bytes).read().unwrap();
        assert_eq!(texts(&rows), ["Hi"], "{}", look.entries);
        let expected = ["72.00", "63.38", "83.33", "74.48"];
        assert_eq!(bbox(&rows[0]), expected, "{}", look.entries);
    }
}

#[test]
fn pages_that_look_the_same_give_the_same() {
    let mut text: Vec<Seen> = vec![
        (10.0, [300.0, 130.5], false, "(last) Tj"),
        (12.0, [72.0, 100.0], false, "(Total) Tj"),
        (12.0, [160.0, 100.0], false, "[(12) -20 (.50)] TJ"),
        (6.0, [190.1, 95.0], false, "(2) Tj"),
        (11.0, [40.0, 500.0], true, "(up the side) Tj"),
        (9.0, [72.0, 130.5], false, "(first one) Tj"),
    ];
    // Many edges that are halfway between two hundredths, and words at the same height.
    for index in 0..150 {
        let at = [
            20.005 + 37.115 * f64::from(index % 15),
            200.125 + 13.335 * f64::from(index / 15),
        ];
        text.push((7.0 + f64::from(index % 4) * 0.7, at, false, "(ab c) Tj"));
    }
    for units in ["points", "normalized"] {
        let plain = read(&PLAIN, &text, units);
        assert!(plain.len() > 300);
        for look in looks() {
            let same = read(&look, &text, units);
            assert_eq!(same.len(), plain.len(), "{}", look.entries);
            for (one, other) in same.iter().zip(&plain) {
                assert_eq!(one, other, "{} {units}", look.entries);
            }
        }
    }
}

#[test]
fn a_mark_without_a_width_is_read_with_its_letter() {
    // `A` is half as wide as the font is high, and `B` has no width, as an accent of its own.
    let font = "/F1<</Type/Font/Subtype/TrueType/BaseFont/Calibri/Encoding/WinAnsiEncoding/FirstChar 65/LastChar 66/Widths[500 0]/FontDescriptor<</Type/FontDescriptor/FontName/Calibri/Flags 32/Ascent 750/Descent -250>>>>";
    let content = "BT /F1 10 Tf 72 692 Td (ABA) Tj ET";
    let rows = Case::new(&pages(font, &[("", content)], &[])).read();
    let rows = rows.unwrap();
    assert_eq!(texts(&rows), ["ABA"]);
    assert_eq!(bbox(&rows[0]), ["72.00", "92.50", "82.00", "102.50"]);
}

/// A document whose list of pages is `nodes`, which start with object 2. The page content
/// that all can use is object 9.
fn tree(nodes: &[&str], content: &str) -> Vec<u8> {
    let mut objects = vec!["<</Type/Catalog/Pages 2 0 R>>".to_owned()];
    objects.extend(nodes.iter().map(|node| (*node).to_owned()));
    objects.resize(8, "null".to_owned());
    objects.push(stream("", content));
    file(&objects)
}

#[test]
fn a_page_takes_over_what_is_said_around_it() {
    let resources = format!("/Resources<</Font<<{HELVETICA}>>>>");
    let page = |entries: &str| format!("<</Type/Page/Contents 9 0 R{entries}>>");
    let list = |kids: &str, entries: &str| format!("<</Type/Pages/Kids[{kids}]{entries}>>");
    // The user unit is no such entry.
    let root = format!("{resources}/MediaBox 8 0 R/UserUnit 2");
    let content = "BT /F1 12 Tf 20 30 Td (Hi) Tj ET";
    let nodes = [
        list("3 0 R 6 0 R 7 0 R", &root),
        list("4 0 R 5 0 R", "/Rotate 180/CropBox[0 0 100 80]"),
        page(""),
        page("/Rotate 0/CropBox null"),
        // A page without a parent, which the library does not need either.
        page("/CropBox[10 0 200 100]"),
        page("/MediaBox[0 0 200 60]"),
        "[0 0 200 100]".to_owned(),
    ];
    let nodes: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let rows = Case::new(&tree(&nodes, content)).read().unwrap();
    let boxes: Vec<_> = rows.iter().map(bbox).collect();
    // `Hi` goes from 20 to 31.33, and from 2.48 below its baseline to 8.62 above it.
    let expected = [
        ["68.67", "27.52", "80.00", "38.62"],
        ["20.00", "41.38", "31.33", "52.48"],
        ["10.00", "61.38", "21.33", "72.48"],
        ["20.00", "21.38", "31.33", "32.48"],
    ];
    assert_eq!(boxes, expected);
    let numbers: Vec<_> = rows.iter().map(|row| text(row, "page")).collect();
    assert_eq!(numbers, ["1", "2", "3", "4"]);
}

#[test]
fn a_page_whose_size_is_not_clear_is_refused() {
    let hi = at(72, 72, "Hi");
    for (entries, says) in [
        ("/Rotate 45", "Rotate"),
        ("/Rotate 90.5", "Rotate"),
        ("/Rotate(90)", "Rotate"),
        ("/Rotate 99 0 R", "Rotate"),
        ("/MediaBox[0 0 612]", "MediaBox"),
        ("/MediaBox[0 0 612 792 0]", "MediaBox"),
        ("/MediaBox[0 0 612 /secret]", "MediaBox"),
        ("/MediaBox[0 0 612 99 0 R]", "MediaBox"),
        ("/MediaBox 99 0 R", "MediaBox"),
        ("/CropBox(secret)", "CropBox"),
        ("/CropBox[700 0 800 792]", "visible area"),
        ("/CropBox[0 0 0 792]", "visible area"),
        ("/CropBox[0 0 0.00001 792]", "visible area"),
        ("/UserUnit 0", "UserUnit"),
        ("/UserUnit -2", "UserUnit"),
        ("/UserUnit true", "UserUnit"),
        ("/MediaBox[0 0 21474837 792]", "too large"),
        ("/UserUnit 1000000", "too large"),
    ] {
        let bytes = pages(HELVETICA, &[("", &hi), (entries, &hi)], &[]);
        let error = Case::new(&bytes).error();
        assert_eq!(error.code, "INVALID_PDF", "{entries}");
        let message = &error.message;
        assert!(message.starts_with("page 2: "), "{message}");
        assert!(message.contains(says), "{message}");
        for value in ["secret", "99", "21474837", "1000000", "700"] {
            assert!(!message.contains(value), "{message}");
        }
    }
    let nodes = [
        "<</Type/Pages/Kids[3 0 R]>>",
        "<</Type/Page/Contents 9 0 R>>",
    ];
    let error = Case::new(&tree(&nodes, &hi)).error();
    assert_eq!(error.code, "INVALID_PDF");
    assert!(error.message.contains("no MediaBox"), "{}", error.message);
}

/// Words as `text: x0 y0 x1 y1`, from a visible page of 600 by 792 points.
fn on_cropped(look: &Look, text: &[Seen], units: &str) -> Vec<String> {
    let bytes = pages(HELVETICA, &[(look.entries, &drawn(look, text))], &[]);
    let rows = Case::new(&bytes).setting("units", json!(units)).read();
    let rows = rows.unwrap();
    let word = |row: &Row| format!("{}: {}", support::text(row, "text"), bbox(row).join(" "));
    rows.iter().map(word).collect()
}

#[test]
fn text_beside_the_page_is_not_read_and_a_box_ends_with_the_page() {
    let upright = look(
        "/CropBox[0 0 600 792]",
        [0.0, 792.0],
        [1.0, 0.0],
        [0.0, 1.0],
    );
    let turned = look(
        "/MediaBox[0 0 792 600]/Rotate 90",
        [0.0, 0.0],
        [0.0, 1.0],
        [-1.0, 0.0],
    );
    let text: [Seen; 9] = [
        // Letters that are partly on the page are read, and the others of their word are not:
        // `l` is 2.66 wide, and `e` 6.67.
        (12.0, [-5.0, 300.0], false, "(left) Tj"),
        (12.0, [596.0, 100.0], false, "(edge) Tj"),
        (12.0, [605.0, 72.0], false, "(out) Tj"),
        (12.0, [300.0, 900.0], false, "(below) Tj"),
        (12.0, [300.0, 5.0], false, "(top) Tj"),
        (12.0, [300.0, 790.0], false, "(foot) Tj"),
        // These start where the page ends, or end where it starts.
        (12.0, [600.0, 500.0], false, "(x) Tj"),
        (10.0, [-5.56, 500.0], false, "(a) Tj"),
        (12.0, [72.0, 72.0], false, "(in) Tj"),
    ];
    for look in [&upright, &turned] {
        assert_eq!(
            on_cropped(look, &text, "points"),
            [
                "top: 300.00 0.00 316.68 7.48",
                "in: 72.00 63.38 81.34 74.48",
                "e: 596.00 91.38 600.00 102.48",
                "eft: 0.00 291.38 11.01 302.48",
                "foot: 300.00 781.38 320.02 792.00",
            ]
        );
        let normalized = on_cropped(look, &text, "normalized");
        assert_eq!(normalized[2], "e: 0.993333 0.115384 1.000000 0.129399");
        assert!(normalized[3].starts_with("eft: 0.000000 0.367909 "));
        assert!(normalized[4].ends_with(" 1.000000"));
    }
}

#[test]
fn places_can_be_parts_of_the_page() {
    let sized = |entries: &str, content: &str| {
        let font = "/F1<</Type/Font/Subtype/TrueType/BaseFont/Calibri/Encoding/WinAnsiEncoding/FirstChar 87/LastChar 87/Widths[500]/FontDescriptor<</Type/FontDescriptor/FontName/Calibri/Flags 32/Ascent 750/Descent -250>>>>";
        let bytes = pages(font, &[(entries, content)], &[]);
        ["points", "normalized"].map(|units| {
            let case = Case::new(&bytes).setting("units", json!(units));
            bbox(&case.read().unwrap()[0]).map(str::to_owned)
        })
    };
    // Its left edge is halfway between two hundredths of a point.
    let [points, parts] = sized("/MediaBox[0 0 10 10]", "BT /F1 1 Tf 0.125 5 Td (W) Tj ET");
    assert_eq!(points, ["0.13", "4.25", "0.63", "5.25"]);
    assert_eq!(parts, ["0.012500", "0.425000", "0.062500", "0.525000"]);
    // A page of half a point.
    let [points, parts] = sized(
        "/MediaBox[0 0 0.5 0.5]",
        "BT /F1 0.1 Tf 0.1 0.25 Td (W) Tj ET",
    );
    assert_eq!(points, ["0.10", "0.18", "0.15", "0.28"]);
    assert_eq!(parts, ["0.200000", "0.350000", "0.300000", "0.550000"]);
    // A word as large as its page.
    let [points, parts] = sized("/MediaBox[0 0 50 100]", "BT /F1 100 Tf 0 25 Td (W) Tj ET");
    assert_eq!(points, ["0.00", "0.00", "50.00", "100.00"]);
    assert_eq!(parts, ["0.000000", "0.000000", "1.000000", "1.000000"]);
}

#[test]
fn a_run_says_in_which_units_places_are() {
    let bytes = page(&at(72, 72, "Hi"));
    let case = |units: &str| Case::new(&bytes).setting("units", json!(units));
    let default = Case::new(&bytes).run();
    let formats = |report: &iresiphi::RunReport| {
        report.manifest["sources"]["words"]["formats"]["units"].clone()
    };
    assert_eq!(formats(&default), "points");
    for units in ["points", "normalized"] {
        let case = case(units);
        let report = case.run();
        assert_eq!(formats(&report), units);
        assert_eq!(
            report.manifest["recipe_hash"],
            default.manifest["recipe_hash"]
        );
        let explained = explain_bound(&case.recipe, &case.bindings, &case.policy);
        assert!(
            explained
                .to_string()
                .contains(&format!("\"units\":\"{units}\"")),
            "{explained}"
        );
        let drawing = draw(&case.recipe, Some(&case.bindings), None).unwrap();
        let says = match units {
            "points" => "In points from the top left of the page",
            _ => "From 0 to 1 across and down the page",
        };
        assert!(drawing.contains(says));
        // The places of the evidence are those of the columns.
        let row = &case.read().unwrap()[0];
        let place = &report.evidence[0]["field_locations"]["x0"][0];
        assert_eq!(place["bbox"], json!(bbox(row)));
        assert_eq!(place["page"], 1);
    }
}
