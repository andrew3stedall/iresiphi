//! Small PDF files made in code. Text is placed by the operators of a content stream, so a test
//! knows where each word is. The tests inside the library use them too.
#![allow(dead_code)]
use serde_json::{Value as Json, json};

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

/// Pages of 612 by 792 points. Each is the entries that its dictionary has beside the usual
/// ones, and its content, unless the entries name another. `fonts` has the entries of the font
/// resources of all. `more` objects follow, the first of which is number 3.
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
        let own = match entries.contains("/Contents") {
            true => String::new(),
            false => format!("/Contents {content_at} 0 R"),
        };
        objects.push(format!("<</Type/Page/Parent 2 0 R{own}{entries}>>"));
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
