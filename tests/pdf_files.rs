//! Several PDF files that are read as one source, and one file that several sources read: the
//! order of the records, where they are, what counts toward the limits and what is wrong first.
#![cfg(feature = "pdf")]
#[path = "support/pdf.rs"]
mod support;
use iresiphi::adapters::read_sources;
use iresiphi::model::*;
use iresiphi::validation::{DataChecks, explain_bound, validate_bound};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use support::*;

/// A page for each text, which is 72 points from the left and the top.
fn document(texts: &[&str]) -> Vec<u8> {
    let contents: Vec<_> = texts.iter().map(|text| at(72, 72, text)).collect();
    let each: Vec<_> = contents
        .iter()
        .map(|content| ("", content.as_str()))
        .collect();
    pages(HELVETICA, &each, &[])
}

/// The entries of a page whose content cannot be decoded, and that content, as object 3.
const UNREADABLE: &str = "/Contents 3 0 R";
fn unreadable() -> String {
    stream("/Filter/FlateDecode", "a secret that is not compressed")
}

/// A document of `count` pages, where the one at `broken` cannot be read.
fn broken(count: usize, broken: usize) -> Vec<u8> {
    let content = at(72, 72, "fine");
    let entries = |page| if page == broken { UNREADABLE } else { "" };
    let each: Vec<_> = (0..count)
        .map(|page| (entries(page), content.as_str()))
        .collect();
    pages(HELVETICA, &each, &[unreadable()])
}

fn several(files: &[Vec<u8>]) -> Case {
    Case::new(b"never read").files(files)
}

fn all(case: &Case) -> Result<BTreeMap<String, Vec<Row>>> {
    let never = AtomicBool::new(false);
    read_sources(&case.recipe, &case.bindings, &case.policy, &never)
}

fn locations(rows: &[Row]) -> Vec<&str> {
    rows.iter()
        .map(|row| row.reference.location.as_str())
        .collect()
}

#[test]
fn records_come_in_the_order_of_files_and_pages() {
    let case = several(&[document(&["a"]), document(&["b1", "b2"]), page("")]);
    let rows = case.read().unwrap();
    assert_eq!(texts(&rows), ["a", "b1", "b2"]);
    let of = |name| rows.iter().map(|row| text(row, name)).collect::<Vec<_>>();
    assert_eq!(of("file"), ["1", "2", "2"]);
    assert_eq!(of("page"), ["1", "1", "2"]);
    assert_eq!(
        locations(&rows),
        [
            "file:1 page:1 word:1",
            "file:2 page:1 word:1",
            "file:2 page:2 word:1"
        ]
    );
    let report = case.run();
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let of_source = &report.manifest["sources"]["words"];
    let counted = of_source["files"].as_array().unwrap().iter();
    let counted: Vec<_> = counted.map(|file| file["rows"].as_u64().unwrap()).collect();
    assert_eq!(counted, [1, 2, 0]);
    // The places in the evidence are those on the page, whichever file it is in.
    let pages = report.evidence.iter();
    let pages: Vec<_> = pages
        .map(|record| &record["field_locations"]["text"][0]["page"])
        .collect();
    assert_eq!(pages, [1, 1, 2]);
}

#[test]
fn a_list_of_one_file_is_that_file() {
    let bytes = document(&["one", "two"]);
    let rows = several(&[bytes.clone()]).read().unwrap();
    let alone = Case::new(&bytes).read().unwrap();
    assert_eq!(texts(&rows), texts(&alone));
    assert_eq!(locations(&rows), locations(&alone));
    assert_eq!(locations(&rows), ["page:1 word:1", "page:2 word:1"]);
    assert_eq!(text(&rows[1], "file"), "1");
}

#[test]
fn records_of_similar_files_are_told_apart_by_their_file() {
    let mut case = several(&[document(&["same"]), document(&["same"])]);
    assert_eq!(case.run().status.as_str(), "succeeded");
    case.recipe.sources[0].identity.remove(0);
    let report = case.run();
    assert_eq!(report.status.as_str(), "failed");
    assert!(format!("{:?}", report.diagnostics).contains("DUPLICATE_IDENTITY"));
}

