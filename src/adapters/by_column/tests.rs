//! A source read by column is what reading it record by record gives, or it is given up.
mod arrays;
mod databases;
mod sheets;

use super::super::{
    SourceRead,
    materialize::{Kept, read_all},
    reader_cases::{
        CSV, Case, KINDS, NOT_UTF8, Random, Style, Writer, case, field, flat, nested, workbooks,
    },
};
use super::*;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::AtomicBool;

/// So small that a few records are split over several threads.
const SMALL: Sizes = Sizes {
    thread: 1,
    whole: 600,
    together: 600,
    part: 90,
    sample: 60,
};

/// What can be compared of a source's read, however it was made.
fn described(read: &SourceRead) -> serde_json::Value {
    let mut read = serde_json::json!(read);
    for volatile in ["access_us", "parse_us"] {
        read.as_object_mut().unwrap().remove(volatile);
    }
    read
}

/// Read `case` both ways, and give how many sources were read by column. None when the
/// case has an error.
fn compare(case: &Case, policy: &Policy, threads: usize) -> Option<usize> {
    let files = case.files.iter().map(|text| {
        let mut bytes = Vec::new();
        for (nth, piece) in text.split(NOT_UTF8).enumerate() {
            bytes.extend((nth > 0).then_some(0xff));
            match case.settings["encoding"].as_str() {
                Some("utf-16le") => bytes.extend(piece.encode_utf16().flat_map(u16::to_le_bytes)),
                Some(_) => bytes.extend(&*encoding_rs::WINDOWS_1252.encode(piece).0),
                None => bytes.extend(piece.as_bytes()),
            }
        }
        match case.adapter {
            Adapter::Xlsx => workbooks::workbook(&bytes),
            _ => bytes,
        }
    });
    let files: Vec<_> = files.collect();
    let written = (case.adapter, &case.settings);
    compare_files(&case.sources, written, &files, policy, threads)
}

/// [`compare`] for `files` that are written as an adapter with some settings reads them.
fn compare_files(
    sources: &[serde_json::Value],
    (adapter, settings): (Adapter, &serde_json::Value),
    files: &[Vec<u8>],
    policy: &Policy,
    threads: usize,
) -> Option<usize> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let in_memory = adapter == Adapter::Json && files.iter().map(Vec::len).sum::<usize>() % 3 == 0;
    let paths = files.iter().enumerate().map(|(at, bytes)| {
        if in_memory {
            return SourceFile::from(Document::new(bytes.clone()));
        }
        let path = root.join(format!("{at}.data"));
        std::fs::write(&path, bytes).unwrap();
        SourceFile::from(path)
    });
    let paths: Vec<_> = paths.collect();
    // The text of a file whose reading went wrong.
    let shown = || files.iter().map(|file| String::from_utf8_lossy(file));
    let shown = || shown().collect::<Vec<_>>();
    let recipe: Recipe = serde_json::from_value(serde_json::json!({
        "format_version": "0.1", "name": "case", "sources": sources, "outputs": [],
    }))
    .unwrap();
    let binding = Binding {
        path: SourceFiles::try_from(paths).unwrap(),
        adapter,
        settings: serde_json::from_value(settings.clone()).unwrap(),
    };
    let sources = recipe.sources.iter().map(|source| {
        let mut binding = binding.clone();
        if adapter == Adapter::Sqlite {
            // Each source reads the table with its name.
            let table = source.id.as_str().into();
            binding.settings.insert("table".into(), table);
        }
        (source.id.clone(), binding)
    });
    let bindings: Bindings = sources.collect();
    let policy = Policy {
        allowed_read_roots: vec![root],
        ..policy.clone()
    };
    let plan = crate::placement::plan(&recipe, &bindings, &policy).unwrap();
    let run = SourceReader {
        cloud: &crate::adapters::files::CloudInputs::default(),
        recipe: &recipe,
        bindings: &bindings,
        policy: &policy,
        plan: &plan,
        snapshots: &BTreeMap::new(),
        json: &BTreeMap::new(),
        cancel: &AtomicBool::new(false),
    };
    let hashing = Hashing::new(threads - 1);
    let mut by_column = read(&run, threads, SMALL, &hashing);
    for load in by_column.values_mut() {
        load.read.settle(&load.late);
    }
    let read_all = AssertUnwindSafe(|| read_all(&run, BTreeMap::new()));
    let by_record = match catch_unwind(read_all) {
        // The libraries that decode such files panic for some that are broken.
        Err(_) if matches!(adapter, Adapter::Parquet | Adapter::Arrow) => {
            assert!(by_column.is_empty());
            return None;
        }
        by_record => by_record.unwrap_or_else(|panic| resume_unwind(panic)),
    };
    let expected: Kept = match by_record {
        Ok(kept) => kept,
        Err(error) => {
            // The source that the error names cannot have been read.
            let at_fault = |id: &String| {
                let subject = error.subject.as_deref().unwrap_or_default();
                subject.ends_with(id.as_str())
            };
            assert!(!by_column.keys().any(at_fault), "{error:?}\n{:?}", shown());
            return None;
        }
    };
    for (id, load) in &by_column {
        let rows = &expected.rows[id];
        assert_eq!(described(&load.read), described(&expected.reads[id]));
        assert_eq!(load.rows.len(), rows.len(), "{id}");
        for (found, expected) in load.rows.iter().zip(rows.iter()) {
            assert_eq!(found.reference(), expected.reference(), "{:?}", shown());
            assert_eq!(found.location(), expected.location());
            assert_eq!(
                serde_json::json!(found.row()),
                serde_json::json!(expected.row())
            );
        }
    }
    Some(by_column.len())
}

