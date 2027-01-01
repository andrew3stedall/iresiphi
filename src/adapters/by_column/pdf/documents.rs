//! Make one record of each document in a file, from the labels on its pages: `labels.rs` finds
//! them, and `values.rs` reads what stands beside them. A label can be on several pages. Then all
//! have to say the same, unless the binding says which one counts.
use super::super::super::budgets::limit;
use super::super::super::label_settings::{DocumentSettings, RelativeBounds, Said, Taken};
use super::super::super::pdf_settings::{DocumentFields, PdfColumn, Sought};
use super::super::super::{LabelRead, LabelsRead, check_cancel};
use super::super::Checked;
use super::super::one_by_one::{After, OneByOne, Wrong};
use super::super::takes::Take;
use super::area::{Area, contains_center};
use super::document::Seen;
use super::frame::{Frame, from_ticks};
use super::grid::Work;
use super::headings::{Box4, lines};
use super::invalid;
use super::labels::{Texts, find, find_landmark, union};
use super::values::{Got, Reader};
use crate::adapters::contents_pages::{BoxKind, LayoutPage};
use crate::columns::{Form, PageUnits, Region};
use crate::model::*;
use hayro_interpret::kurbo::Rect;
use std::sync::atomic::AtomicBool;

/// How many times the words of a page can be looked at for the labels.
pub(super) const LOOKS: usize = 100;

/// What to do where the places of a label do not say the same.
const WHICH: &str = "Look at the pages. Leave out those that do not count with pages or crop, or say in labels of the binding which one does with take, such as \"first\". If each value starts a document of its own, name the label in starts_at.";

/// What a source reads of the documents, beside its limits.
pub(super) struct Reads<'a> {
    pub(super) settings: &'a DocumentSettings,
    pub(super) fields: &'a DocumentFields,
    pub(super) file: usize,
    pub(super) field_bboxes: bool,
    pub(super) units: PageUnits,
}

/// A label on a page with what was read of it.
struct Read {
    is_set_off: bool,
    anchors: Vec<Region>,
    value: std::result::Result<Option<(String, Vec<Region>)>, &'static str>,
    searched: Region,
    is_above_text: bool,
    more_lines: usize,
}

/// What a page has of each label, in the order of the page.
pub(super) struct OnPage(Vec<Vec<Read>>);

pub(super) fn region(
    page: usize,
    frame: &Frame,
    [x0, y0, x1, y1]: Box4,
    units: PageUnits,
) -> Region {
    let bounds = Rect::new(
        from_ticks(x0),
        from_ticks(y0),
        from_ticks(x1),
        from_ticks(y1),
    );
    Region {
        page: page as u32 + 1,
        edges: frame.edges(bounds, units),
        units,
    }
}

/// Find the labels on the page at a position, with their values.
fn of_page(
    (page, seen): (usize, &Seen),
    sought: &[Sought],
    settings: &DocumentSettings,
    units: PageUnits,
    limits: &Limits,
    cancel: &AtomicBool,
) -> Result<OnPage> {
    check_cancel(cancel)?;
    let area = Area::new(&seen.frame, &settings.area, units);
    let texts = Texts::new(lines(&seen.words, |bounds| area.has(bounds)), &seen.words);
    let mut work = Work {
        most: limits.pdf_tokens().saturating_mul(LOOKS),
        done: 0,
        cancel,
    };
    let (labels, known) = find(&texts, sought, &mut work)?;
    let mut reader = Reader {
        texts: &texts,
        known: &known,
        frame: &seen.frame,
        units,
        longest: limits.field_bytes,
        count_more: true,
        work: &mut work,
    };
    let mut all = Vec::with_capacity(sought.len());
    // What the values of a page take together.
    let mut held = 0;
    for (sought, labels) in sought.iter().zip(labels) {
        let mut own = Vec::with_capacity(labels.len());
        let place = |bounds| region(page, &seen.frame, bounds, units);
        if let Said::Relative(bounds) = &sought.rule.said {
            if let Some(read) = read_relative(
                seen,
                &area,
                &texts,
                sought,
                bounds,
                units,
                limits,
                reader.work,
                place,
            )? {
                held += read.text_bytes();
                limit(held <= limits.retained_bytes, "retained bytes")?;
                own.push(read);
            }
            all.push(own);
            continue;
        }
        for label in labels {
            let got = reader.read(&label, sought)?;
            let read = Read::new(got, vec![place(label.bounds)], label.is_set_off, place);
            held += read.text_bytes();
            limit(held <= limits.retained_bytes, "retained bytes")?;
            own.push(read);
        }
        all.push(own);
    }
    Ok(OnPage(all))
}

