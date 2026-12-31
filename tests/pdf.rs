//! Words read from a digital PDF through the public API: their text, order and exact boxes,
//! where the evidence says they are, and what is refused.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::model::*;
use iresiphi::sink::{BundleFormat, read_bundle};
use iresiphi::validation::{DataChecks, explain_bound, validate_bound};
use iresiphi::{ExecutionContext, RunReport};
use serde_json::{Value as Json, json};
use sha2::Digest;
use std::sync::atomic::AtomicBool;
use support::*;

#[test]
fn a_word_has_its_text_page_and_exact_box() {
    // Helvetica: H is 722 wide and i 222; it rises 718 above the baseline and falls 207.
    let case = Case::new(&page(&at(72, 72, "Hi")));
    let rows = case.read().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(text(row, "text"), "Hi");
    assert_eq!(bbox(row), ["72.00", "63.38", "83.33", "74.48"]);
    for name in ["page", "block_id", "line_id", "word_id"] {
        assert_eq!(row.fields[name], Value::Int64 { value: "1".into() });
    }
    assert_eq!(row.fields["confidence"], Value::Null);
    assert_eq!(text(row, "origin"), "native");
    assert_eq!(row.reference.location, "page:1 word:1");
    let report = case.run();
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
}

fn fails(case: &Case, code: &str, says: &str) {
    let error = case.error();
    assert_eq!(error.code, code, "{error:?}");
    assert!(error.message.contains(says), "{}", error.message);
}

#[test]
fn settings_are_checked_before_the_file_is_read() {
    let case = || Case::new(b"never read");
    fails(
        &case().setting("mdoe", json!("words")),
        "INVALID_BINDING",
        "mdoe",
    );
    fails(&case().without("mode"), "INVALID_BINDING", "mode");
    fails(
        &case().setting("mode", json!("lines")),
        "INVALID_BINDING",
        "mode",
    );
    fails(
        &case().setting("field_bboxes", json!("no")),
        "INVALID_BINDING",
        "field_bboxes",
    );
    fails(
        &case().setting("ocr", json!("sometimes")),
        "INVALID_BINDING",
        "ocr",
    );
    for case in [
        case().without("ocr"),
        case().setting("ocr", json!("auto")),
        case().setting("ocr", json!("always")),
    ] {
        let error = case.error();
        assert_eq!(error.code, "UNSUPPORTED_OPERATION");
        assert!(error.remediation.unwrap().contains("\"never\""));
    }
    let mut several = case();
    let other = several.dir.path().canonicalize().unwrap().join("other.pdf");
    std::fs::write(&other, "x").unwrap();
    let binding = several.bindings.get_mut("words").unwrap();
    let first = binding.path.first().to_path_buf();
    binding.path = vec![first, other].try_into().unwrap();
    fails(&several, "INVALID_BINDING", "one file");
}

#[test]
fn validate_and_explain_do_not_read_the_document() {
    let case = Case::new(b"this is no PDF");
    let validate =
        |case: &Case, checks| validate_bound(&case.recipe, &case.bindings, &case.policy, checks);
    let explain =
        |case: &Case| explain_bound(&case.recipe, &case.bindings, &case.policy).to_string();
    let report = validate(&case, DataChecks::None);
    assert!(report.valid, "{:?}", report.checks);
    assert!(!explain(&case).contains("\"code\""), "{}", explain(&case));
    // Reading it finds what is wrong.
    let report = validate(&case, DataChecks::Full);
    let types = report
        .checks
        .iter()
        .find(|check| check.id == "data.types")
        .unwrap();
    assert_eq!(types.diagnostic.as_ref().unwrap().code, "INVALID_PDF");

    let mut small = Case::new(b"this is no PDF");
    small.policy.limits.file_bytes = 5;
    let mut denied = Case::new(b"this is no PDF");
    let elsewhere = tempfile::tempdir().unwrap();
    denied.policy.allowed_read_roots = vec![elsewhere.path().canonicalize().unwrap()];
    let unknown = Case::new(b"this is no PDF").setting("dpi", json!(300));
    for (case, code) in [
        (small, "RESOURCE_LIMIT"),
        (denied, "POLICY_DENIED"),
        (unknown, "INVALID_BINDING"),
    ] {
        let report = validate(&case, DataChecks::None);
        let found = report
            .checks
            .iter()
            .find_map(|check| check.diagnostic.as_ref());
        assert_eq!(found.unwrap().code, code);
        assert!(explain(&case).contains(code), "{}", explain(&case));
        assert_eq!(case.run().diagnostics[0].code, code);
    }
}

