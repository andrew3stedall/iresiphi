//! The settings of a PDF binding, and the columns that a PDF has. This is always compiled,
//! so that a build that cannot read PDF files says so.
use super::err;
use crate::columns::PageUnits;
use crate::model::*;
use crate::placement::column;
use serde_json::{Value as Json, json};

const MODE: &str = "mode";
const OCR: &str = "ocr";
const FIELD_BBOXES: &str = "field_bboxes";
const UNITS: &str = "units";
pub(super) const PDF_SETTINGS: &[&str] = &[MODE, OCR, FIELD_BBOXES, UNITS];

/// What a word has. A recipe reads each by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WordColumn {
    Page,
    Block,
    Line,
    Word,
    Text,
    /// An edge of its box: left, top, right or bottom.
    Edge(usize),
    Confidence,
    Origin,
}

const WORD_COLUMNS: [(&str, WordColumn); 11] = [
    ("page", WordColumn::Page),
    ("block_id", WordColumn::Block),
    ("line_id", WordColumn::Line),
    ("word_id", WordColumn::Word),
    ("text", WordColumn::Text),
    ("x0", WordColumn::Edge(0)),
    ("y0", WordColumn::Edge(1)),
    ("x1", WordColumn::Edge(2)),
    ("y1", WordColumn::Edge(3)),
    ("confidence", WordColumn::Confidence),
    ("origin", WordColumn::Origin),
];

/// What a binding says about how a PDF is read. Its only mode is `words`, and it always
/// reads the text that the file itself has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PdfSettings {
    /// Whether each record keeps where on the page it is, for the evidence.
    pub(super) field_bboxes: bool,
    pub(super) units: PageUnits,
}

impl PdfSettings {
    /// All settings, with those that the binding leaves out.
    pub(super) fn describe(self) -> [(&'static str, Json); 4] {
        [
            (MODE, json!("words")),
            (OCR, json!("never")),
            (FIELD_BBOXES, json!(self.field_bboxes)),
            (UNITS, json!(self.units)),
        ]
    }
}

/// Fail in a build that cannot read PDF files, before anything else is wrong.
fn check_feature() -> Result<()> {
    match cfg!(feature = "pdf") {
        true => Ok(()),
        false => Err(err(
            "UNSUPPORTED_CAPABILITY",
            "this build does not read PDF files",
        )
        .with_remediation("Build with --features pdf to read PDF sources.")),
    }
}

/// Check what `binding` says, without opening its file.
pub(crate) fn check_pdf_binding(binding: &Binding) -> Result<()> {
    pdf_settings(binding).map(drop)
}

pub(super) fn pdf_settings(binding: &Binding) -> Result<PdfSettings> {
    check_feature()?;
    let invalid = |message: String| err("INVALID_BINDING", message);
    let settings = &binding.settings;
    if let Some(key) = settings.keys().find(|k| !PDF_SETTINGS.contains(&&***k)) {
        return Err(
            invalid(format!("unsupported pdf setting {key}")).with_remediation(format!(
                "Remove the setting, or correct its name. A PDF binding has {}.",
                PDF_SETTINGS.join(", ")
            )),
        );
    }
    if binding.path.count() > 1 {
        return Err(invalid(
            "a PDF source is read from one file, not from a list of files".into(),
        ));
    }
    if settings.get(MODE).and_then(Json::as_str) != Some("words") {
        return Err(invalid("a PDF binding must set mode to \"words\"".into()));
    }
    let field_bboxes = match settings.get(FIELD_BBOXES) {
        None => true,
        Some(Json::Bool(keeps)) => *keeps,
        Some(_) => return Err(invalid("field_bboxes must be true or false".into())),
    };
    let units = match settings.get(UNITS) {
        None => PageUnits::Points,
        Some(value) => (value.as_str().and_then(PageUnits::named)).ok_or_else(|| {
            let known: Vec<_> = PageUnits::ALL.iter().map(|each| each.as_str()).collect();
            invalid(format!("units must be one of {}", known.join(", ")))
        })?,
    };
    let ocr = settings.get(OCR).map(Json::as_str);
    match ocr {
        Some(Some("never")) => Ok(PdfSettings {
            field_bboxes,
            units,
        }),
        // The specified default is `auto`, so leaving it out asks for that.
        None | Some(Some("auto" | "always")) => Err(err(
            "UNSUPPORTED_OPERATION",
            "this version does not recognize text in scanned pages",
        )
        .with_remediation(
            "Set ocr to \"never\" in the PDF binding to read only the text that the file has.",
        )),
        Some(_) => Err(invalid(
            "ocr must be \"never\", \"auto\" or \"always\"".into(),
        )),
    }
}

/// The column that each field of `source` reads.
pub(super) fn word_columns(source: &Source) -> Result<Vec<WordColumn>> {
    let fields = source.projection.fields.iter();
    let columns = fields.map(|(name, field)| {
        let path = column(Adapter::Pdf, field);
        let known = WORD_COLUMNS.iter().find(|(known, _)| *known == path);
        known.map(|(_, column)| *column).ok_or_else(|| {
            let known: Vec<_> = WORD_COLUMNS.iter().map(|(known, _)| *known).collect();
            err(
                "INVALID_PROJECTION",
                format!("field {name} reads {path}, which the words of a PDF do not have"),
            )
            .with_remediation(format!("Read one of {}.", known.join(", ")))
        })
    });
    columns.collect()
}