#[test]
fn records_read_by_column_are_those_read_one_by_one() {
    let policy = Policy::default();
    std::thread::scope(|scope| {
        for kind in 0..KINDS {
            let policy = &policy;
            scope.spawn(move || {
                let (mut read, mut sources, mut given_up) = (0, 0, 0);
                for seed in 0..220u64 {
                    // Mostly plain, then with what is unusual, then also with what is wrong.
                    let style = match seed % 4 {
                        0 => Style {
                            odd: usize::MAX,
                            wrong: usize::MAX,
                        },
                        1 => Style {
                            odd: 40,
                            wrong: usize::MAX,
                        },
                        2 => Style {
                            odd: 8,
                            wrong: usize::MAX,
                        },
                        _ => Style {
                            odd: 30,
                            wrong: 400,
                        },
                    };
                    let mut writer = Writer {
                        random: Random((seed + 1) * 7919 + kind as u64 * 104_729),
                        style,
                        text: String::new(),
                    };
                    (0..3).for_each(|_| _ = writer.random.next());
                    let case = case(kind, &mut writer);
                    let threads = [1, 3][seed as usize / 4 % 2];
                    let count = compare(&case, policy, threads);
                    let Some(count) = count else { continue };
                    if seed % 4 == 0 {
                        assert_eq!(count, case.sources.len(), "{:?}", case.files);
                    }
                    if kind >= CSV && seed % 4 == 1 {
                        given_up += usize::from(count == 0);
                    }
                    read += count;
                    sources += case.sources.len();
                }
                // Unusual documents are read here too, not only plain ones.
                assert!(read * 10 > sources * 7, "kind {kind}: {read} of {sources}");
                // Among what is allowed, a sheet whose stored results may be old is given up.
                assert!(given_up < 12, "kind {kind}: {given_up} given up");
            });
        }
    });
}

#[test]
fn an_object_with_a_key_for_every_record_is_read() {
    let file = |first: usize| {
        let keys = (first..first + 20_000).map(|id| format!("\"key {id}\":[{id}]"));
        let keys: Vec<_> = keys.collect();
        let id = first + 1;
        format!(
            "{{\"by id\":{{{}}},\"rows\":[{{\"id\":{id}}}]}}",
            keys.join(",")
        )
    };
    let case = Case {
        sources: vec![flat("flat", Some("/rows"))],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: (0..4).map(|nth| file(nth * 20_000)).collect(),
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), threads);
        assert_eq!(read, Some(1));
    }
}

#[test]
fn a_repeated_key_is_found_however_it_is_written() {
    let ways = ["\"x\":", "\"x\" :", "\"x\": ", "\"\\u0078\":"];
    // Records that teach a reader every way to write the key, before another and after it.
    let known = ways.iter().enumerate().flat_map(|(at, key)| {
        [
            format!("{{\"id\":\"{at}\",{key}1,\"y\":2}}"),
            format!("{{\"id\":\"{at}, last\",\"y\":2,{key}1}}"),
        ]
    });
    let known: Vec<String> = known.collect();
    let count = |records: &[String]| {
        let case = Case {
            sources: vec![serde_json::json!({
                "id": "flat", "identity": ["id"], "grain": ["id"],
                "projection": {"array": "", "fields": {
                    "id": {"path": "/id", "data_type": {"kind": "string"}},
                }},
            })],
            adapter: Adapter::Json,
            settings: serde_json::json!({}),
            files: vec![format!("[{}]", records.join(","))],
        };
        compare(&case, &Policy::default(), 1)
    };
    for before in 1..=known.len() {
        assert_eq!(count(&known[..before]), Some(1), "{:?}", &known[..before]);
    }
    for first in ways {
        for second in ways {
            for between in ["", "\"y\":1,"] {
                let twice = format!("{{\"id\":\"twice\",{first}1,{between}{second}2}}");
                for before in 0..=known.len() {
                    let mut records = known[..before].to_vec();
                    records.push(twice.clone());
                    assert_eq!(count(&records), None, "{records:?}");
                }
            }
        }
    }
}