#[test]
fn a_field_that_words_do_not_have_is_refused() {
    let mut case = Case::new(&page(&at(72, 72, "Hi")));
    let fields = &mut case.recipe.sources[0].projection.fields;
    fields.get_mut("text").unwrap().path = "words".into();
    fails(&case, "INVALID_PROJECTION", "words");
    let report = validate_bound(&case.recipe, &case.bindings, &case.policy, DataChecks::None);
    assert!(!report.valid);
    // A path can also be written as a pointer.
    let fields = &mut case.recipe.sources[0].projection.fields;
    fields.get_mut("text").unwrap().path = "/text".into();
    assert_eq!(texts(&case.read().unwrap()), ["Hi"]);
}

#[test]
fn words_end_at_spaces_and_wide_gaps_only() {
    let content = [
        at(72, 100, "two words"),
        // A space is 0.278 wide, so 0.3 is as wide as one. Letters are moved closer by 0.08.
        "BT /F1 12 Tf 72 672 Td [(To) -300 (tal)] TJ ET ".into(),
        "BT /F1 12 Tf 72 652 Td [(T) 80 (o)] TJ ET ".into(),
        // Justified text can have spaces that are half as wide.
        "BT /F1 12 Tf 72 642 Td [(so) -140 (on)] TJ ET ".into(),
        "BT /F1 12 Tf 300 642 Td (n) Tj -3 Ts (*) Tj 0 Ts ET ".into(),
        // One word that is drawn in two runs, one in another size.
        "BT /F1 12 Tf 72 632 Td (12) Tj /F1 11 Tf (.50) Tj ET ".into(),
    ];
    let rows = Case::new(&page(&content.concat())).read().unwrap();
    assert_eq!(
        texts(&rows),
        ["two", "words", "To", "tal", "To", "so", "on", "n*", "12.50"]
    );
}

#[test]
fn words_are_read_from_the_top_down_and_from_the_left() {
    // Drawn from the bottom up, with a paragraph far below the first.
    let content = [
        at(72, 300, "last"),
        at(300, 114, "right"),
        at(72, 115, "left"),
        at(72, 100, "first"),
    ];
    let rows = Case::new(&page(&content.concat())).read().unwrap();
    assert_eq!(texts(&rows), ["first", "left", "right", "last"]);
    let numbers = |name| rows.iter().map(|row| text(row, name)).collect::<Vec<_>>();
    assert_eq!(numbers("word_id"), ["1", "2", "3", "4"]);
    assert_eq!(numbers("line_id"), ["1", "2", "2", "3"]);
    assert_eq!(numbers("block_id"), ["1", "1", "1", "2"]);
}

#[test]
fn every_page_numbers_its_own_words() {
    let (one, two) = (at(72, 72, "a b"), at(72, 72, "c d"));
    let case = Case::new(&pages(HELVETICA, &[("", &one), ("", ""), ("", &two)], &[]));
    let rows = case.read().unwrap();
    let places: Vec<_> = rows
        .iter()
        .map(|row| row.reference.location.as_str())
        .collect();
    let expected = [
        "page:1 word:1",
        "page:1 word:2",
        "page:3 word:1",
        "page:3 word:2",
    ];
    assert_eq!(places, expected);
    let pages: Vec<_> = rows.iter().map(|row| text(row, "page")).collect();
    assert_eq!(pages, ["1", "1", "3", "3"]);
}

