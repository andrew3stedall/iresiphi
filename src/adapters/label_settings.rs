//! What a PDF binding says about the labels of a document: how the page writes each one, where its
//! value is, and where another document starts in the same file. A label that the binding does not
//! mention is read by its name, with the value to its right. This is always compiled, so that a
//! binding is checked the same in every build.
use super::{
    err,
    formats::{DATE_FORMAT, NUMBER_FORMAT, TIMESTAMP_FORMAT, TIMEZONE},
    page_area::{CROP, Length, OUTSIDE, PAGES, PageArea, WITHIN, corners, counted, furthest},
};
use crate::columns::PageUnits;
use crate::model::*;
use crate::names::names;
use crate::text::RegexPattern;
use serde_json::Value as Json;
use std::collections::BTreeMap;

pub(super) const LABELS: &str = "labels";
pub(super) const STARTS_AT: &str = "starts_at";

const DIRECTION: &str = "direction";
const TEXT: &str = "text";
const REGEX: &str = "regex";
const BOX: &str = "box";
const LINES: &str = "lines";
const STOP_AT: &str = "stop_at";
const VALUE_REGEX: &str = "value_regex";
const TAKE: &str = "take";
const AREA: &str = "area";
const BELOW: &str = "below";
const ABOVE: &str = "above";
const RIGHT_OF: &str = "right_of";
const LEFT_OF: &str = "left_of";
const RULE: [&str; 13] = [
    AREA,
    BELOW,
    ABOVE,
    RIGHT_OF,
    LEFT_OF,
    DIRECTION,
    TEXT,
    REGEX,
    BOX,
    LINES,
    STOP_AT,
    VALUE_REGEX,
    TAKE,
];

/// The settings of a document, beside those that every PDF has.
pub(super) const DOCUMENT_SETTINGS: &[&str] = &[
    LABELS,
    STARTS_AT,
    PAGES,
    CROP,
    WITHIN,
    OUTSIDE,
    DATE_FORMAT,
    TIMESTAMP_FORMAT,
    TIMEZONE,
    NUMBER_FORMAT,
];

names! {
    /// Where a value is from its label.
    pub(super) enum Direction {
        Right = "right",
        Below = "below",
        Left = "left",
        Above = "above",
    }
}

names! {
    /// Which value counts when a label is there several times with other ones.
    pub(super) enum Taken {
        /// None: all have to say the same.
        Only = "only",
        First = "first",
        Last = "last",
    }
}

/// Text landmarks that bound a dynamic search area on a page.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
#[derive(Clone, Default)]
pub(super) struct RelativeBounds {
    pub(super) below: Option<Vec<String>>,
    pub(super) above: Option<Vec<String>>,
    pub(super) right_of: Option<Vec<String>>,
    pub(super) left_of: Option<Vec<String>>,
}

/// How the page writes a label.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
#[derive(Clone)]
pub(super) enum Said {
    /// As one of these texts.
    Texts(Vec<String>),
    /// As this matches, which is made for where the value is.
    Pattern(RegexPattern),
    /// The value is in a fixed rectangle on the first page of each document.
    Area([Length; 4]),
    /// The value is enclosed between text landmarks on the page.
    Relative(RelativeBounds),
}

/// How one label is found, and its value.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
#[derive(Clone)]
pub(super) struct LabelRule {
    pub(super) said: Said,
    /// None when the binding does not say, which means to the right where that is clear.
    pub(super) direction: Option<Direction>,
    /// Where the value is from the edge of the label that is next to it: the nearest and the
    /// furthest place, and from where to where across that.
    pub(super) offsets: Option<[Length; 4]>,
    /// The most lines that a value has.
    pub(super) lines: usize,
    /// The text before which a value ends.
    pub(super) stop_at: Option<String>,
    pub(super) value: Option<RegexPattern>,
    pub(super) taken: Taken,
}

impl LabelRule {
    /// What holds for a label that the binding says nothing of.
    pub(super) fn named(name: &str) -> Self {
        Self {
            said: Said::Texts(vec![name.to_owned()]),
            direction: None,
            offsets: None,
            lines: 1,
            stop_at: None,
            value: None,
            taken: Taken::Only,
        }
    }

    #[cfg_attr(not(feature = "pdf"), allow(dead_code))]
    pub(super) fn direction(&self) -> Direction {
        self.direction.unwrap_or(Direction::Right)
    }