#[test]
fn a_field_that_a_shorter_file_lacks_is_missing_there() {
    // In the first file the values stand further on than the other file is long.
    let long = "x".repeat(3000);
    let group = |id: usize, what: &str| {
        format!("{{\"unread\":\"{long}\",\"id\":{id},{what}\"items\":[{{\"n\":1}},{{\"n\":2}}]}}")
    };
    let short = |rows: &str| format!("{{\"rows\":[{rows}]}}");
    let mut nested = nested("nested", "/rows");
    nested["projection"]["each"] = serde_json::json!([
        {"path": "/items", "inherit": ["part", "kind"]}
    ]);
    let fields = nested["projection"]["fields"].as_object_mut().unwrap();
    fields.remove("group");
    fields.insert(
        "title".into(),
        serde_json::json!(
            {"path": "/meta/title", "data_type": {"kind": "string"}, "nullable": true, "header": true}
        ),
    );
    let first = format!(
        "{{\"rows\":[{}],\"meta\":{{\"title\":\"known\"}}}}",
        group(1, "\"what\":{\"kind\":\"known\"},")
    );
    let case = Case {
        sources: vec![nested],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: vec![
            first,
            short("{\"id\":2,\"items\":[{\"n\":1}]}"),
            short("{\"id\":3,\"items\":[{\"n\":1},{\"n\":2}]}"),
        ],
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), threads);
        assert_eq!(read, Some(1));
    }
}

#[test]
fn a_part_that_starts_inside_an_element_is_read_again() {
    // Every nested record starts with the keys that the record around it starts with.
    let id = serde_json::json!({"path": "/id", "data_type": {"kind": "int64"}});
    let outer = serde_json::json!({
        "id": "outer", "identity": ["id"], "grain": ["id"],
        "projection": {"array": "", "fields": {"id": id, "name": field("/name", "string")}},
    });
    let inner = serde_json::json!({
        "id": "inner", "identity": ["around", "id"], "grain": ["around", "id"],
        "projection": {
            "array": "",
            "each": [{"path": "/parts", "inherit": ["around"]}],
            "fields": {"around": id, "id": id, "name": field("/name", "string")},
        },
    });
    let element = |id: usize| {
        let parts = (0..id % 7).map(|n| format!("{{\"id\":{n},\"name\":\"part {n}\"}}"));
        let parts = parts.collect::<Vec<_>>().join(",");
        format!("{{\"id\":{id},\"name\":\"whole {id}\",\"parts\":[{parts}]}}")
    };
    let elements: Vec<_> = (0..60).map(element).collect();
    let case = Case {
        sources: vec![outer, inner],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: vec![format!("[{}]", elements.join(","))],
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), threads);
        assert_eq!(read, Some(2));
    }
}

#[test]
fn a_nested_record_without_any_value_is_a_record() {
    let mut source = nested("nested", "");
    // The record around it identifies it.
    source["identity"] = serde_json::json!(["part"]);
    source["grain"] = serde_json::json!(["part"]);
    source["projection"]["each"] = serde_json::json!([{"path": "/items", "inherit": ["part"]}]);
    source["projection"]["fields"] = serde_json::json!({
        "part": field("/id", "int64"), "n": field("/n", "int64"), "value": field("/value", "decimal"),
    });
    let files = [
        r#"[{"id":1,"items":[{}]},{"id":2,"items":[{"n":1}]},{"id":3,"items":[]}]"#,
        r#"[{"id":4,"items":[{"value":1.5}]},{"items":[{ }],"id":5},{"id":6,"items":[{}]}]"#,
    ];
    let case = Case {
        sources: vec![source],
        adapter: Adapter::Json,
        settings: serde_json::json!({}),
        files: files.map(String::from).into(),
    };
    for threads in [1, 3] {
        let read = compare(&case, &Policy::default(), threads);
        assert_eq!(read, Some(1));
    }
}