/// The box of the only word of `content` in the fonts with these entries.
fn only_box(fonts: &str, content: &str) -> [String; 4] {
    let rows = Case::new(&pages(fonts, &[("", content)], &[]))
        .read()
        .unwrap();
    assert_eq!(rows.len(), 1, "{:?}", texts(&rows));
    bbox(&rows[0]).map(str::to_owned)
}

fn true_type(name: &str, width: u32, descriptor: &str) -> String {
    let widths = format!("{width} ").repeat(224);
    format!(
        "/F1<</Type/Font/Subtype/TrueType/BaseFont/{name}/Encoding/WinAnsiEncoding/FirstChar 32/LastChar 255/Widths[{widths}]/FontDescriptor<</Type/FontDescriptor/FontName/{name}/Flags 32{descriptor}>>>>"
    )
}

#[test]
fn a_box_has_the_height_and_width_that_the_font_says() {
    // The baseline is 100 points from the top. A full stop is as tall as any letter.
    let ww = "BT /F1 10 Tf 72 692 Td (WW) Tj ET";
    let dots = "BT /F1 10 Tf 72 692 Td (..) Tj ET";
    // The file has no program for this font, so it is drawn in another, whose glyphs are
    // stretched. The width is still that of the font.
    let own = true_type("Calibri", 500, "/Ascent 750/Descent -250");
    assert_eq!(only_box(&own, ww), ["72.00", "92.50", "82.00", "102.50"]);
    assert_eq!(only_box(&own, dots), ["72.00", "92.50", "82.00", "102.50"]);
    // Some files leave out the sign.
    let unsigned = true_type("Calibri", 500, "/Ascent 750/Descent 250");
    assert_eq!(
        only_box(&unsigned, ww),
        ["72.00", "92.50", "82.00", "102.50"]
    );
    let bounds = true_type("Calibri", 500, "/FontBBox[-100 -300 900 800]");
    assert_eq!(only_box(&bounds, ww), ["72.00", "92.00", "82.00", "103.00"]);
    // Courier rises 629 and falls 157, and all its glyphs are 600 wide.
    let courier = "/F1<</Type/Font/Subtype/Type1/BaseFont/Courier>>";
    assert_eq!(only_box(courier, ww), ["72.00", "93.71", "84.00", "101.57"]);
}

#[test]
fn text_is_where_its_matrices_put_it() {
    let font = true_type("Calibri", 500, "/Ascent 750/Descent -250");
    let scaled = "q 2 0 0 2 100 92 cm BT /F1 10 Tf 0 300 Td (WW) Tj ET Q";
    assert_eq!(
        only_box(&font, scaled),
        ["100.00", "85.00", "120.00", "105.00"]
    );
    let narrow = "BT /F1 10 Tf 50 Tz 72 692 Td (WW) Tj ET";
    assert_eq!(
        only_box(&font, narrow),
        ["72.00", "92.50", "77.00", "102.50"]
    );
    // Text that runs up the page.
    let upwards = "BT /F1 10 Tf 0 1 -1 0 100 692 Tm (WW) Tj ET";
    assert_eq!(
        only_box(&font, upwards),
        ["92.50", "90.00", "102.50", "100.00"]
    );
}

#[test]
fn text_with_an_outline_is_read_once_and_invisible_text_is_not() {
    let content = [
        "BT /F1 12 Tf 2 Tr 72 700 Td (both) Tj ET ",
        "BT /F1 12 Tf 1 Tr 72 680 Td (outline) Tj ET ",
        "BT /F1 12 Tf 3 Tr 72 660 Td (hidden) Tj ET ",
        "BT /F1 12 Tf 0 Tr 72 640 Td (plain) Tj ET ",
    ];
    let rows = Case::new(&page(&content.concat())).read().unwrap();
    assert_eq!(texts(&rows), ["both", "outline", "plain"]);
}

