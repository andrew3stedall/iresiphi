//! What `inspect` says of PDF files: their pages, with those that only have images, and the
//! columns and keys of the records that the binding makes of them.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::{Contents, inspect, inspect_with_cancel, model::*};
use serde_json::{Value as Json, json};
use std::sync::atomic::AtomicBool;
use support::*;

fn look_with(case: &Case, key: &[&str]) -> Result<Contents> {
    let key: Vec<_> = key.iter().map(|name| (*name).to_owned()).collect();
    inspect(&case.bindings["words"], &key, &case.policy)
}

fn look(case: &Case, key: &[&str]) -> Json {
    serde_json::to_value(look_with(case, key).unwrap()).unwrap()
}

/// What the report of one file says of its pages.
fn pages_of(bytes: Vec<u8>) -> Json {
    look(&Case::new(&bytes), &[])["pages"].take()
}

/// The kind of each page, and whether it has text that is not to be seen.
fn kinds(bytes: Vec<u8>) -> Vec<(String, bool)> {
    let mut kinds = Vec::new();
    for group in pages_of(bytes)["groups"].as_array().unwrap() {
        let kind = group["content"].as_str().unwrap().to_owned();
        let [first, last] = ["first", "last"].map(|name| group[name].as_u64().unwrap());
        for _ in first..=last {
            kinds.push((kind.clone(), group["invisible_text"].as_bool().unwrap()));
        }
    }
    kinds
}

fn kind(kind: &str, invisible: bool) -> Vec<(String, bool)> {
    vec![(kind.to_owned(), invisible)]
}

fn column<'a>(contents: &'a Json, name: &str) -> &'a Json {
    let columns = contents["tables"][0]["columns"].as_array().unwrap();
    columns.iter().find(|one| one["name"] == name).unwrap()
}

/// The names of the types that read a column.
fn types(contents: &Json, name: &str) -> Vec<String> {
    let types = column(contents, name)["reads_as"]
        .as_array()
        .unwrap()
        .iter();
    types
        .map(|one| {
            assert!(one.as_object().unwrap().keys().eq(["type"]), "{one}");
            one["type"].as_str().unwrap().to_owned()
        })
        .collect()
}

fn notes(contents: &Json) -> Vec<&str> {
    let notes = contents["tables"][0]["notes"].as_array().unwrap().iter();
    notes.map(|note| note["code"].as_str().unwrap()).collect()
}

const IMAGE: &str = "/Subtype/Image/Width 2/Height 2/BitsPerComponent 8/ColorSpace/DeviceGray";
/// An image over the whole page.
const DRAWN: &str = "q 612 0 0 792 0 0 cm /X Do Q ";

fn image() -> String {
    stream(IMAGE, "abcd")
}

/// One page with this content, where `X` is `object`.
fn with(content: &str, object: String) -> Vec<u8> {
    pages(HELVETICA, &[("", content)], &[object])
}

