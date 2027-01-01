//! A recipe that reads the words of small PDF files, and what a test looks at of them.
#![allow(dead_code)]
use iresiphi::adapters::{SourceRead, read_sources_observed};
use iresiphi::{ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

#[path = "pdf_bytes.rs"]
mod pdf_bytes;
pub use pdf_bytes::*;

/// Every column of words mode, under its own name.
pub fn word_fields() -> Json {
    let mut fields = serde_json::Map::new();
    for (names, kind) in [
        (&["page", "block_id", "line_id", "word_id"][..], "int64"),
        (&["text", "origin"][..], "string"),
        (&["x0", "y0", "x1", "y1"][..], "decimal"),
    ] {
        for name in names {
            fields.insert((*name).into(), field(name, kind, false));
        }
    }
    fields.insert("confidence".into(), field("confidence", "decimal", true));
    fields.into()
}

pub struct Case {
    pub dir: tempfile::TempDir,
    pub recipe: Recipe,
    pub bindings: Bindings,
    pub policy: Policy,
}

impl Case {
    /// A source `words` of `bytes`, and an output with its texts.
    pub fn new(bytes: &[u8]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("input.pdf");
        std::fs::write(&path, bytes).unwrap();
        let recipe = recipe(json!({
            "format_version":"0.1","name":"words",
            "sources":[{"id":"words","projection":{"fields":word_fields()},
                "identity":["page","word_id"],"grain":["page","word_id"]}],
            "outputs":[{"id":"texts","anchor":"words","columns":[
                {"name":"text","expr":{"op":"field","source":"words","field":"text","path":[]}}]}]
        }));
        let bindings = BTreeMap::from([("words".into(), binding(&path))]);
        let policy = Policy {
            allowed_read_roots: vec![root.clone()],
            allowed_output_roots: vec![root],
            evidence: Evidence::Full,
            ..Policy::default()
        };
        Self {
            dir,
            recipe,
            bindings,
            policy,
        }
    }

    /// Read these files in place of the one, in this order. A record is then also told apart by
    /// its file.
    pub fn files(mut self, files: &[Vec<u8>]) -> Self {
        let root = self.dir.path().canonicalize().unwrap();
        let paths = files.iter().enumerate().map(|(at, bytes)| {
            let path = root.join(format!("{at}.pdf"));
            std::fs::write(&path, bytes).unwrap();
            path
        });
        let paths: Vec<_> = paths.collect();
        self.bindings.get_mut("words").unwrap().path = paths.try_into().unwrap();
        let mut document = document(&self.recipe);
        name_files(&mut document["sources"][0]);
        self.recipe = recipe(document);
        self
    }

    /// Add a source that has the files at these places in the list of `words`, and reads each
    /// `mode` of them.
    pub fn with_source(self, id: &str, mode: &str, files: &[usize]) -> Self {
        let mut document = document(&self.recipe);
        let mut source = self::document(&Self::new(b"").mode(mode).recipe)["sources"][0].take();
        name_files(&mut source);
        source["id"] = json!(id);
        document["sources"].as_array_mut().unwrap().push(source);
        let mut own = self.bindings["words"].clone();
        let paths: Vec<_> = own.path.iter().cloned().collect();
        let paths: Vec<_> = files.iter().map(|at| paths[*at].clone()).collect();
        own.path = paths.try_into().unwrap();
        own.settings.insert("mode".into(), json!(mode));
        let mut bindings = self.bindings;
        bindings.insert(id.into(), own);
        Self {
            recipe: recipe(document),
            bindings,
            ..self
        }
    }

    pub fn setting(mut self, key: &str, value: Json) -> Self {
        let binding = self.bindings.get_mut("words").unwrap();
        binding.settings.insert(key.into(), value);
        self
    }

    /// Read each of these, `lines` or `blocks`, in place of each word.
    pub fn mode(self, mode: &str) -> Self {
        let (missing, id): (&[&str], _) = match mode {
            "lines" => (&["word_id"], "line_id"),
            "blocks" => (&["word_id", "line_id"], "block_id"),
            "words" => (&[], "word_id"),
            other => panic!("{other} is no mode"),
        };
        let mut document = document(&self.recipe);
        let source = &mut document["sources"][0];
        for name in missing {
            let fields = source["projection"]["fields"].as_object_mut();
            fields.unwrap().remove(*name);
        }
        source["identity"] = json!(["page", id]);
        source["grain"] = json!(["page", id]);
        let recipe = recipe(document);
        Self { recipe, ..self }.setting("mode", json!(mode))
    }

    pub fn without(mut self, key: &str) -> Self {
        let binding = self.bindings.get_mut("words").unwrap();
        binding.settings.remove(key);
        self
    }

    pub fn run(&self) -> RunReport {
        run(&self.recipe, &self.bindings, &self.policy)
    }

    pub fn read(&self) -> Result<Vec<Row>> {
        let never = AtomicBool::new(false);
        iresiphi::adapters::read_sources(&self.recipe, &self.bindings, &self.policy, &never)
            .map(|mut sources| sources.remove("words").unwrap())
    }

    /// What was read of each source, beside its rows.
    pub fn observed(&self) -> BTreeMap<String, SourceRead> {
        let never = AtomicBool::new(false);
        read_sources_observed(&self.recipe, &self.bindings, &self.policy, &never)
            .unwrap()
            .1
    }

    /// The code and message of what is wrong with a read.
    pub fn error(&self) -> Error {
        self.read().expect_err("the read fails")
    }
}

fn document(recipe: &Recipe) -> Json {
    serde_json::from_str(&recipe.canonical_json().unwrap()).unwrap()
}

/// Read the number of the file of each record of `source`, and tell records apart by it.
fn name_files(source: &mut Json) {
    source["projection"]["fields"]["file"] = field("file", "int64", false);
    for key in ["identity", "grain"] {
        source[key].as_array_mut().unwrap().insert(0, json!("file"));
    }
}

pub fn recipe(document: Json) -> Recipe {
    Recipe::from_json(&document.to_string()).unwrap()
}

pub fn binding(path: &Path) -> Binding {
    Binding {
        path: path.to_path_buf().into(),
        adapter: Adapter::named("pdf").expect("pdf is an adapter"),
        settings: BTreeMap::from([
            ("mode".into(), json!("words")),
            ("ocr".into(), json!("never")),
        ]),
    }
}

pub fn run(recipe: &Recipe, bindings: &Bindings, policy: &Policy) -> RunReport {
    ExecutionContext::default().run(recipe, bindings, policy, &AtomicBool::new(false))
}

pub fn text<'a>(row: &'a Row, name: &str) -> &'a str {
    match &row.fields[name] {
        Value::String { value } | Value::Decimal { value } | Value::Int64 { value } => value,
        other => panic!("{name} is {other:?}"),
    }
}

pub fn texts(rows: &[Row]) -> Vec<&str> {
    rows.iter().map(|row| text(row, "text")).collect()
}

/// The box of a word: left, top, right, bottom.
pub fn bbox(row: &Row) -> [&str; 4] {
    ["x0", "y0", "x1", "y1"].map(|name| text(row, name))
}