#[test]
fn a_composite_font_is_read_beside_a_simple_one() {
    // Codes of two bytes, of which 0x0141 is beyond what a simple font has.
    let map = "/CIDInit/ProcSet findresource begin 12 dict begin begincmap /CMapName/X def /CMapType 2 def 1 begincodespacerange <0000> <FFFF> endcodespacerange 5 beginbfchar <0141> <00C9> <0142> <0074> <0143> <FB03> <0144> <FB06> <0145> <00BD> endbfchar endcmap end end";
    let fonts = format!(
        "{HELVETICA}/F2<</Type/Font/Subtype/Type0/BaseFont/Arial/Encoding/Identity-H/ToUnicode 3 0 R/DescendantFonts[<</Type/Font/Subtype/CIDFontType2/BaseFont/Arial/CIDSystemInfo<</Registry(Adobe)/Ordering(Identity)/Supplement 0>>/DW 600/FontDescriptor<</Type/FontDescriptor/FontName/Arial/Flags 32/Ascent 900/Descent -200>>>>]>>"
    );
    let content = format!(
        "{}BT /F2 10 Tf 72 692 Td <01410142> Tj ET",
        at(72, 72, "Hi")
    );
    let bytes = pages(&fonts, &[("", &content)], &[stream("", map)]);
    let rows = Case::new(&bytes).read().unwrap();
    assert_eq!(texts(&rows), ["Hi", "Ét"]);
    assert_eq!(bbox(&rows[1]), ["72.00", "91.00", "84.00", "102.00"]);
    // Letters that are joined in one glyph are read as letters, and nothing else changes.
    let content = "BT /F2 10 Tf 72 692 Td <014301440145> Tj ET";
    let bytes = pages(&fonts, &[("", content)], &[stream("", map)]);
    assert_eq!(texts(&Case::new(&bytes).read().unwrap()), ["ffist½"]);
}

#[test]
fn a_form_on_the_page_has_fonts_of_its_own() {
    let own = true_type("Calibri", 500, "/Ascent 750/Descent -250");
    let dict = format!("/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Resources<</Font<<{own}>>>>");
    let form = stream(&dict, "BT /F1 10 Tf 72 692 Td (WW) Tj ET");
    let bytes = pages(HELVETICA, &[("", "/X Do")], &[form]);
    let rows = Case::new(&bytes).read().unwrap();
    assert_eq!(bbox(&rows[0]), ["72.00", "92.50", "82.00", "102.50"]);
}

#[test]
fn a_glyph_drawn_by_the_file_is_as_tall_as_its_font_says() {
    // One unit of this font is a hundredth of its size.
    let font = "/F1<</Type/Font/Subtype/Type3/FontBBox[0 -20 100 80]/FontMatrix[0.01 0 0 0.01 0 0]/FirstChar 65/LastChar 65/Widths[50]/Encoding<</Differences[65/A]>>/CharProcs<</A 3 0 R>>>>";
    let glyph = stream("", "50 0 d0 0 0 40 70 re f");
    let content = "BT /F1 10 Tf 72 692 Td (AA) Tj ET";
    let rows = Case::new(&pages(font, &[("", content)], &[glyph]))
        .read()
        .unwrap();
    assert_eq!(texts(&rows), ["AA"]);
    assert_eq!(bbox(&rows[0]), ["72.00", "92.00", "82.00", "102.00"]);
}

#[test]
fn a_page_whose_text_would_be_misplaced_is_refused() {
    let hi = at(72, 72, "Hi");
    for (entries, says) in [
        ("/Rotate 90", "rotated"),
        ("/Rotate 45", "rotated"),
        ("/CropBox[10 0 612 792]", "origin"),
        ("/MediaBox[0 5 612 792]", "origin"),
        ("/UserUnit 2", "user unit"),
        ("/CropBox[700 0 800 792]", "visible area"),
    ] {
        let bytes = pages(HELVETICA, &[("", &hi), (entries, &hi)], &[]);
        let case = Case::new(&bytes);
        fails(&case, "UNSUPPORTED_OPERATION", says);
        assert!(case.error().message.contains("page 2"));
    }
    // A full turn, and a box that only cuts off the far edges, change nothing.
    let bytes = pages(HELVETICA, &[("/Rotate 360/CropBox[0 0 600 792]", &hi)], &[]);
    assert_eq!(texts(&Case::new(&bytes).read().unwrap()), ["Hi"]);
}

