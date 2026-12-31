//! The settings of a PDF binding, and the columns that a PDF has. `table_settings.rs` has those
//! that are only for tables. This is always compiled,
//! so that a build that cannot read PDF files says so.
use super::{
    err,
    formats::Formats,
    table_settings::{Naming, TABLE_SETTINGS, TableSettings},
};
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use crate::placement::column;
use serde_json::{Value as Json, json};

const MODE: &str = "mode";
const OCR: &str = "ocr";
const FIELD_BBOXES: &str = "field_bboxes";
const UNITS: &str = "units";
/// The settings that every mode has.
const PDF_SETTINGS: &[&str] = &[MODE, OCR, FIELD_BBOXES, UNITS];

names! {
    /// What each record of a PDF is.
    pub(super) enum PdfMode {
        Words = "words",
        Lines = "lines",
        Blocks = "blocks",
        /// The rows of the tables.
        Table = "table",
    }
}

impl PdfMode {
    /// What the location of a record says between its page and its number there.
    pub(super) const fn step(self) -> &'static str {
        match self {
            Self::Words => " word:",
            Self::Lines => " line:",
            Self::Blocks => " block:",
            Self::Table => " row:",
        }
    }

    /// Whether a record has `column`. A block has no one line, and neither has one word.
    fn has(self, column: PdfColumn) -> bool {
        use PdfColumn::{File, Line, Page, Row, Table, Word};
        match self {
            Self::Words => !matches!(column, Table | Row),
            Self::Lines => !matches!(column, Table | Row | Word),
            Self::Blocks => !matches!(column, Table | Row | Word | Line),
            Self::Table => matches!(column, File | Page | Table | Row),
        }
    }

    /// The columns of a record, with their names. A table has its own besides.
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

/// What a word, line, block or row of a table has. A recipe reads each by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PdfColumn {
    /// Which file of the source it is in.
    File,
    Page,
    /// The number of its table on the page, and of its row in that.
    Table,
    Row,
    Block,
    Line,
    Word,
    Text,
    /// An edge of its box: left, top, right or bottom.
    Edge(usize),
    Confidence,
    Origin,
}

const PDF_COLUMNS: [(&str, PdfColumn); 14] = [
    ("file", PdfColumn::File),
    ("page", PdfColumn::Page),
    ("table", PdfColumn::Table),
    ("row", PdfColumn::Row),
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
pub(super) struct PdfSettings {
    pub(super) mode: PdfMode,
    pub(super) acquisition: PdfAcquisition,
    /// Whether each record keeps where on the page it is, for the evidence.
    pub(super) field_bboxes: bool,
    pub(super) units: PageUnits,
    /// How tables are found and read, in the mode that does.
    pub(super) tables: Option<TableSettings>,
}

impl PdfSettings {
    /// Whether the page at a position is read.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn reads_page(&self, page: usize) -> bool {
        let tables = self.tables.as_ref();
        tables.is_none_or(|tables| tables.reads_page(page))
    }

    /// The last page that a file must have.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn last_page(&self) -> usize {
        self.tables.as_ref().map_or(0, TableSettings::last_page)
    }

    /// All settings, with those that the binding leaves out.
    pub(super) fn describe(&self) -> Vec<(&'static str, Json)> {
        let mut all = vec![
            (MODE, json!(self.mode)),
            (OCR, json!(self.acquisition.ocr)),
            (FIELD_BBOXES, json!(self.field_bboxes)),
            (UNITS, json!(self.units)),
        ];
        let tables = self.tables.iter().flat_map(TableSettings::describe);
        all.extend(tables.cloned());
        all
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
    let is_known = |key: &str| PDF_SETTINGS.contains(&key) || TABLE_SETTINGS.contains(&key);
    if let Some(key) = settings.keys().find(|key| !is_known(key)) {
        let known = [PDF_SETTINGS, TABLE_SETTINGS].concat().join(", ");
        return Err(
            invalid(format!("unsupported pdf setting {key}")).with_remediation(format!(
                "Remove the setting, or correct its name. A PDF binding has {known}."
            )),
        );
    }
    let mode = settings.get(MODE).and_then(Json::as_str);
    let mode = mode.and_then(PdfMode::named).ok_or_else(|| {
        let known = PdfMode::ALL.iter().map(|each| each.as_str());
        let known = known.collect::<Vec<_>>().join(", ");
        invalid(format!("a PDF binding must set mode to one of {known}"))
    })?;
    let of_tables = |key: &&String| TABLE_SETTINGS.contains(&key.as_str());
    if let Some(key) = settings.keys().find(of_tables)
        && mode != PdfMode::Table
    {
        return Err(invalid(format!(
            "{key} is only for mode \"table\", and this is {mode}"
        )));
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
        tables: match mode {
            PdfMode::Table => Some(TableSettings::from_binding(binding, units)?),
            _ => None,
        },
    })
}

/// What each field of a source reads, in the order of the fields.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) enum PdfFields {
    OfText(Vec<PdfColumn>),
    OfTables(Vec<TableField>),
}

/// What a field reads of a table.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) enum TableField {
    /// The column with this name.
    Named(String),
    /// Where the record is, under this name.
    Place(&'static str, PdfColumn),
}

/// What the fields of `source` read. Also checks what the binding says of their formats, which
/// needs the recipe.
pub(super) fn pdf_fields(
    source: &Source,
    binding: &Binding,
    settings: &PdfSettings,
) -> Result<PdfFields> {
    let Some(tables) = &settings.tables else {
        return pdf_columns(source, settings.mode).map(PdfFields::OfText);
    };
    Formats::from_binding(source, binding)?;
    let fields = source.projection.fields.iter().map(|(name, field)| {
        let path = column(Adapter::Pdf, field);
        let places = settings.mode.columns();
        if let Some((known, place)) = places.into_iter().find(|(known, _)| *known == path) {
            return Ok(TableField::Place(known, place));
        }
        if let Naming::Columns(names) = &tables.naming
            && !names.iter().flatten().any(|known| known == path)
        {
            return Err(err(
                "INVALID_PROJECTION",
                format!("field {name} reads {path}, which is not one of the columns that the binding names"),
            )
            .with_remediation("Name the column in columns of the binding, at its position in the table."));
        }
        Ok(TableField::Named(path.to_owned()))
    });
    fields.collect::<Result<_>>().map(PdfFields::OfTables)
}

/// The column that each field of `source` reads, when each record is one of `mode`.
fn pdf_columns(source: &Source, mode: PdfMode) -> Result<Vec<PdfColumn>> {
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