#[test]
fn a_list_is_checked_before_a_file_is_read() {
    let files = [b"no PDF".to_vec(), b"nor this".to_vec()];
    let case = several(&files);
    let report = validate_bound(&case.recipe, &case.bindings, &case.policy, DataChecks::None);
    assert!(report.valid, "{:?}", report.checks);
    let explained = explain_bound(&case.recipe, &case.bindings, &case.policy);
    assert!(!explained.to_string().contains("\"code\""), "{explained}");
    let recognizes = several(&files).setting("ocr", json!("auto"));
    assert_eq!(recognizes.error().code, "UNSUPPORTED_OPERATION");
    let mut twice = several(&files);
    let binding = twice.bindings.get_mut("words").unwrap();
    let first = binding.path.first().to_path_buf();
    binding.path = vec![first.clone(), first].try_into().unwrap();
    assert_eq!(twice.error().code, "INVALID_BINDING");
}

#[test]
fn what_is_wrong_with_a_later_file_names_the_file_and_the_page() {
    let files = [document(&["a"]), broken(3, 1), b"no PDF".to_vec()];
    let error = several(&files).error();
    assert_eq!(error.code, "INVALID_PDF", "{error:?}");
    assert!(
        error.message.starts_with("file 2 of 3: page 2: "),
        "{}",
        error.message
    );
    assert!(!format!("{error:?}").contains("secret"));
    let error = several(&[document(&["a"]), b"no PDF".to_vec()]).error();
    assert!(
        error.message.starts_with("file 2 of 2: "),
        "{}",
        error.message
    );
}

#[test]
fn what_is_wrong_first_in_a_file_is_what_is_said() {
    // The content of the first page cannot be read, and the last one has no size.
    let bad = (UNREADABLE, "");
    let flat = ("/MediaBox[0 0 0 0]", "");
    for between in [0, 3, 20] {
        let mut each = vec![bad];
        each.extend(vec![("", ""); between]);
        each.push(flat);
        let error = Case::new(&pages(HELVETICA, &each, &[unreadable()])).error();
        assert!(error.message.starts_with("page 1: "), "{}", error.message);
        each[0] = ("", "");
        let error = Case::new(&pages(HELVETICA, &each, &[unreadable()])).error();
        let last = format!("page {}: ", between + 2);
        assert!(error.message.starts_with(&last), "{}", error.message);
    }
}

/// `words` and `lines` of the same file, which differ in every setting that they may.
fn shared(bytes: &[u8]) -> Case {
    let mut case = several(&[bytes.to_vec()]).with_source("lines", "lines", &[0]);
    let lines = case.bindings.get_mut("lines").unwrap();
    lines.settings.insert("units".into(), json!("normalized"));
    lines.settings.insert("field_bboxes".into(), json!(false));
    case
}

#[test]
fn sources_of_one_file_read_what_each_would_alone() {
    let bytes = document(&["one two", "three"]);
    let case = shared(&bytes);
    let rows = all(&case).unwrap();
    assert_eq!(texts(&rows["words"]), ["one", "two", "three"]);
    assert_eq!(texts(&rows["lines"]), ["one two", "three"]);
    for id in ["words", "lines"] {
        let mut alone = shared(&bytes);
        alone.recipe.sources.retain(|source| source.id == id);
        alone.bindings.retain(|name, _| name == id);
        let alone = all(&alone).unwrap();
        for (row, alone) in rows[id].iter().zip(&alone[id]) {
            // The files are in another folder, which the binding tells.
            assert_eq!(row.fields, alone.fields);
            assert_eq!(row.raw, alone.raw);
            assert_eq!(row.field_locations, alone.field_locations);
            assert_eq!(row.reference.location, alone.reference.location);
        }
        assert_eq!(rows[id].len(), alone[id].len());
    }
    let reads = case.observed();
    assert_eq!(reads["words"].shared_read, ["lines"]);
    assert_eq!(reads["lines"].shared_read, ["words"]);
    for id in ["words", "lines"] {
        assert_eq!(reads[id].bytes_read, bytes.len());
        assert_eq!(reads[id].fingerprint, reads["words"].fingerprint);
    }
    let alone = Case::new(&bytes).observed();
    assert!(alone["words"].shared_read.is_empty());
}