/// Resolve a dynamic search region bounded by text landmarks on one page.
#[allow(clippy::too_many_arguments)]
fn read_relative(
    seen: &Seen,
    area: &Area,
    texts: &Texts<'_>,
    sought: &Sought,
    bounds: &RelativeBounds,
    units: PageUnits,
    limits: &Limits,
    work: &mut Work<'_>,
    place: impl Fn(Box4) -> Region,
) -> Result<Option<Read>> {
    let mut resolve =
        |choices: &Option<Vec<String>>| -> Result<Option<std::result::Result<Box4, &'static str>>> {
            let Some(choices) = choices else {
                return Ok(None);
            };
            let matches = find_landmark(texts, choices, work)?;
            match matches.as_slice() {
                [] => Ok(Some(Err(""))),
                [only] => Ok(Some(Ok(*only))),
                _ => Ok(Some(Err(
                    "a boundary text appears more than once on this page",
                ))),
            }
        };
    let below = resolve(&bounds.below)?;
    let above = resolve(&bounds.above)?;
    let right_of = resolve(&bounds.right_of)?;
    let left_of = resolve(&bounds.left_of)?;
    let all = [&below, &above, &right_of, &left_of];
    // If any specified landmark is absent from this page, this page does not hold the region.
    if all.iter().any(|side| matches!(side, Some(Err("")))) {
        return Ok(None);
    }
    let anchors: Vec<Box4> = all
        .iter()
        .filter_map(|side| match side {
            Some(Ok(box4)) => Some(*box4),
            _ => None,
        })
        .collect();
    let anchor_regions: Vec<Region> = anchors.iter().copied().map(&place).collect();
    if let Some(why) = all.iter().find_map(|side| match side {
        Some(Err(why)) if !why.is_empty() => Some(*why),
        _ => None,
    }) {
        let searched = anchors.into_iter().reduce(union).unwrap_or_default();
        return Ok(Some(Read {
            is_set_off: true,
            anchors: anchor_regions,
            value: Err(why),
            searched: place(searched),
            is_above_text: false,
            more_lines: 0,
        }));
    }
    let [width, height] = seen.frame.sides();
    let edge = |side: Option<std::result::Result<Box4, &'static str>>| {
        side.and_then(std::result::Result::ok)
    };
    let x0 = edge(right_of).map_or(0, |b| b[2]);
    let y0 = edge(below).map_or(0, |b| b[3]);
    let x1 = edge(left_of).map_or(width, |b| b[0]);
    let y1 = edge(above).map_or(height, |b| b[1]);
    if x0 >= x1 || y0 >= y1 {
        let searched = anchors.into_iter().reduce(union).unwrap_or_default();
        return Ok(Some(Read {
            is_set_off: true,
            anchors: anchor_regions,
            value: Err("the boundary texts do not enclose an area"),
            searched: place(searched),
            is_above_text: false,
            more_lines: 0,
        }));
    }
    let rect = [x0, y0, x1, y1];
    work.add(1 + seen.words.len())?;
    let selected = lines(&seen.words, |word| {
        area.has(word) && contains_center(rect, word)
    });
    let region_texts = Texts::new(selected, &seen.words);
    let reader = Reader {
        texts: &region_texts,
        known: &Default::default(),
        frame: &seen.frame,
        units,
        longest: limits.field_bytes,
        count_more: true,
        work,
    };
    let got = reader.read_area(rect, sought)?;
    Ok(Some(Read::new(got, anchor_regions, true, place)))
}

impl Read {
    fn new(
        got: Got,
        anchors: Vec<Region>,
        is_set_off: bool,
        place: impl Fn(Box4) -> Region,
    ) -> Self {
        let value = got.value.map(|value| {
            value.map(|value| (value.text, value.places.into_iter().map(&place).collect()))
        });
        Self {
            anchors,
            is_set_off,
            value,
            searched: place(got.searched),
            is_above_text: got.is_above_text,
            more_lines: got.more_lines,
        }
    }

    fn text_bytes(&self) -> usize {
        self.value
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map_or(0, |(text, _)| text.len())
    }

