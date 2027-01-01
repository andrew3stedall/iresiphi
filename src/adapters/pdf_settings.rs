//! The settings of a PDF binding, and the columns that a PDF has. `table_settings.rs` has those
//! that are only for tables, and `label_settings.rs` those for the labels of a document, which the
//! rows of its tables can have too. This is always compiled, so that a build that cannot read PDF
//! files says so.
use super::{
    err,
    formats::Formats,
    label_settings::{
        DOCUMENT_SETTINGS, DocumentSettings, LABELS, LabelRule, LabelsFor, STARTS_AT,
    },
    page_area::PageArea,
    table_settings::{Naming, TABLE_SETTINGS, TableSettings},
};
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use crate::placement::column;
use serde_json::{Value as Json, json};
use std::borrow::Cow;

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
        /// A whole document, with the values of its labels.
        Document = "document",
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
            Self::Document => " document:",
        }
    }

    /// Whether a record has `column`. A block has no one line, and neither has one word.
    fn has(self, column: PdfColumn) -> bool {
        use PdfColumn::{File, LastPage, Line, Page, Row, Table, Word};
        match self {
            Self::Words => !matches!(column, LastPage | Table | Row),
            Self::Lines => !matches!(column, LastPage | Table | Row | Word),
            Self::Blocks => !matches!(column, LastPage | Table | Row | Word | Line),
            Self::Document => matches!(column, File | Page | LastPage),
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
    /// The last page of a document, which starts on the other one.
    LastPage,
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

const PDF_COLUMNS: [(&str, PdfColumn); 15] = [
    ("file", PdfColumn::File),
    ("page", PdfColumn::Page),
    ("last_page", PdfColumn::LastPage),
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
    /// How labels are found and read, in the modes that do.
    pub(super) documents: Option<DocumentSettings>,
}

impl PdfSettings {
    /// The pages that are read, where the mode lets the binding say so.
    fn area(&self) -> Option<&PageArea> {
        let tables = self.tables.as_ref().map(|tables| &tables.area);
        tables.or_else(|| self.documents.as_ref().map(|documents| &documents.area))
    }

    /// Whether the page at a position is read.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn reads_page(&self, page: usize) -> bool {
        self.area().is_none_or(|area| area.reads_page(page))
    }

    /// The last page that a file must have.
    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn last_page(&self) -> usize {
        self.area().map_or(0, PageArea::last_page)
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
        let documents = self.documents.iter().flat_map(DocumentSettings::describe);
        all.extend(documents.cloned());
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
    let known = [PDF_SETTINGS, TABLE_SETTINGS, DOCUMENT_SETTINGS].concat();
    if let Some(key) = settings.keys().find(|key| !known.contains(&key.as_str())) {
        let mut names: Vec<&str> = Vec::with_capacity(known.len());
        for key in known {
            if !names.contains(&key) {
                names.push(key);
            }
        }
        return Err(
            invalid(format!("unsupported pdf setting {key}")).with_remediation(format!(
                "Remove the setting, or correct its name. A PDF binding has {}.",
                names.join(", ")
            )),
        );
    }
    let mode = settings.get(MODE).and_then(Json::as_str);
    let mode = mode.and_then(PdfMode::named).ok_or_else(|| {
        let known = PdfMode::ALL.iter().map(|each| each.as_str());
        let known = known.collect::<Vec<_>>().join(", ");
        invalid(format!("a PDF binding must set mode to one of {known}"))
    })?;
    let only = [
        (PdfMode::Table, TABLE_SETTINGS),
        (PdfMode::Document, DOCUMENT_SETTINGS),
    ];
    let is_of_mode = |key: &str| {
        PDF_SETTINGS.contains(&key)
            || (only.iter()).any(|(own, keys)| *own == mode && keys.contains(&key))
    };
    if let Some(key) = settings.keys().find(|key| !is_of_mode(key)) {
        let modes = only.iter().filter(|(_, keys)| keys.contains(&key.as_str()));
        let modes: Vec<_> = modes.map(|(own, _)| format!("\"{own}\"")).collect();
        return Err(invalid(format!(
            "{key} is only for mode {}, and this is {mode}",
            modes.join(" or ")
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
        documents: {
            let read_for = match mode {
                PdfMode::Document => Some(LabelsFor::Documents),
                PdfMode::Table => Some(LabelsFor::Rows),
                _ => None,
            };
            let is_place = |name: &str| mode.columns().any(|(known, _)| known == name);
            let settings =
                read_for.map(|own| DocumentSettings::from_binding(binding, units, own, is_place));
            settings.transpose()?
        },
    })
}

/// What each field of a source reads, in the order of the fields.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) enum PdfFields {
    OfText(Vec<PdfColumn>),
    /// With the labels that are repeated on the rows, or that say where a document starts.
    OfTables(Vec<TableField>, Option<DocumentFields>),
    OfDocuments(DocumentFields),
}

/// What the fields of a document read, or the labels that the rows of its tables have.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) struct DocumentFields {
    /// For each field the position of its label, or the place of the record. None for rows, which
    /// have cells too.
    pub(super) fields: Vec<std::result::Result<usize, PdfColumn>>,
    /// Each label once.
    pub(super) labels: Vec<Sought>,
    /// The position of the one that starts another document in the same file.
    pub(super) starts_at: Option<usize>,
}

/// A label that is looked for.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) struct Sought {
    pub(super) name: String,
    pub(super) rule: LabelRule,
    /// Whether a field takes any text of it, so that a wrong one would not be noticed.
    pub(super) is_text: bool,
}

/// What a field reads of a table.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) enum TableField {
    /// The column with this name.
    Named(String),
    /// Where the record is, under this name.
    Place(&'static str, PdfColumn),
    /// The label at this position, which says the same on every row of its document.
    Label(usize),
}

/// Whether a field of the rows of tables reads a label of the document around them, and no
/// column: the recipe reads it from the header of a document, or the binding names it.
fn is_label(field: &Field, documents: &DocumentSettings) -> bool {
    let path = column(Adapter::Pdf, field);
    let is_place = PdfMode::Table.columns().any(|(known, _)| known == path);
    let is_named =
        documents.labels.contains_key(path) || documents.starts_at.as_deref() == Some(path);
    !is_place && (field.header || is_named)
}

/// What the fields of `source` read. Also checks what the binding says of their formats, which
/// needs the recipe.
pub(super) fn pdf_fields(
    source: &Source,
    binding: &Binding,
    settings: &PdfSettings,
) -> Result<PdfFields> {
    let Some(documents) = &settings.documents else {
        return pdf_columns(source, settings.mode).map(PdfFields::OfText);
    };
    Formats::from_binding(source, binding)?;
    let Some(tables) = &settings.tables else {
        return document_fields(source, documents).map(PdfFields::OfDocuments);
    };
    let is_read = |name: &&String| {
        let mut fields = source.projection.fields.values();
        let is_place = PdfMode::Table.columns().any(|(place, _)| place == *name);
        !is_place
            && fields
                .any(|field| column(Adapter::Pdf, field) == *name && !is_label(field, documents))
    };
    if let Some(name) = tables.written.keys().find(|name| !is_read(name)) {
        return Err(err(
            "INVALID_BINDING",
            format!("columns has {name}, which no field reads from the table"),
        )
        .with_remediation("Write it as the field of the recipe does, with the name that the table has for it after that."));
    }
    let mut labels = LabelsOf::new(documents);
    let fields = source.projection.fields.iter().map(|(name, field)| {
        let path = column(Adapter::Pdf, field);
        let places = settings.mode.columns();
        if let Some((known, place)) = places.into_iter().find(|(known, _)| *known == path) {
            return Ok(TableField::Place(known, place));
        }
        if is_label(field, documents) {
            let at = labels.at(path, field.data_type == Type::String);
            return Ok(TableField::Label(at));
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
        Ok(TableField::Named(tables.heading(path).to_owned()))
    });
    let fields = fields.collect::<Result<_>>()?;
    let labels = labels.finish(Vec::new())?;
    let labels = Some(labels).filter(|labels| !labels.labels.is_empty());
    Ok(PdfFields::OfTables(fields, labels))
}

/// `recipe` as these bindings make it: a field that reads a label of the document around a table
/// is the same on each of its rows, so it repeats there whatever the recipe says of it.
pub(crate) fn with_repeated_labels<'r>(
    recipe: &'r Recipe,
    bindings: &Bindings,
) -> Result<Cow<'r, Recipe>> {
    let mut all = Cow::Borrowed(recipe);
    for (at, source) in recipe.sources.iter().enumerate() {
        let Some(binding) = bindings.get(&source.id) else {
            continue;
        };
        let names_some = [LABELS, STARTS_AT].map(|key| binding.settings.contains_key(key));
        if binding.adapter != Adapter::Pdf || !names_some.contains(&true) {
            continue;
        }
        let settings =
            pdf_settings(binding).map_err(|e| e.with_subject(format!("source:{}", source.id)))?;
        let (PdfMode::Table, Some(documents)) = (settings.mode, &settings.documents) else {
            continue;
        };
        for (name, field) in &source.projection.fields {
            if source.projection.repeats(name) || !is_label(field, documents) {
                continue;
            }
            let own = &mut all.to_mut().sources[at].projection;
            // Every element of a file without other levels is a record.
            own.array.get_or_insert_default();
            if let Some(field) = own.fields.get_mut(name) {
                field.header = true;
            }
        }
    }
    Ok(all)
}