#[test]
fn a_broken_file_is_not_read_as_an_empty_one() {
    fails(&Case::new(b"this is no PDF"), "INVALID_PDF", "PDF");
    // Text that is deflated without being made smaller. The first byte says whether it ends.
    let secret = at(72, 72, "secret");
    let deflated = |ends: u8| {
        let length = secret.len() as u16;
        let sizes = [length.to_le_bytes(), (!length).to_le_bytes()].concat();
        let bytes = [&[0x78, 0x01, ends], &sizes[..], secret.as_bytes()].concat();
        bytes.iter().map(|byte| *byte as char).collect::<String>()
    };
    let document = |content: &str| {
        Case::new(&file(&[
            "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
            "<</Type/Pages/Kids[3 0 R]/Count 1/MediaBox[0 0 612 792]>>".to_owned(),
            format!("<</Type/Page/Parent 2 0 R/Contents 4 0 R/Resources<</Font<<{HELVETICA}>>>>>>"),
            stream("/Filter/FlateDecode", content),
        ]))
    };
    assert_eq!(texts(&document(&deflated(1)).read().unwrap()), ["secret"]);
    for broken in [&deflated(0), "a secret that is not compressed"] {
        let case = document(broken);
        fails(&case, "INVALID_PDF", "page 1");
        assert!(!format!("{:?}", case.error()).contains("secret"));
    }
}

/// Lines of one document, each with a rate from a second, notes from a third, and an
/// output of its own for the words of the second in two months.
fn joined(evidence: Evidence) -> Case {
    let mut case = Case::new(&page(&[at(72, 72, "aa"), at(72, 100, "bb")].concat()));
    let source = |id: &str| {
        json!({"id":id,"identity":["page","word_id"],"grain":["page","word_id"],
            "projection":{"fields":{
                "page": field("page", "int64", false),
                "word_id": field("/word_id", "int64", false),
                "item": field("text", "string", false)}}})
    };
    let related = |to: &str, cardinality: &str| {
        json!({"id":format!("to_{to}"),"from":"words","to":to,"from_keys":["item"],"to_keys":["item"],
            "cardinality":cardinality})
    };
    let item = |source: &str, path: &[&str]| json!({"op":"field","source":source,"field":"item","path":path});
    case.recipe = recipe(json!({
        "format_version":"0.1","name":"joined","required_capabilities":["population"],
        "sources":[source("words"), source("rates"), source("notes")],
        "populations":[{"id":"months","recipients":"rates",
            "period":{"field":"month","calendar":"month","values":["2026-01","2026-02"]}}],
        "relationships":[related("rates", "many_to_one"), related("notes", "one_to_many")],
        "outputs":[
            {"id":"lines","anchor":"words","columns":[
                {"name":"rate","expr":item("rates", &["to_rates"])},
                {"name":"notes","expr":{"op":"aggregate","relationship":"to_notes","function":"count_records"}}]},
            {"id":"monthly","anchor":"months","columns":[
                {"name":"item","expr":item("months", &[])}]}]
    }));
    case.policy.evidence = evidence;
    let root = case.dir.path().canonicalize().unwrap();
    // The first line has two rates, and the second none.
    let rates = [at(72, 72, "aa"), at(200, 72, "aa")].concat();
    for (id, content) in [("rates", rates), ("notes", at(72, 72, "aa bb"))] {
        let path = root.join(format!("{id}.pdf"));
        std::fs::write(&path, page(&content)).unwrap();
        case.bindings.insert(id.into(), binding(&path));
    }
    case
}

/// `field_locations` of a word of two letters `a` at `x` in Helvetica of 12 points, 72
/// points from the top. Each is 0.556 wide.
fn places(x: f64, width: f64) -> Json {
    let edge = |value: f64| format!("{value:.2}");
    let place =
        json!([{"page":1,"bbox":[edge(x), "63.38", edge(x + width), "74.48"],"origin":"native"}]);
    json!({"item":place, "page":place, "word_id":place})
}