#[test]
fn a_page_of_text_says_what_a_recipe_can_read() {
    let bytes = page(&[at(72, 72, "Invoice 2026-01-31"), at(72, 100, "Total 1,234")].concat());
    let found = look(&Case::new(&bytes), &["page", "word_id"]);
    assert_eq!(
        [&found["adapter"], &found["files"]],
        [&json!("pdf"), &json!(1)]
    );
    let pages = json!({
        "count": 1,
        "content": {"native_text": 1},
        "invisible_text": 0,
        "groups": [{"file": 1, "first": 1, "last": 1, "width_pt": "612.00", "height_pt": "792.00",
            "rotation": 0, "content": "native_text", "invisible_text": false}],
    });
    assert_eq!(found["pages"], pages);
    let table = &found["tables"][0];
    assert_eq!(table["rows"], 4);
    let names = table["columns"].as_array().unwrap().iter();
    let names: Vec<_> = names.map(|one| one["name"].as_str().unwrap()).collect();
    let all = [
        "file",
        "page",
        "block_id",
        "line_id",
        "word_id",
        "text",
        "x0",
        "y0",
        "x1",
        "y1",
        "confidence",
        "origin",
    ];
    assert_eq!(names, all);
    assert_eq!(types(&found, "word_id"), ["int64", "decimal", "string"]);
    assert_eq!(types(&found, "x0"), ["decimal", "string"]);
    assert_eq!(types(&found, "text"), ["string"]);
    assert_eq!(types(&found, "confidence"), [""; 0]);
    assert_eq!(column(&found, "confidence")["blank"], 4);
    assert_eq!(column(&found, "text")["distinct"], 4);
    // All of it is text, and a table has no row that could be a total.
    assert!(column(&found, "text").get("stored").is_none());
    assert_eq!(notes(&found), [""; 0]);
    let key = json!({"columns": ["page", "word_id"], "unique": true, "blank": 0, "repeated": 0,
        "places": []});
    assert_eq!(table["key"], key);
    let found = look(&Case::new(&bytes), &["line_id"]);
    let key = &found["tables"][0]["key"];
    assert_eq!(
        [&key["unique"], &key["repeated"]],
        [&json!(false), &json!(2)]
    );
    assert_eq!(key["places"], json!(["page:1 word:2", "page:1 word:4"]));
}

#[test]
fn types_that_a_binding_cannot_ask_for_are_not_named() {
    // Another format reads these with a setting that a PDF binding does not have.
    let found = look(&Case::new(&page(&at(72, 72, "31/12/2026"))), &[]);
    assert_eq!(types(&found, "text"), ["string"]);
    let found = look(&Case::new(&page(&at(72, 72, "1,234.50"))), &[]);
    assert_eq!(types(&found, "text"), ["string"]);
    let found = look(&Case::new(&page(&at(72, 72, "2026-12-31"))), &[]);
    assert_eq!(types(&found, "text"), ["date", "string"]);
}

#[test]
fn a_page_says_whether_it_has_images() {
    let text = at(72, 72, "hello");
    assert_eq!(kinds(with(DRAWN, image())), kind("only_images", false));
    let both = [DRAWN, &text].concat();
    assert_eq!(
        kinds(with(&both, image())),
        kind("native_text_and_images", false)
    );
    // One that is there and not drawn does not count, and neither does one beside the page.
    assert_eq!(kinds(with(&text, image())), kind("native_text", false));
    let beside = "q 10 0 0 10 700 0 cm /X Do Q";
    assert_eq!(kinds(with(beside, image())), kind("neither", false));
    let flat = "q 0 0 0 0 9 9 cm /X Do Q q 90 0 0 0 9 9 cm /X Do Q";
    assert_eq!(kinds(with(flat, image())), kind("neither", false));
    // What it shows does not matter, so it is never unpacked.
    let damaged = stream(&format!("{IMAGE}/Filter/DCTDecode"), "no image");
    assert_eq!(kinds(with(DRAWN, damaged)), kind("only_images", false));
    let huge = image().replace("/Width 2/Height 2", "/Width 60000/Height 60000");
    assert_eq!(kinds(with(DRAWN, huge)), kind("only_images", false));
    let stencil = stream(
        "/Subtype/Image/Width 8/Height 2/ImageMask true/BitsPerComponent 1",
        "ab",
    );
    assert_eq!(kinds(with(DRAWN, stencil)), kind("only_images", false));
    let inline = "q 612 0 0 792 0 0 cm BI /W 1 /H 1 /BPC 8 /CS /G ID a EI Q";
    assert_eq!(kinds(page(inline)), kind("only_images", false));
    // In a form, and in a note on the page.
    let form = stream(
        "/Subtype/Form/BBox[0 0 612 792]/Resources<</XObject<</X 4 0 R>>>>",
        DRAWN,
    );
    let inside = pages("", &[("", "/X Do")], &[form.clone(), image()]);
    assert_eq!(kinds(inside), kind("only_images", false));
    let note = "/Annots[<</Subtype/Stamp/Rect[0 0 612 792]/AP<</N 3 0 R>>>>]";
    let stamped = pages("", &[(note, "")], &[form, image()]);
    assert_eq!(kinds(stamped), kind("only_images", false));
    assert_eq!(kinds(page("")), kind("neither", false));
    assert_eq!(kinds(page("0 0 m 9 9 l S")), kind("neither", false));
}