/// The labels that the binding itself says something of, which are all that is known without a
/// recipe. Each is read as text.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) fn labels_of(documents: &DocumentSettings) -> DocumentFields {
    let own = documents.labels.keys();
    let starts = documents.starts_at.iter();
    let starts = starts.filter(|name| !documents.labels.contains_key(*name));
    let labels = own.chain(starts).map(|name| Sought {
        name: name.clone(),
        rule: documents.rule(name),
        is_text: true,
    });
    let labels: Vec<_> = labels.collect();
    let is_start = |label: &Sought| Some(&label.name) == documents.starts_at.as_ref();
    DocumentFields {
        fields: Vec::new(),
        starts_at: labels.iter().position(is_start),
        labels,
    }
}

/// The labels that the fields of a source read, each once.
struct LabelsOf<'a> {
    settings: &'a DocumentSettings,
    labels: Vec<Sought>,
}

impl<'a> LabelsOf<'a> {
    fn new(settings: &'a DocumentSettings) -> Self {
        Self {
            settings,
            labels: Vec::new(),
        }
    }

    /// The position of the label with this name.
    fn at(&mut self, name: &str, is_text: bool) -> usize {
        let known = self.labels.iter().position(|label| label.name == name);
        if let Some(at) = known {
            self.labels[at].is_text |= is_text;
            return at;
        }
        self.labels.push(Sought {
            name: name.to_owned(),
            rule: self.settings.rule(name),
            is_text,
        });
        self.labels.len() - 1
    }

