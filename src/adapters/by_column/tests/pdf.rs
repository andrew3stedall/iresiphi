//! Each PDF of a run is opened once and each of its pages is read once, however many sources read
//! the file and on however many threads.
use super::super::pdf::counted;
use super::*;

#[path = "../../../../tests/support/pdf_bytes.rs"]
mod support;

/// Only one test may read files at a time, as one counts them.
static ONE: Mutex<()> = Mutex::new(());

/// Sources that each read some of the files in a mode.
type Sources<'a> = [(&'a str, &'a [usize])];

/// The entries and the content of a page of a file.
type Content<'a> = &'a dyn Fn(usize, usize) -> (&'static str, String);

/// Read `sources` of files with so many pages on `threads` threads: what all of them have, or
/// what is wrong first.
fn read_files(
    (files, content): (&[usize], Content<'_>),
    sources: &Sources<'_>,
    limits: &Limits,
    threads: usize,
) -> std::result::Result<serde_json::Value, String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = |file: usize| root.join(format!("{file}.pdf"));
    for (file, pages) in files.iter().enumerate() {
        let contents: Vec<_> = (0..*pages).map(|page| content(file, page)).collect();
        let pages: Vec<_> = contents.iter().map(|one| (one.0, one.1.as_str())).collect();
        std::fs::write(path(file), support::pages(support::HELVETICA, &pages, &[])).unwrap();
    }
    let id = |at: usize| format!("source{at}");
    let documents = (0..sources.len()).map(|at| {
        let fields = serde_json::json!({
            "text": support::field("text", "string", false),
            "x0": support::field("x0", "decimal", false),
        });
        serde_json::json!({"id": id(at), "projection": {"fields": fields},
            "identity": ["text"], "grain": ["text"]})
    });
    let recipe: Recipe = serde_json::from_value(serde_json::json!({
        "format_version": "0.1", "name": "files",
        "sources": documents.collect::<Vec<_>>(), "outputs": [],
    }))
    .unwrap();
    let bindings = sources.iter().enumerate().map(|(at, (mode, read))| {
        let paths: Vec<_> = read
            .iter()
            .map(|file| SourceFile::from(path(*file)))
            .collect();
        let settings = serde_json::json!({"mode": mode, "ocr": "never"});
        let binding = Binding {
            path: SourceFiles::try_from(paths).unwrap(),
            adapter: Adapter::Pdf,
            settings: serde_json::from_value(settings).unwrap(),
        };
        (id(at), binding)
    });
    let bindings: Bindings = bindings.collect();
    let policy = Policy {
        allowed_read_roots: vec![root.clone()],
        limits: limits.clone(),
        ..Policy::default()
    };
    let plan = crate::placement::plan(&recipe, &bindings, &policy).unwrap();
    let run = SourceReader {
        cloud: &crate::adapters::files::CloudInputs::default(),
        recipe: &recipe,
        bindings: &bindings,
        policy: &policy,
        plan: &plan,
        cancel: &AtomicBool::new(false),
    };
    let done = read(&run, threads, Sizes::of_run(), &Hashing::new(threads - 1));
    let said = |error: Error| format!("{:?} {} {}", error.subject, error.code, error.message);
    let mut kept = read_all(&run, done).map_err(said)?;
    std::mem::take(&mut kept.late).settle(&mut kept.reads);
    let rows = kept.rows.iter().map(|(id, rows)| {
        let rows = rows
            .iter()
            .map(|row| serde_json::json!([row.row(), row.location()]));
        // The folder has another name each time, and so has the binding.
        let mut rows: Vec<_> = rows.collect();
        for row in &mut rows {
            row[0]["reference"]["binding"].take();
        }
        let read = &kept.reads[id];
        let read = serde_json::json!([
            read.rows,
            read.bytes_read,
            read.shared_read,
            read.fingerprint
        ]);
        (id.clone(), serde_json::json!([rows, read]))
    });
    Ok(rows.collect())
}

/// How many files were opened and how many pages were read of them.
fn counts(files: &[usize], sources: &Sources<'_>, threads: usize) -> (usize, usize) {
    counted::FILES.store(0, Ordering::Relaxed);
    counted::PAGES.store(0, Ordering::Relaxed);
    let content = |file, page| ("", support::at(72, 72, &format!("word{file}x{page}")));
    let read = read_files((files, &content), sources, &Limits::default(), threads);
    read.unwrap();
    (
        counted::FILES.load(Ordering::Relaxed),
        counted::PAGES.load(Ordering::Relaxed),
    )
}

#[test]
fn a_file_that_several_sources_read_is_read_once() {
    let _one = lock(&ONE);
    let modes: [(&str, &[usize]); 3] = [("words", &[0]), ("lines", &[0]), ("blocks", &[0])];
    for threads in [1, 4] {
        assert_eq!(counts(&[3], &modes, threads), (1, 3));
        assert_eq!(counts(&[30], &modes, threads), (1, 30));
        // Lists that have only some files in common, and in another order.
        let lists: [(&str, &[usize]); 3] =
            [("words", &[0, 1]), ("lines", &[1, 2]), ("words", &[2, 0])];
        assert_eq!(counts(&[2, 3, 1], &lists, threads), (3, 6));
    }
}

#[test]
fn threads_change_neither_what_is_read_nor_what_is_wrong_first() {
    let _one = lock(&ONE);
    let sources: [(&str, &[usize]); 4] = [
        ("words", &[0, 1]),
        ("lines", &[1, 2]),
        ("blocks", &[2, 0]),
        ("words", &[1]),
    ];
    let files = [20, 45, 9];
    let word = |file: usize, page: usize| format!("word{file}x{page} other{file}x{page}");
    let fine = |file: usize, page: usize| ("", support::at(72, 72, &word(file, page)));
    // A page cannot be turned like this.
    let bad_at = |bad: &'static [(usize, usize)]| {
        move |file: usize, page: usize| match bad.contains(&(file, page)) {
            true => ("/Rotate 45", String::new()),
            false => fine(file, page),
        }
    };
    let long_at = |file: usize, page: usize| match (file, page) {
        (1, 30) => ("", support::at(72, 72, &"long".repeat(20))),
        (1, 40) => ("/Rotate 45", String::new()),
        _ => fine(file, page),
    };
    let (early, late) = (bad_at(&[(1, 17), (1, 33), (2, 0)]), bad_at(&[(2, 8)]));
    let contents: [(&str, Content<'_>); 4] = [
        ("fine", &fine),
        ("early", &early),
        ("late", &late),
        ("long", &long_at),
    ];
    let usual = Limits::default();
    let limits = [
        usual.clone(),
        Limits {
            field_bytes: 40,
            ..usual.clone()
        },
        Limits {
            lookup_rows: 50,
            ..usual.clone()
        },
        Limits {
            retained_bytes: 6000,
            ..usual.clone()
        },
        Limits {
            input_bytes: 15_000,
            ..usual
        },
    ];
    let mut failed = 0;
    for (name, content) in contents {
        for (at, limits) in limits.iter().enumerate() {
            let alone = read_files((&files, content), &sources, limits, 1);
            failed += usize::from(alone.is_err());
            for threads in [2, 4, 8] {
                let several = read_files((&files, content), &sources, limits, threads);
                assert_eq!(several, alone, "{name}, limits {at}, {threads} threads");
            }
        }
    }
    assert!((8..20).contains(&failed), "{failed} of 20 fail");
}

#[test]
fn threads_do_not_change_which_of_several_limits_is_said() {
    let _one = lock(&ONE);
    let content = |file: usize, page: usize| match (file, page) {
        (0, 8) => ("/Rotate 45", String::new()),
        _ => ("", support::at(72, 72, &format!("word{file}x{page}"))),
    };
    let limits = Limits {
        retained_bytes: 100,
        input_bytes: 6000,
        ..Limits::default()
    };
    let read = |threads| {
        read_files(
            (&[16, 16], &content),
            &[("words", &[0, 1])],
            &limits,
            threads,
        )
    };
    let alone = read(1);
    assert!(alone.is_err());
    for threads in [2, 2, 2, 4, 4, 8] {
        for _ in 0..5 {
            assert_eq!(read(threads), alone, "{threads} threads");
        }
    }
}
