//! The settings of a PDF binding, and the columns that a PDF has. This is always compiled,
//! so that a build that cannot read PDF files says so.
use super::err;
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use crate::placement::column;
use serde_json::{Value as Json, json};

const MODE: &str = "mode";
const OCR: &str = "ocr";
const FIELD_BBOXES: &str = "field_bboxes";
const UNITS: &str = "units";
pub(super) const PDF_SETTINGS: &[&str] = &[MODE, OCR, FIELD_BBOXES, UNITS];

names! {
    /// What each record of a PDF is.
    pub(super) enum PdfMode {
        Words = "words",
        Lines = "lines",
        Blocks = "blocks",
    }
}

impl PdfMode {
    /// What the location of a record says between its page and its number there.
    pub(super) const fn step(self) -> &'static str {
        match self {
            Self::Words => " word:",
            Self::Lines => " line:",
            Self::Blocks => " block:",
        }
    }

    /// Whether a record has `column`. A block has no one line, and neither has one word.
    fn has(self, column: PdfColumn) -> bool {
        match self {
            Self::Words => true,
            Self::Lines => column != PdfColumn::Word,
            Self::Blocks => !matches!(column, PdfColumn::Word | PdfColumn::Line),
        }
    }

    /// The columns of a record, with their names.
    pub(super) fn columns(self) -> impl Iterator<Item = (&'static str, PdfColumn)> {
        let all = PDF_COLUMNS.into_iter();
        all.filter(move |(_, column)| self.has(*column))
    }
}

names! {
    /// When text is recognized in the images of a page.
    pub(super) enum PdfOcr {
        Never = "never",
    }
}

/// What the words of a page depend on. Sources that say the same here read them once, whatever
/// each makes of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PdfAcquisition {
    pub(super) ocr: PdfOcr,
}

/// What a word, line or block has. A recipe reads each by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PdfColumn {
    /// Which file of the source it is in.
    File,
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

const PDF_COLUMNS: [(&str, PdfColumn); 12] = [
    ("file", PdfColumn::File),
    ("page", PdfColumn::Page),
    ("block_id", PdfColumn::Block),
    ("line_id", PdfColumn::Line),
    ("word_id", PdfColumn::Word),
    ("text", PdfColumn::Text),
    ("x0", PdfColumn::Edge(0)),
    ("y0", PdfColumn::Edge(1)),
    ("x1", PdfColumn::Edge(2)),
    ("y1", PdfColumn::Edge(3)),
    ("confidence", PdfColumn::Confidence),
    ("origin", PdfColumn::Origin),
];

/// What a binding says about how a PDF is read. It always reads the text that the file itself
/// has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PdfSettings {
    pub(super) mode: PdfMode,
    pub(super) acquisition: PdfAcquisition,
    /// Whether each record keeps where on the page it is, for the evidence.
    pub(super) field_bboxes: bool,
    pub(super) units: PageUnits,
}

impl PdfSettings {
    /// All settings, with those that the binding leaves out.
    pub(super) fn describe(self) -> [(&'static str, Json); 4] {
        [
            (MODE, json!(self.mode)),
            (OCR, json!(self.acquisition.ocr)),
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
    let mode = settings.get(MODE).and_then(Json::as_str);
    let mode = mode.and_then(PdfMode::named).ok_or_else(|| {
        let known = PdfMode::ALL.iter().map(|each| each.as_str());
        let known = known.collect::<Vec<_>>().join(", ");
        invalid(format!("a PDF binding must set mode to one of {known}"))
    })?;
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
    let ocr = match settings.get(OCR).map(Json::as_str) {
        // The specified default is `auto`, so leaving it out asks for that.
        None | Some(Some("auto" | "always")) => {
            return Err(err(
                "UNSUPPORTED_OPERATION",
                "this version does not recognize text in scanned pages",
            )
            .with_remediation(
                "Set ocr to \"never\" in the PDF binding to read only the text that the file has.",
            ));
        }
        Some(ocr) => ocr
            .and_then(PdfOcr::named)
            .ok_or_else(|| invalid("ocr must be \"never\", \"auto\" or \"always\"".into()))?,
    };
    Ok(PdfSettings {
        mode,
        acquisition: PdfAcquisition { ocr },
        field_bboxes,
        units,
    })
}

/// The column that each field of `source` reads, when each record is one of `mode`.
pub(super) fn pdf_columns(source: &Source, mode: PdfMode) -> Result<Vec<PdfColumn>> {
    let fields = source.projection.fields.iter();
    let columns = fields.map(|(name, field)| {
        let path = column(Adapter::Pdf, field);
        let known = mode.columns().find(|(known, _)| *known == path);
        known.map(|(_, column)| column).ok_or_else(|| {
            let known: Vec<_> = mode.columns().map(|(known, _)| known).collect();
            err(
                "INVALID_PROJECTION",
                format!("field {name} reads {path}, which the {mode} of a PDF do not have"),
            )
            .with_remediation(format!("Read one of {}.", known.join(", ")))
        })
    });
    columns.collect()
}