    fn show(&self, name: &str, layout: &mut LayoutPage) -> Result<()> {
        for anchor in &self.anchors {
            layout.add(BoxKind::Label, *anchor, Some(name), None)?;
        }
        layout.add(BoxKind::Search, self.searched, Some(name), None)?;
        if let Ok(Some((_, places))) = &self.value {
            for place in places {
                layout.add(BoxKind::Value, *place, Some(name), None)?;
            }
        }
        Ok(())
    }
}

/// What a document has of one label so far, of the places where it is equally clear.
#[derive(Default)]
struct Kept {
    found: usize,
    more_lines: usize,
    /// The page of the first place without a value, and where that was looked for.
    empty: Option<Region>,
    without_value: usize,
    is_above_text: bool,
    /// The page of the value, which is the one that counts so far.
    value: Option<(u32, String, Vec<Region>)>,
    /// The page of the first other value.
    other: Option<u32>,
    unclear: Option<(u32, &'static str)>,
}

impl Kept {
    fn add(&mut self, page: u32, read: Read, taken: Taken) {
        self.found += 1;
        let (text, places) = match read.value {
            Ok(Some(value)) => value,
            Ok(None) => {
                self.without_value += 1;
                self.is_above_text |= read.is_above_text;
                self.empty.get_or_insert(read.searched);
                return;
            }
            Err(why) => {
                if taken == Taken::Last || self.unclear.is_none() {
                    let is_first = self.value.is_none();
                    if taken != Taken::First || is_first {
                        self.unclear = Some((page, why));
                    }
                }
                return;
            }
        };
        if taken == Taken::Last {
            self.more_lines = read.more_lines;
            self.unclear = None;
            self.value = Some((page, text, places));
            return;
        }
        match &mut self.value {
            None => {
                self.more_lines = read.more_lines;
                self.value = Some((page, text, places));
            }
            Some((_, own, _)) if *own != text => {
                self.other.get_or_insert(page);
            }
            // Every place that says it is evidence of it.
            Some((_, _, all)) if taken == Taken::Only => {
                self.more_lines += read.more_lines;
                all.extend(places);
            }
            Some(_) => {}
        }
    }

    /// Check that there is one value at most, for the label `name`.
    fn check(&self, name: &str, taken: Taken) -> Result<()> {
        if let Some((page, why)) = self.unclear {
            return Err(invalid(&format!("page {page}: label {name}: {why}")).with_remediation(
                "Look at the page there. Say in labels of the binding where the value is, such as \"right\" or \"below\", with box for the exact place or stop_at for the text after it.",
            ));
        }
        if taken != Taken::Only {
            return Ok(());
        }
        let Some((first, ..)) = &self.value else {
            return Ok(());
        };
        match self.other {
            Some(page) => Err(invalid(&format!(
                "page {page}: label {name} has another value than on page {first}"
            ))
            .with_remediation(WHICH)),
            None => Ok(()),
        }
    }

    /// Check that no place lacks the value that another has.
    fn check_empty(&self, sought: &Sought) -> Result<()> {
        match (&self.value, &self.empty) {
            (Some((first, ..)), Some(place)) if sought.rule.taken == Taken::Only => {
                Err(invalid(&format!(
                    "page {}: label {} has no value, and on page {first} it has one",
                    place.page, sought.name
                ))
                .with_remediation(WHICH))
            }
            _ => Ok(()),
        }
    }
}

/// The two kinds of places of a label: clearly set off, and in a sentence for all that is known.
#[derive(Default)]
struct OfLabel {
    set_off: Kept,
    others: Kept,
}

impl OfLabel {
    /// Whether text follows the label in a sentence, or what can be one, and only there.
    fn has_only_others(&self) -> bool {
        let Kept { value, unclear, .. } = &self.set_off;
        value.is_none() && unclear.is_none() && self.others.value.is_some()
    }

    /// Those that count.
    fn kept(&self, sought: &Sought) -> &Kept {
        // What a pattern picks is a value, also in a sentence.
        let is_picked = sought.rule.value.is_some() && self.has_only_others();
        match self.set_off.found == 0 || is_picked {
            true => &self.others,
            false => &self.set_off,
        }
    }