    fn finish(
        mut self,
        fields: Vec<std::result::Result<usize, PdfColumn>>,
    ) -> Result<DocumentFields> {
        let starts_at = self.settings.starts_at.as_deref();
        let starts_at = starts_at.map(|name| self.at(name, true));
        let is_read = |name: &&String| self.labels.iter().any(|label| label.name == **name);
        if let Some(name) = self.settings.labels.keys().find(|name| !is_read(name)) {
            return Err(err(
                "INVALID_BINDING",
                format!("{LABELS} has {name}, which no field reads"),
            )
            .with_remediation(
                "Write it as the field of the recipe does. How the page writes it goes in text.",
            ));
        }
        Ok(DocumentFields {
            fields,
            labels: self.labels,
            starts_at,
        })
    }
}

fn document_fields(source: &Source, documents: &DocumentSettings) -> Result<DocumentFields> {
    let mut labels = LabelsOf::new(documents);
    let fields = source.projection.fields.values().map(|field| {
        let path = column(Adapter::Pdf, field);
        let place = PdfMode::Document
            .columns()
            .find(|(known, _)| *known == path);
        match place {
            Some((_, place)) => Err(place),
            None => Ok(labels.at(path, field.data_type == Type::String)),
        }
    });
    let fields = fields.collect();
    labels.finish(fields)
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