#[test]
fn text_that_is_not_to_be_seen_is_named_and_not_read() {
    let hidden = |text: &str| {
        at(72, 72, text)
            .replace("BT", "BT 3 Tr")
            .replace("ET", "0 Tr ET")
    };
    let scan = with(&[DRAWN, &hidden("Scanned")].concat(), image());
    assert_eq!(kinds(scan.clone()), kind("only_images", true));
    assert_eq!(kinds(page(&hidden("Scanned"))), kind("neither", true));
    assert_eq!(kinds(page(&hidden("   "))), kind("neither", false));
    let beside = hidden("Scanned").replace("72 720", "900 720");
    assert_eq!(kinds(page(&beside)), kind("neither", false));
    let both = [hidden("Scanned"), at(72, 200, "seen")].concat();
    assert_eq!(kinds(page(&both)), kind("native_text", true));
    let found = look(&Case::new(&scan), &["page", "word_id"]);
    let table = &found["tables"][0];
    assert_eq!(table["rows"], 0);
    assert_eq!(table["columns"].as_array().unwrap().len(), 12);
    assert_eq!(types(&found, "page"), [""; 0]);
    assert_eq!(found["pages"]["invisible_text"], 1);
    assert_eq!(notes(&found), ["PAGES_NOT_READ"]);
    let note = &table["notes"][0];
    assert_eq!(note["places"], json!(["page:1"]));
    let said = note.to_string();
    assert!(
        !said.contains("Scanned") && !said.contains("auto"),
        "{said}"
    );
    // A page without anything is as it should be.
    let blank = look(&Case::new(&page("")), &[]);
    assert_eq!(notes(&blank), [""; 0]);
}

#[test]
fn pages_that_are_alike_are_one_group() {
    let text = at(72, 500, "hello");
    let turned = "/Rotate -90/CropBox[0 0 300 400.126]";
    let bytes = pages(
        HELVETICA,
        &[
            ("", &text),
            ("", &text),
            (turned, &text),
            ("/UserUnit 2", ""),
            ("", DRAWN),
            ("", DRAWN),
        ],
        &[image()],
    );
    let group = |pages: [u32; 2], size: [&str; 2], rotation: u32, content: &str| {
        json!({"file": 1, "first": pages[0], "last": pages[1], "width_pt": size[0],
            "height_pt": size[1], "rotation": rotation, "content": content,
            "invisible_text": false})
    };
    let groups = json!([
        group([1, 2], ["612.00", "792.00"], 0, "native_text"),
        group([3, 3], ["400.13", "300.00"], 270, "native_text"),
        group([4, 4], ["1224.00", "1584.00"], 0, "neither"),
        group([5, 6], ["612.00", "792.00"], 0, "only_images"),
    ]);
    let case = Case::new(&bytes);
    let found = look(&case, &[]);
    assert_eq!(found["pages"]["groups"], groups);
    assert_eq!(found["pages"]["count"], 6);
    let content = json!({"native_text": 3, "only_images": 2, "neither": 1});
    assert_eq!(found["pages"]["content"], content);
    assert_eq!(
        found["tables"][0]["notes"][0]["places"],
        json!(["page:5", "page:6"])
    );
    // Sizes are always in points.
    let mut parts = case.setting("units", json!("normalized"));
    parts.policy.diagnostic_values = true;
    let parts = look(&parts, &[]);
    assert_eq!(parts["pages"], found["pages"]);
    assert_eq!(column(&parts, "x0")["samples"][0], "0.117647");
}