#[test]
fn evidence_says_where_each_field_is_on_its_page() {
    let aa = 2.0 * 0.556 * 12.0;
    for evidence in [Evidence::Problems, Evidence::Full, Evidence::FullCompact] {
        let report = joined(evidence).run();
        assert_eq!(
            report.status.as_str(),
            "succeeded_with_unresolved",
            "{:?}",
            report.diagnostics
        );
        let of = |output: &str| {
            let records = report.evidence.iter();
            records
                .filter(|record| record["output"] == output)
                .collect::<Vec<_>>()
        };
        let first = of("lines")[0];
        assert_eq!(first["field_locations"], places(72.0, aa));
        let candidates = &first["relationships"][0]["candidates"];
        let whole = |at: usize| &candidates[at]["field_locations"];
        if evidence == Evidence::FullCompact {
            assert_eq!(*whole(0), Json::Null);
        } else {
            assert_eq!(*whole(0), places(72.0, aa));
            assert_eq!(*whole(1), places(200.0, aa));
        }
        assert_eq!(report.candidate_evidence.len(), 2);
        assert_eq!(
            report.candidate_evidence[1]["field_locations"],
            places(200.0, aa)
        );
        assert_eq!(
            report.detail_evidence[0]["field_locations"],
            places(72.0, aa)
        );
        // Members of a population are where their recipient is.
        if evidence != Evidence::Problems {
            assert_eq!(of("monthly").len(), 4);
            assert_eq!(of("monthly")[3]["field_locations"], places(200.0, aa));
        }
    }
}

#[test]
fn a_binding_can_leave_the_places_out() {
    let mut case = joined(Evidence::Full);
    for binding in case.bindings.values_mut() {
        binding.settings.insert("field_bboxes".into(), json!(false));
    }
    let report = case.run();
    assert!(!report.evidence.is_empty());
    let all = [
        &report.evidence,
        &report.candidate_evidence,
        &report.detail_evidence,
    ];
    assert!(!json!(all).to_string().contains("field_locations"));
    // The records themselves say where they are.
    assert_eq!(report.evidence[0]["source"]["location"], "page:1 word:1");
}

#[test]
fn places_count_toward_the_memory_a_run_may_keep() {
    let content: String = (0..60)
        .map(|line| at(72, 30 + 12 * line, "a b c d e f g h"))
        .collect();
    let bytes = page(&content);
    let fits = |bboxes: bool, bytes_kept: usize| {
        let mut case = Case::new(&bytes).setting("field_bboxes", json!(bboxes));
        case.policy.limits.retained_bytes = bytes_kept;
        case.read()
            .map_err(|error| assert_eq!(error.code, "RESOURCE_LIMIT", "{error:?}"))
            .is_ok()
    };
    let least = |bboxes: bool| {
        let (mut low, mut high) = (0, 1 << 24);
        while low + 1 < high {
            let middle = (low + high) / 2;
            if fits(bboxes, middle) {
                high = middle
            } else {
                low = middle
            }
        }
        high
    };
    let (without, with) = (least(false), least(true));
    // A page and four edges for each of the words.
    assert!(with >= without + 480 * 20, "{without} {with}");
}