    fn from_json(name: &str, value: &Json, units: PageUnits) -> Result<Self> {
        let wrong = |why: &str| invalid(format!("{LABELS} of {name}: {why}"));
        let mut rule = Self::named(name);
        let direction = |value: &Json| {
            let known = value.as_str().and_then(Direction::named);
            known.ok_or_else(|| {
                let known = words(Direction::ALL.iter().map(|each| each.as_str()));
                wrong(&format!("the direction must be one of {known}"))
            })
        };
        let Some(own) = value.as_object() else {
            rule.direction = Some(direction(value)?);
            return Ok(rule);
        };
        if let Some(key) = own.keys().find(|key| !RULE.contains(&key.as_str())) {
            let known = words(RULE.into_iter());
            return Err(wrong(&format!("there is no {key}, only {known}")));
        }
        let text = |key: &str| {
            let text = own.get(key).map(|value| {
                let text = value.as_str().filter(|text| !text.trim().is_empty());
                text.map(str::to_owned)
                    .ok_or_else(|| wrong(&format!("{key} must be a text that is not blank")))
            });
            text.transpose()
        };
        let texts_of = |key: &str| -> Result<Option<Vec<String>>> {
            let Some(value) = own.get(key) else {
                return Ok(None);
            };
            let texts = match value {
                Json::Array(texts) => texts.iter().map(Json::as_str).collect(),
                one => one.as_str().map(|one| vec![one]),
            };
            let texts = texts.filter(|texts| {
                !texts.is_empty() && texts.iter().all(|text| !text.trim().is_empty())
            });
            let texts =
                texts.ok_or_else(|| wrong(&format!("{key} must be a text, or a list of them")))?;
            Ok(Some(texts.into_iter().map(str::to_owned).collect()))
        };
        let has_relative = [BELOW, ABOVE, RIGHT_OF, LEFT_OF]
            .iter()
            .any(|key| own.contains_key(*key));
        if let Some(area) = own.get(AREA) {
            if has_relative
                || [TEXT, REGEX, DIRECTION, BOX, TAKE]
                    .iter()
                    .any(|key| own.contains_key(*key))
            {
                return Err(wrong(
                    "area cannot be combined with below, above, right_of, left_of, text, regex, direction, box or take",
                ));
            }
            rule.said =
                Said::Area(corners(AREA, area, units).map_err(|error| wrong(&error.message))?);
            rule.lines = usize::MAX;
        } else if has_relative {
            if [TEXT, REGEX, DIRECTION, BOX]
                .iter()
                .any(|key| own.contains_key(*key))
            {
                return Err(wrong(
                    "below, above, right_of and left_of cannot be combined with text, regex, direction or box",
                ));
            }
            rule.said = Said::Relative(RelativeBounds {
                below: texts_of(BELOW)?,
                above: texts_of(ABOVE)?,
                right_of: texts_of(RIGHT_OF)?,
                left_of: texts_of(LEFT_OF)?,
            });
            rule.lines = usize::MAX;
        }
        rule.direction = own.get(DIRECTION).map(direction).transpose()?;
        match (texts_of(TEXT)?, text(REGEX)?) {
            (Some(_), Some(_)) => {
                return Err(wrong(&format!("{TEXT} and {REGEX} do not go together")));
            }
            (None, Some(pattern)) => {
                // What is next to the value ends the match, and a colon is no part of the label.
                let used = match rule.direction() {
                    Direction::Right => format!("^(?:{pattern})"),
                    Direction::Below | Direction::Above => format!("^(?:{pattern})[\\s:#]*$"),
                    Direction::Left => format!("(?:{pattern})[\\s:#]*$"),
                };
                let used = RegexPattern::new(used);
                used.regex(Phase::Source)
                    .map_err(|_| wrong(&format!("{REGEX} is not a regular expression")))?;
                rule.said = Said::Pattern(used);
            }
            (Some(texts), None) => {
                rule.said = Said::Texts(texts);
            }
            (None, None) => {}
        }
        rule.offsets = own
            .get(BOX)
            .map(|value| offsets(value, units))
            .transpose()
            .map_err(|why| wrong(&why))?;
        if let Some(lines) = own.get(LINES) {
            rule.lines =
                counted(lines).ok_or_else(|| wrong(&format!("{LINES} must be a number from 1")))?;
        }
        rule.stop_at = text(STOP_AT)?;
        if let Some(pattern) = text(VALUE_REGEX)? {
            let pattern = RegexPattern::new(pattern);
            let found = pattern
                .regex(Phase::Source)
                .map_err(|_| wrong(&format!("{VALUE_REGEX} is not a regular expression")))?;
            // The first is the whole match.
            if found.captures_len() > 2 {
                return Err(wrong(&format!("{VALUE_REGEX} can have one group at most")));
            }
            rule.value = Some(pattern);
        }
        if let Some(taken) = own.get(TAKE) {
            rule.taken = (taken.as_str().and_then(Taken::named)).ok_or_else(|| {
                let known = words(Taken::ALL.iter().map(|each| each.as_str()));
                wrong(&format!("{TAKE} must be one of {known}"))
            })?;
        }
        Ok(rule)
    }
}