#[test]
fn a_very_long_list_of_groups_ends_and_the_totals_do_not() {
    let pages: Vec<_> = (0..10_002)
        .map(|page| if page % 2 == 0 { "" } else { "/Rotate 90" })
        .map(|entries| (entries, ""))
        .collect();
    let found = look(&Case::new(&support::pages("", &pages, &[])), &[]);
    assert_eq!(found["pages"]["count"], 10_002);
    assert_eq!(found["pages"]["content"], json!({"neither": 10_002}));
    assert_eq!(found["pages"]["groups"].as_array().unwrap().len(), 10_000);
    let note = &found["tables"][0]["notes"][0];
    assert_eq!(note["code"], "PAGES_NOT_LISTED");
    assert!(note["message"].as_str().unwrap().starts_with("2 pages"));
    assert_eq!(note["places"], json!(["page:10001"]));
}

#[test]
fn the_columns_are_those_of_the_mode() {
    let bytes = page(
        &[
            at(72, 72, "Zanzibar two"),
            at(72, 86, "three"),
            at(72, 300, "four"),
        ]
        .concat(),
    );
    for (mode, key, rows, missing) in [
        ("words", "word_id", 4, &[][..]),
        ("lines", "line_id", 3, &["word_id"]),
        ("blocks", "block_id", 2, &["line_id", "word_id"]),
    ] {
        let case = Case::new(&bytes).mode(mode);
        let found = look(&case, &["page", key]);
        let table = &found["tables"][0];
        assert_eq!(
            [&table["rows"], &table["key"]["unique"]],
            [&json!(rows), &json!(true)]
        );
        // As many as a run reads.
        assert_eq!(case.read().unwrap().len(), rows, "{mode}");
        for name in missing {
            let error = look_with(&case, &[name]).unwrap_err();
            assert_eq!(error.code, "UNKNOWN_COLUMN", "{mode} {name}");
        }
    }
}

#[test]
fn several_files_are_one_table() {
    let hello = || page(&at(72, 72, "hello"));
    let files = [hello(), hello(), page(""), with(DRAWN, image())];
    let case = Case::new(b"").files(&files);
    let found = look(&case, &["page", "word_id"]);
    assert_eq!(
        [&found["files"], &found["pages"]["count"]],
        [&json!(4), &json!(4)]
    );
    let groups = found["pages"]["groups"].as_array().unwrap().iter();
    let groups: Vec<_> = groups
        .map(|group| group["file"].as_u64().unwrap())
        .collect();
    assert_eq!(groups, [1, 2, 3, 4]);
    let table = &found["tables"][0];
    // The numbers start again in each file.
    assert_eq!(table["key"]["places"], json!(["file:2 page:1 word:1"]));
    assert_eq!(notes(&found), ["PAGES_NOT_READ"]);
    assert_eq!(table["notes"][0]["places"], json!(["file:4 page:1"]));
    let found = look(&case, &["file", "page", "word_id"]);
    assert_eq!(found["tables"][0]["key"]["unique"], true);
    assert_eq!(types(&found, "file"), ["int64", "decimal", "string"]);
}

#[test]
fn values_are_only_shown_where_the_policy_allows_it() {
    let mut case = Case::new(&page(&at(72, 72, "Zanzibar")));
    let found = look(&case, &["text"]);
    assert!(!found.to_string().contains("Zanzibar"));
    assert!(column(&found, "text").get("samples").is_none());
    case.policy.diagnostic_values = true;
    let found = look(&case, &["text"]);
    assert_eq!(column(&found, "text")["samples"], json!(["Zanzibar"]));
}