#[test]
fn the_bytes_of_a_shared_file_count_once() {
    let fits = |case: &mut Case, bytes: usize| {
        case.policy.limits.input_bytes = bytes;
        assert!(all(case).is_ok(), "{:?}", all(case).err());
        case.policy.limits.input_bytes = bytes - 1;
        let error = all(case).unwrap_err();
        assert_eq!(error.code, "RESOURCE_LIMIT", "{error:?}");
    };
    let bytes = document(&["one two", "three"]);
    fits(&mut shared(&bytes), bytes.len());
    // Two lists that have only their second file in common, and in another order.
    let files = [
        document(&["a"]),
        document(&["b", "bb"]),
        document(&["c", "cc", "ccc"]),
    ];
    let total = files.iter().map(Vec::len).sum();
    let mut case = several(&files).with_source("lines", "lines", &[2, 1]);
    let words = case.bindings.get_mut("words").unwrap();
    let paths: Vec<_> = words.path.iter().take(2).cloned().collect();
    words.path = paths.try_into().unwrap();
    fits(&mut case, total);
    case.policy.limits.input_bytes = total;
    let rows = all(&case).unwrap();
    assert_eq!(texts(&rows["words"]), ["a", "b", "bb"]);
    assert_eq!(texts(&rows["lines"]), ["c", "cc", "ccc", "b", "bb"]);
    assert_eq!(locations(&rows["lines"])[3], "file:2 page:1 line:1");
}

#[test]
fn a_limit_that_one_source_is_beyond_is_said_of_that_source() {
    let mut case = shared(&document(&["one two", "three"]));
    case.policy.limits.field_bytes = 6;
    let error = all(&case).unwrap_err();
    assert_eq!(error.code, "RESOURCE_LIMIT", "{error:?}");
    assert_eq!(error.subject.as_deref(), Some("source:lines"));
    // What is wrong with the file is said of the first source that reads it.
    let error = all(&shared(&broken(2, 1))).unwrap_err();
    assert_eq!(error.subject.as_deref(), Some("source:words"));
}

/// A document of `count` pages whose table of objects has a wrong place for the content of one
/// of them. A repair finds the last copy of each object, and not the one the table names.
fn misplaced(count: usize, wrong: usize) -> Vec<u8> {
    let new: Vec<_> = (0..count).map(|page| format!("new{page}")).collect();
    let bytes = document(&new.iter().map(String::as_str).collect::<Vec<_>>());
    let text = String::from_utf8(bytes).unwrap();
    let (objects, rest) = text.split_at(text.find("xref\n0").unwrap());
    let number = |page: usize| 3 + 2 * page + 1;
    let copies = (0..count).map(|page| {
        let content = stream("", &at(72, 72, &format!("old{page}")));
        format!("{} 0 obj\n{content}\nendobj\n", number(page))
    });
    let copies: String = copies.collect();
    let mut lines: Vec<_> = rest.lines().map(str::to_owned).collect();
    lines[2 + number(wrong)] = "0000000003 00000 n ".into();
    let table = lines.iter().position(|line| line == "startxref").unwrap() + 1;
    lines[table] = (objects.len() + copies.len()).to_string();
    format!("{objects}{copies}{}", lines.join("\n")).into_bytes()
}

#[test]
fn a_damaged_table_of_objects_gives_the_same_text_every_time() {
    let bytes = misplaced(40, 30);
    let found: Vec<Json> = (0..50)
        .map(|_| match Case::new(&bytes).read() {
            Ok(rows) => json!(texts(&rows)),
            Err(error) => json!(error.message),
        })
        .collect();
    assert_eq!(found[0].as_array().map(Vec::len), Some(40), "{}", found[0]);
    assert!(found.iter().all(|each| *each == found[0]));
}