fn words<'w>(words: impl Iterator<Item = &'w str>) -> String {
    words.collect::<Vec<_>>().join(", ")
}

fn invalid(message: impl Into<String>) -> Error {
    err("INVALID_BINDING", message.into())
}

fn offsets(value: &Json, units: PageUnits) -> std::result::Result<[Length; 4], String> {
    let places = value.as_array().into_iter().flatten().map(Length::signed);
    let places = places.collect::<Option<Vec<_>>>().unwrap_or_default();
    let most = furthest(units);
    match <[Length; 4]>::try_from(places) {
        Ok(places)
            if places[0].0 >= 0
                && places[0] < places[1]
                && places[2] < places[3]
                && places.iter().all(|place| place.0.abs() <= most) =>
        {
            Ok(places)
        }
        _ => Err(format!(
            "{BOX} must be the nearest and the furthest place of the value from the label, and from where to where it is across that, in {units}, each a whole number or a text such as \"72.5\""
        )),
    }
}

/// What a binding says about the documents of a PDF.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
pub(super) struct DocumentSettings {
    /// The labels that the binding says something of, by the name that the recipe reads.
    pub(super) labels: BTreeMap<String, LabelRule>,
    /// The label whose value is another one for each document of a file.
    pub(super) starts_at: Option<String>,
    pub(super) area: PageArea,
    described: Vec<(&'static str, Json)>,
}

/// What the labels are read for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LabelsFor {
    Documents,
    /// The rows of tables, on which the labels around these are repeated.
    Rows,
}

impl DocumentSettings {
    pub(super) fn from_binding(
        binding: &Binding,
        units: PageUnits,
        read_for: LabelsFor,
        is_place: impl Fn(&str) -> bool,
    ) -> Result<Self> {
        let get = |key: &str| binding.settings.get(key);
        let mut labels = BTreeMap::new();
        if let Some(value) = get(LABELS) {
            let own = value.as_object().ok_or_else(|| {
                invalid(format!(
                    "{LABELS} must map labels to where their values are, such as {{\"Bill to\": \"below\"}}"
                ))
            })?;
            for (name, rule) in own {
                labels.insert(name.clone(), LabelRule::from_json(name, rule, units)?);
            }
        }
        let starts_at = get(STARTS_AT).map(|value| {
            let name = value.as_str().filter(|name| !name.trim().is_empty());
            name.map(str::to_owned)
                .ok_or_else(|| invalid(format!("{STARTS_AT} must be a label")))
        });
        let starts_at = starts_at.transpose()?;
        if let Some(rule) = starts_at.as_ref().and_then(|name| labels.get(name))
            && matches!(rule.said, Said::Area(_))
        {
            return Err(invalid(
                "starts_at must name a label that is found by its text, to tell the first page of each document apart",
            ));
        }
        if let Some(name) = labels.keys().chain(&starts_at).find(|name| is_place(name)) {
            return Err(invalid(format!(
                "{name} is the place of a record in the file, and no label"
            ))
            .with_remediation(
                "Give the label another name in the recipe, and write it in labels with text.",
            ));
        }
        // A part of the page is that of the table, and the labels are around it.
        let (keys, area) = match read_for {
            LabelsFor::Documents => (
                &[PAGES, CROP, WITHIN, OUTSIDE, LABELS, STARTS_AT][..],
                PageArea::from_binding(binding, units)?,
            ),
            LabelsFor::Rows => (&[LABELS, STARTS_AT][..], PageArea::default()),
        };
        let described = keys
            .iter()
            .copied()
            .filter_map(|key| Some((key, get(key)?.clone())));
        Ok(Self {
            labels,
            starts_at,
            area,
            described: described.collect(),
        })
    }

    pub(super) fn describe(&self) -> &[(&'static str, Json)] {
        &self.described
    }

    /// How a label is found that a field reads.
    pub(super) fn rule(&self, name: &str) -> LabelRule {
        let own = self.labels.get(name);
        own.cloned().unwrap_or_else(|| LabelRule::named(name))
    }
}