#[test]
fn what_stops_a_run_stops_this_too() {
    let two = pages(
        HELVETICA,
        &[
            ("", &at(72, 72, "Zanzibar two")),
            ("", &at(72, 72, "three")),
        ],
        &[],
    );
    type Set = fn(&mut Limits);
    let sets: [Set; 6] = [
        |limits| limits.pdf_pages = Some(1),
        |limits| limits.pdf_stream_bytes = Some(10),
        |limits| limits.pdf_tokens = Some(4),
        |limits| limits.field_bytes = 2,
        |limits| limits.file_bytes = 100,
        |limits| limits.input_bytes = 100,
    ];
    let same = |case: &Case| {
        let (inspected, read) = (look_with(case, &[]).unwrap_err(), case.error());
        assert_eq!(
            (&inspected.code, &inspected.message, inspected.phase),
            (&read.code, &read.message, read.phase)
        );
        assert!(!inspected.message.contains("Zanzibar"), "{inspected:?}");
    };
    for set in sets {
        let mut case = Case::new(&two);
        set(&mut case.policy.limits);
        same(&case);
        assert_eq!(case.error().code, "RESOURCE_LIMIT");
    }
    for damaged in [
        two[..two.len() / 2].to_vec(),
        pages(HELVETICA, &[("", ""), ("/Rotate 45", "")], &[]),
        pages("", &[("", "/X Do")], &["null".to_owned()]),
        b"no PDF".to_vec(),
    ] {
        same(&Case::new(&damaged));
    }
    let good = page(&at(72, 72, "good"));
    same(&Case::new(b"").files(&[good, b"no PDF".to_vec()]));
    same(&Case::new(&two).setting("ocr", json!("auto")));
    same(&Case::new(&two).setting("mode", json!("pages")));
    let mut elsewhere = Case::new(&two);
    elsewhere.policy.allowed_read_roots.clear();
    same(&elsewhere);
    // As many records as the largest limit on the rows of a run, whatever the source is for.
    let mut few = Case::new(&two);
    let limits = &mut few.policy.limits;
    (
        limits.anchor_rows,
        limits.component_rows,
        limits.lookup_rows,
    ) = (2, 3, 1);
    assert_eq!(look(&few, &[])["tables"][0]["rows"], 3);
    few.policy.limits.component_rows = 1;
    let error = look_with(&few, &[]).unwrap_err();
    assert_eq!(
        (&*error.code, &*error.message),
        ("RESOURCE_LIMIT", "source row count")
    );
    let case = Case::new(&two);
    let cancel = AtomicBool::new(true);
    let error = inspect_with_cancel(&case.bindings["words"], &[], &case.policy, &cancel);
    let error = error.unwrap_err();
    assert_eq!((&*error.code, error.phase), ("CANCELLED", Phase::Source));
}

#[test]
fn layout_contains_all_text_geometry_with_text_only_when_allowed() {
    let case = Case::new(&page(&at(72, 100, "Hello world")));
    let binding = &case.bindings["words"];
    let inspect_layout = |policy| {
        json!(
            iresiphi::inspect_with_layout(binding, &[], policy, &AtomicBool::new(false), true)
                .unwrap()
        )
    };
    assert!(look(&case, &[]).get("layout").is_none());

    let found = inspect_layout(&case.policy);
    let layout = &found["layout"];
    let page = &layout["pages"][0];
    assert_eq!(layout["units"], "points");
    assert_eq!(page["file"], 1);
    assert_eq!(page["page"], 1);
    let boxes = page["boxes"].as_array().unwrap();
    let kinds: Vec<_> = boxes
        .iter()
        .map(|own| own["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["word", "word", "line", "block"]);
    assert_eq!(boxes[0]["bbox"][0], "72.00");
    assert!(boxes.iter().all(|own| own.get("text").is_none()));

    let policy = Policy {
        diagnostic_values: true,
        ..case.policy.clone()
    };
    let found = inspect_layout(&policy);
    let words = found["layout"]["pages"][0]["boxes"].as_array().unwrap();
    assert_eq!(words[1]["text"], "world");
}