#[test]
fn a_bundle_keeps_the_places_in_every_format() {
    let case = joined(Evidence::Full);
    let report = case.run();
    let never = AtomicBool::new(false);
    let mut contents = Vec::new();
    for (name, format) in [
        ("csv", BundleFormat::Csv),
        ("parquet", BundleFormat::Parquet),
        ("arrow", BundleFormat::Arrow),
    ] {
        let to = case.dir.path().canonicalize().unwrap().join(name);
        let written = ExecutionContext::default().run_bundle_with_format(
            &case.recipe,
            &case.bindings,
            &case.policy,
            &to,
            format,
            &never,
        );
        assert_eq!(written.status, report.status, "{:?}", written.diagnostics);
        contents.push(read_bundle(&to).unwrap());
    }
    assert!(contents.iter().all(|content| *content == contents[0]));
    let kept = [
        &report.evidence,
        &report.candidate_evidence,
        &report.detail_evidence,
    ];
    for (table, records) in ["_evidence", "_candidate_evidence", "_detail_evidence"]
        .iter()
        .zip(kept)
    {
        let written: Vec<Json> = contents[0][*table]
            .iter()
            .map(|row| match &row["record_json"] {
                Value::String { value } => serde_json::from_str(value).unwrap(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(written, *records);
        assert!(
            records
                .iter()
                .all(|record| record["field_locations"].is_object())
        );
    }
}

#[test]
fn a_run_names_the_format_and_the_file_it_read() {
    let bytes = page(&at(72, 72, "Hi"));
    let (case, bare) = (
        Case::new(&bytes),
        Case::new(&bytes).setting("field_bboxes", json!(false)),
    );
    let (first, second) = (case.run(), bare.run());
    let reference = |report: &RunReport| report.evidence[0]["source"].clone();
    // What a binding says is part of what its records are called.
    assert_eq!(
        reference(&first)["fingerprint"],
        reference(&second)["fingerprint"]
    );
    assert_ne!(reference(&first)["binding"], reference(&second)["binding"]);
    assert_eq!(
        first.manifest["recipe_hash"],
        second.manifest["recipe_hash"]
    );
    let read = &first.manifest["sources"]["words"];
    let formats = json!({"field_bboxes":true,"mode":"words","ocr":"never","units":"points"});
    assert_eq!(read["formats"], formats);
    assert_eq!(read["bytes_read"], bytes.len());
    let digest = sha2::Sha256::digest(&bytes);
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(read["fingerprint"], digest);
    assert_eq!(reference(&first)["fingerprint"], digest);
}

#[test]
fn a_cancelled_or_limited_read_stops() {
    let bytes = page(&at(72, 72, "one two three"));
    let case = Case::new(&bytes);
    let stopped = ExecutionContext::default().run(
        &case.recipe,
        &case.bindings,
        &case.policy,
        &AtomicBool::new(true),
    );
    assert_eq!(stopped.status.as_str(), "cancelled");
    let limited = |set: fn(&mut Limits)| {
        let mut case = Case::new(&bytes);
        set(&mut case.policy.limits);
        case.run()
            .diagnostics
            .first()
            .map(|error| error.code.clone())
    };
    let over = Some("RESOURCE_LIMIT".to_owned());
    assert_eq!(limited(|limits| limits.field_bytes = 4), over);
    assert_eq!(limited(|limits| limits.anchor_rows = 2), over);
    assert_eq!(limited(|limits| limits.input_bytes = 100), over);
    assert_eq!(
        limited(|limits| (limits.field_bytes, limits.anchor_rows) = (5, 3)),
        None
    );
}

#[test]
fn a_raised_digit_is_on_the_line_of_its_word_and_not_part_of_it() {
    let raised = [
        at(72, 90, "above"),
        "BT /F1 12 Tf 72 692 Td (12.50) Tj /F1 6 Tf 4 Ts (2) Tj 0 Ts ET ".into(),
        // One that stands by itself.
        "BT /F1 6 Tf 212 696 Td (2) Tj ET ".into(),
        at(220, 100, "note"),
        // Small text close below large text is a line of its own.
        "BT /F1 24 Tf 72 640 Td (Large) Tj ET BT /F1 8 Tf 72 630 Td (small) Tj ET ".into(),
    ];
    let rows = Case::new(&page(&raised.concat())).read().unwrap();
    assert_eq!(
        texts(&rows),
        ["above", "12.50", "2", "2", "note", "Large", "small"]
    );
    let lines: Vec<_> = rows.iter().map(|row| text(row, "line_id")).collect();
    assert_eq!(lines, ["1", "2", "2", "2", "2", "3", "4"]);
}

#[test]
fn a_word_does_not_depend_on_when_its_letters_are_drawn() {
    // `T` is 0.611 wide, so `o` starts right after it.
    let apart = [
        at(72, 72, "T"),
        at(72, 200, "x"),
        "BT /F1 12 Tf 79.33 720 Td (o) Tj ET ".into(),
    ];
    let rows = Case::new(&page(&apart.concat())).read().unwrap();
    assert_eq!(texts(&rows), ["To", "x"]);
    // Labels that overlap a little are not one number.
    let labels = [
        at(72, 72, "355"),
        at(200, 200, "x"),
        "BT /F1 12 Tf 90 720 Td (375) Tj ET ".into(),
    ];
    let rows = Case::new(&page(&labels.concat())).read().unwrap();
    assert_eq!(texts(&rows), ["355", "375", "x"]);
    // Text is made bold by drawing it again a little further on.
    let again = |x: f64, text: &str| format!("BT /F1 12 Tf {x} 720 Td ({text}) Tj ET ");
    let bold = [again(72.0, "all book"), again(72.3, "all book")].concat();
    let rows = Case::new(&page(&bold)).read().unwrap();
    assert_eq!(texts(&rows), ["all", "book"]);
    // Letters of another size are no copies, wherever they are.
    let sizes = [at(144, 200, "e"), "BT /F1 6 Tf 72 692 Td (e) Tj ET ".into()];
    let rows = Case::new(&page(&sizes.concat())).read().unwrap();
    assert_eq!(texts(&rows), ["e", "e"]);
}

#[test]
fn text_beside_the_page_is_not_read() {
    let content = [
        at(72, 72, "in"),
        at(605, 72, "out"),
        at(72, 900, "below"),
        at(596, 100, "edge"),
    ];
    let bytes = pages(
        HELVETICA,
        &[("/CropBox[0 0 600 792]", &content.concat())],
        &[],
    );
    assert_eq!(texts(&Case::new(&bytes).read().unwrap()), ["in", "e"]);
}

#[test]
fn text_in_one_of_two_fonts_that_look_alike_is_as_tall_as_the_taller() {
    let of_page = true_type("Calibri", 500, "/Ascent 750/Descent -250");
    let of_form = true_type("Calibri", 500, "/Ascent 900/Descent -300");
    let dict =
        format!("/Type/XObject/Subtype/Form/BBox[0 0 612 792]/Resources<</Font<<{of_form}>>>>");
    let form = stream(&dict, "BT /F1 10 Tf 72 692 Td (WW) Tj ET");
    let bytes = pages(&of_page, &[("", "/X Do")], &[form]);
    let rows = Case::new(&bytes).read().unwrap();
    assert_eq!(bbox(&rows[0]), ["72.00", "91.00", "82.00", "103.00"]);
}

#[test]
fn a_file_that_is_cut_off_never_loses_words_silently() {
    let (one, two) = (at(72, 72, "one"), at(72, 72, "two"));
    let whole = pages(HELVETICA, &[("", &one), ("", &two)], &[]);
    // The same with its catalog and list of pages at the end, as many programs write it.
    let last = file_from(
        &[
            format!("<</Type/Page/Parent 5 0 R/Contents 2 0 R/Resources<</Font<<{HELVETICA}>>>>>>"),
            stream("", &one),
            format!("<</Type/Page/Parent 5 0 R/Contents 4 0 R/Resources<</Font<<{HELVETICA}>>>>>>"),
            stream("", &two),
            "<</Type/Pages/Kids[1 0 R 3 0 R]/Count 2/MediaBox[0 0 612 792]>>".into(),
            "<</Type/Catalog/Pages 5 0 R>>".into(),
        ],
        6,
    );
    let mut lost = Vec::new();
    for bytes in [&whole, &last] {
        assert_eq!(texts(&Case::new(bytes).read().unwrap()), ["one", "two"]);
        for end in 0..bytes.len() {
            match Case::new(&bytes[..end]).read() {
                Ok(rows) if texts(&rows) != ["one", "two"] => lost.push((end, rows.len())),
                Ok(_) => {}
                Err(error) => assert_eq!(error.code, "INVALID_PDF", "{end}: {error:?}"),
            }
        }
    }
    assert_eq!(lost, []);
}
