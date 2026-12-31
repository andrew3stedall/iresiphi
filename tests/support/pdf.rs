//! Small PDF files made in code, and a recipe that reads their words. Text is placed by
//! the operators of a content stream, so a test knows where each word is.
#![allow(dead_code)]
use iresiphi::{ExecutionContext, RunReport, model::*};
use serde_json::{Value as Json, json};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

/// A document of numbered objects, the first of which is its catalog. Every character is
/// one byte, so an object can have any bytes.
pub fn file(objects: &[String]) -> Vec<u8> {
    file_from(objects, 1)
}

/// A document of numbered objects, whose catalog is the one with the number `catalog`.
pub fn file_from(objects: &[String], catalog: usize) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut starts = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        starts.push(out.len());
        let text = format!("{} 0 obj\n{object}\nendobj\n", index + 1);
        out.extend(text.chars().map(|byte| byte as u8));
    }
    let table = out.len();
    let count = objects.len() + 1;
    out.extend(format!("xref\n0 {count}\n0000000000 65535 f \n").bytes());
    for start in starts {
        out.extend(format!("{start:010} 00000 n \n").bytes());
    }
    let trailer =
        format!("trailer\n<</Size {count}/Root {catalog} 0 R>>\nstartxref\n{table}\n%%EOF");
    out.extend(trailer.bytes());
    out
}

pub fn stream(dict: &str, content: &str) -> String {
    format!(
        "<<{dict}/Length {}>>stream\n{content}\nendstream",
        content.chars().count()
    )
}

/// Pages of 612 by 792 points. Each is the entries that its dictionary has beside the
/// usual ones, and its content. `fonts` has the entries of the font resources of all.
/// `more` objects follow, the first of which is number 3.
pub fn pages(fonts: &str, pages: &[(&str, &str)], more: &[String]) -> Vec<u8> {
    let first = 3 + more.len();
    let kids: String = (0..pages.len())
        .map(|page| format!("{} 0 R ", first + 2 * page))
        .collect();
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        format!(
            "<</Type/Pages/Kids[{kids}]/Count {}/MediaBox[0 0 612 792]/Resources<</Font<<{fonts}>>/XObject<</X 3 0 R>>>>>>",
            pages.len()
        ),
    ];
    objects.extend_from_slice(more);
    for (index, (entries, content)) in pages.iter().enumerate() {
        let content_at = first + 2 * index + 1;
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/Contents {content_at} 0 R{entries}>>"
        ));
        objects.push(stream("", content));
    }
    file(&objects)
}

pub const HELVETICA: &str =
    "/F1<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>>";

/// One page with this content, in Helvetica as `F1`.
pub fn page(content: &str) -> Vec<u8> {
    pages(HELVETICA, &[("", content)], &[])
}

/// `text` in Helvetica of 12 points with its baseline `down` points from the top.
pub fn at(x: i32, down: i32, text: &str) -> String {
    format!("BT /F1 12 Tf {x} {} Td ({text}) Tj ET ", 792 - down)
}

pub fn field(path: &str, kind: &str, nullable: bool) -> Json {
    json!({"path":path,"data_type":{"kind":kind},"nullable":nullable})
}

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
        let mut document: Json =
            serde_json::from_str(&self.recipe.canonical_json().unwrap()).unwrap();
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

    /// The code and message of what is wrong with a read.
    pub fn error(&self) -> Error {
        self.read().expect_err("the read fails")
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