    /// The same, checked to have one value at most.
    fn checked(&self, sought: &Sought) -> Result<&Kept> {
        let kept = self.kept(sought);
        kept.check(&sought.name, sought.rule.taken)?;
        if let (true, Some(place), Some((page, ..))) =
            (self.has_only_others(), &kept.empty, &self.others.value)
            && std::ptr::eq(kept, &self.set_off)
        {
            return Err(invalid(&format!(
                "page {}: label {} has no value, and on page {page} text follows it that can be one or the rest of a sentence",
                place.page, sought.name
            ))
            .with_remediation("Look at the pages. Say in labels of the binding where the value is, or with value_regex what it looks like."));
        }
        if std::ptr::eq(kept, &self.set_off) {
            kept.check_empty(sought)?;
        }
        Ok(kept)
    }
}

/// The pages of a document, by their position, and what they have of each label.
pub(super) struct Document {
    pub(super) first: usize,
    last: usize,
    labels: Vec<OfLabel>,
}

impl Document {
    /// The value of the label at a position.
    pub(super) fn value(&self, label: usize, sought: &Sought) -> Option<&str> {
        let value = self.labels[label].kept(sought).value.as_ref();
        value.map(|(_, text, _)| text.as_str())
    }
}

/// How far a source is with the documents of a file.
#[derive(Default)]
pub(super) struct Going {
    open: Option<Document>,
    /// How many ended.
    ended: usize,
    counts: Vec<LabelRead>,
}

impl Reads<'_> {
    /// Find the labels on the page at a position.
    pub(super) fn find(
        &self,
        page: usize,
        seen: &Seen,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Result<OnPage> {
        let labels = &self.fields.labels;
        let found = of_page(
            (page, seen),
            labels,
            self.settings,
            self.units,
            limits,
            cancel,
        );
        found.map_err(|mut error| {
            let place = format!("page {}: ", page + 1);
            error.message.insert_str(0, &place);
            error
        })
    }

    fn empty(&self) -> Vec<OfLabel> {
        let labels = self.fields.labels.iter();
        labels.map(|_| OfLabel::default()).collect()
    }

    /// Keep showing anchored geometry even after an inspection has found an invalid document.
    pub(super) fn show_labels(&self, found: &OnPage, layout: &mut LayoutPage) -> Result<()> {
        for (reads, sought) in found.0.iter().zip(&self.fields.labels) {
            for read in reads {
                read.show(&sought.name, layout)?;
            }
        }
        Ok(())
    }

    /// Add what a page at a position has, and give the document that ends before it.
    pub(super) fn page(
        &self,
        (page, seen): (usize, &Seen),
        found: OnPage,
        going: &mut Going,
        (limits, cancel): (&Limits, &AtomicBool),
        mut layout: Option<&mut LayoutPage>,
    ) -> Result<Option<Document>> {
        if let Some(layout) = layout.as_deref_mut() {
            self.show_labels(&found, layout)?;
        }
        let number = page as u32 + 1;
        let mut own = self.empty();
        for ((own, reads), label) in own.iter_mut().zip(found.0).zip(&self.fields.labels) {
            for read in reads {
                let kept = match read.is_set_off {
                    true => &mut own.set_off,
                    false => &mut own.others,
                };
                kept.add(number, read, label.rule.taken);
            }
        }
        let mut ended = None;
        if let Some(at) = self.fields.starts_at
            && self.starts(number, &own[at], going.open.as_ref(), at)?
        {
            ended = self.end(going)?;
        }
        if going.open.is_none() {
            self.fixed_areas((page, seen), &mut own, limits, cancel, layout)?;
        }
        let open = going.open.get_or_insert_with(|| Document {
            first: page,
            last: page,
            labels: self.empty(),
        });
        open.last = page;
        for ((all, own), label) in open.labels.iter_mut().zip(own).zip(&self.fields.labels) {
            all.set_off.append(own.set_off, label.rule.taken);
            all.others.append(own.others, label.rule.taken);
        }
        Ok(ended)
    }

    /// A fixed area applies to the page on which a document starts.
    fn fixed_areas(
        &self,
        (page, seen): (usize, &Seen),
        own: &mut [OfLabel],
        limits: &Limits,
        cancel: &AtomicBool,
        mut layout: Option<&mut LayoutPage>,
    ) -> Result<()> {
        let areas = self
            .fields
            .labels
            .iter()
            .enumerate()
            .filter_map(|(at, sought)| match sought.rule.said {
                Said::Area(edges) => Some((at, sought, edges)),
                _ => None,
            });
        let area = Area::new(&seen.frame, &self.settings.area, self.units);
        let mut work = Work {
            most: limits.pdf_tokens().saturating_mul(LOOKS),
            done: 0,
            cancel,
        };
        let mut held = 0;
        for (at, sought, edges) in areas {
            work.add(1 + seen.words.len())?;
            let bounds = seen.frame.ticks_of(edges, self.units);
            let selected = lines(&seen.words, |word| {
                area.has(word) && contains_center(bounds, word)
            });
            let texts = Texts::new(selected, &seen.words);
            let reader = Reader {
                texts: &texts,
                known: &Default::default(),
                frame: &seen.frame,
                units: self.units,
                longest: limits.field_bytes,
                count_more: true,
                work: &mut work,
            };
            let got = reader.read_area(bounds, sought)?;
            let read = Read::new(got, Vec::new(), true, |bounds| {
                region(page, &seen.frame, bounds, self.units)
            });
            held += read.text_bytes();
            limit(held <= limits.retained_bytes, "retained bytes")?;
            if let Some(layout) = layout.as_deref_mut() {
                read.show(&sought.name, layout)?;
            }
            own[at].set_off.add(page as u32 + 1, read, Taken::Only);
        }
        Ok(())
    }

    /// Whether another document starts on a page with these places of the label that says so.
    fn starts(&self, page: u32, own: &OfLabel, open: Option<&Document>, at: usize) -> Result<bool> {
        let sought = &self.fields.labels[at];
        let name = &sought.name;
        let before = open.map(|open| open.labels[at].kept(sought));
        let is_known = open.is_some_and(|open| open.labels[at].set_off.found > 0);
        let kept = match is_known {
            // A sentence that starts with the label is no other document.
            true => &own.set_off,
            false => own.kept(sought),
        };
        kept.check(name, Taken::Only)?;
        let wrong = |why: &str| {
            invalid(&format!("page {page}: label {name}, at which a document starts, {why}"))
                .with_remediation("Look at the page. Leave it out with pages if it is of no document, or say in labels of the binding where the value is.")
        };
        match (&kept.value, before) {
            (None, None) if kept.found == 0 => {
                Err(wrong("is not there, and no page before has it"))
            }
            (None, _) if kept.found > 0 => Err(wrong("has no value")),
            (None, _) => Ok(false),
            (Some((_, value, _)), Some(before)) => Ok(before
                .value
                .as_ref()
                .is_some_and(|(_, own, _)| own != value)),
            (Some(_), None) => Ok(false),
        }
    }

    /// The document that ends here, if there is one, with one value at most for each label.
    pub(super) fn end(&self, going: &mut Going) -> Result<Option<Document>> {
        let count = self.fields.labels.len();
        going.counts.resize(count, LabelRead::default());
        let Some(own) = going.open.take() else {
            return Ok(None);
        };
        let labels = own.labels.iter().zip(&self.fields.labels);
        for ((label, sought), counts) in labels.zip(&mut going.counts) {
            let kept = label.checked(sought)?;
            counts.found += kept.found;
            counts.missing += usize::from(kept.found == 0);
            counts.without_value += kept.without_value;
            counts.more_lines += kept.more_lines;
            if label.set_off.found > 0 {
                counts.passed_over += label.others.found;
            }
        }
        going.ended += 1;
        Ok(Some(own))
    }

    /// The top of the label at which a document starts on the page at a position, if one does,
    /// and whether that is the first of the file.
    pub(super) fn starts_on(&self, page: usize, going: &Going) -> Option<(i32, bool)> {
        let open = going.open.as_ref().filter(|open| open.first == page)?;
        let places = self.places(open, self.fields.starts_at?).iter();
        let tops = places.map(|place| place.edges[1]);
        Some((tops.min()?, going.ended == 0))
    }

    /// Add the record of a document.
    pub(super) fn add(&self, own: &Document, records: &mut OneByOne<'_, '_>) -> Checked<()> {
        records.within(&[own.first as u32]);
        records.number(1);
        if self.field_bboxes {
            for (at, field) in self.fields.fields.iter().enumerate() {
                let places = field.map_or(&[][..], |label| self.places(own, label));
                records.region(places.first().copied().unwrap_or(Region::NOWHERE));
                for region in places.iter().skip(1) {
                    records.other_region(at, *region);
                }
            }
        }
        records.record(After::Every, |at, take| {
            let label = match self.fields.fields[at] {
                Ok(label) => label,
                Err(place) => {
                    let text = self.place(own, place);
                    return take.text(text.as_bytes(), Form::Text).map_err(Wrong::Value);
                }
            };
            self.take(own, label, take).map_err(Wrong::Value)
        })
    }

    /// Add the value of the label at a position, or say why there is none.
    pub(super) fn take(&self, own: &Document, label: usize, take: &mut Take<'_>) -> Checked<()> {
        let sought = &self.fields.labels[label];
        let kept = own.labels[label].kept(sought);
        match &kept.value {
            Some((_, text, _)) => take.text(text.as_bytes(), Form::Text),
            None => take
                .missing(None)
                .map_err(|error| Box::new(error.with_remediation(why_missing(sought, kept)))),
        }
    }

    /// Where the document says the value of a label, in the order of the pages, or where it was
    /// looked for.
    fn places<'d>(&self, own: &'d Document, label: usize) -> &'d [Region] {
        let kept = own.labels[label].kept(&self.fields.labels[label]);
        match (&kept.value, &kept.empty) {
            (Some((_, _, places)), _) => places,
            (None, Some(place)) => std::slice::from_ref(place),
            (None, None) => &[],
        }
    }

    /// Those of them on one page: on that at a position, or else on the first that has some.
    /// Many rows of a document over many pages would have too many places otherwise.
    pub(super) fn places_near<'d>(
        &self,
        own: &'d Document,
        label: usize,
        page: usize,
    ) -> &'d [Region] {
        let all = self.places(own, label);
        let of_page = |number: u32| {
            let from = all.partition_point(|place| place.page < number);
            let to = all.partition_point(|place| place.page <= number);
            &all[from..to]
        };
        match of_page(page as u32 + 1) {
            [] => all.first().map_or(all, |first| of_page(first.page)),
            own => own,
        }
    }

    /// What the place column of a document says.
    pub(super) fn place(&self, own: &Document, column: PdfColumn) -> String {
        let number = match column {
            PdfColumn::File => self.file,
            PdfColumn::LastPage => own.last,
            _ => own.first,
        };
        (number + 1).to_string()
    }

    pub(super) fn describe(&self, going: &Going) -> LabelsRead {
        let names = self.fields.labels.iter().map(|label| label.name.clone());
        LabelsRead(names.zip(going.counts.iter().copied()).collect())
    }
}

fn why_missing(sought: &Sought, kept: &Kept) -> String {
    let name = &sought.name;
    match (kept.found, kept.is_above_text, &sought.rule.said) {
        (0, _, Said::Relative(_)) => format!(
            "No page has all boundary texts of {name}. Check below, above, right_of and left_of with inspect. If some documents do not have it, declare the field nullable."
        ),
        (0, _, _) => format!(
            "No page has the label {name}. Write it as the page does, with the same letters, or say how the page writes it with text in labels of the binding. Use inspect to see the labels. If some documents do not have it, declare the field nullable."
        ),
        (_, true, _) => format!(
            "The label {name} is there, and there is no value where the binding looks for it. Text is below the label: if that is the value, set labels to {{\"{name}\": \"below\"}} in the binding."
        ),
        (_, false, _) => format!(
            "The label {name} is there, and there is no value where the binding looks for it. Say in labels of the binding where the value is, with box if it is far away, below/above/right_of/left_of relative to other texts, or area for a fixed rectangle. If some documents have none, declare the field nullable."
        ),
    }
}

impl Kept {
    /// Add what later pages have.
    fn append(&mut self, later: Self, taken: Taken) {
        self.found += later.found;
        self.without_value += later.without_value;
        self.is_above_text |= later.is_above_text;
        self.empty = self.empty.or(later.empty);
        let unclear = match taken {
            Taken::Only => self.unclear.or(later.unclear),
            Taken::First if self.value.is_some() => self.unclear,
            Taken::First => self.unclear.or(later.unclear),
            Taken::Last if later.value.is_some() => later.unclear,
            Taken::Last => later.unclear.or(self.unclear),
        };
        self.unclear = unclear;
        self.other = self.other.or(later.other);
        match (&mut self.value, later.value) {
            (_, None) => {}
            (own, Some(value)) if own.is_none() || taken == Taken::Last => {
                self.more_lines = later.more_lines;
                *own = Some(value);
            }
            (Some((_, own, places)), Some((page, text, more))) if taken == Taken::Only => {
                match *own == text {
                    true => {
                        self.more_lines += later.more_lines;
                        places.extend(more);
                    }
                    false => {
                        self.other.get_or_insert(page);
                    }
                }
            }
            _ => {}
        }
    }
}
