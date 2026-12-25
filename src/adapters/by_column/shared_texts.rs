//! The texts that the cells of a workbook share: a cell says the number of its text.
use super::super::check_cancel;
use super::scan::PADDING;
use super::workbook::texts_of;
use super::xml_text::{Start, decoded, element_end, raw_text, start_of, trimmed};
use super::{GiveUp, Read};
use crate::columns::{Span, Spans};
use crate::model::Limits;
use std::sync::atomic::AtomicBool;

/// The texts, by where each stands in the part that has them.
#[derive(Default)]
pub(super) struct SharedTexts {
    file: Vec<u8>,
    /// Those that do not stand there the way they are.
    beside: Vec<u8>,
    spans: Vec<Span>,
}

/// What stands before a text and after it.
const BEFORE: [(&[u8], bool); 2] = [
    (b"<si><t>", true),
    (b"<si><t xml:space=\"preserve\">", false),
];
const AFTER: &[u8] = b"</t></si>";
const OPEN: &[u8] = b"<si>";
const CLOSE: &[u8] = b"</si>";

impl SharedTexts {
    /// Read the texts of a part of `len` bytes, which [`PADDING`] zeros follow in `file`.
    pub(super) fn read(
        file: Vec<u8>,
        len: usize,
        limits: &Limits,
        cancel: &AtomicBool,
    ) -> Read<Self> {
        debug_assert_eq!(file.len(), len + PADDING);
        let whole = std::str::from_utf8(&file[..len]).map_err(|_| GiveUp)?;
        if len > Span::MOST {
            return Err(GiveUp);
        }
        let mut at = match start_of(whole.as_bytes(), "sst", |_| Err(GiveUp))? {
            Start::Open(at) => at,
            Start::Empty(at) => {
                return match whole[at..].trim_ascii().is_empty() {
                    true => Ok(Self::default()),
                    false => Err(GiveUp),
                };
            }
        };
        let (mut beside, mut spans) = (Vec::new(), Vec::with_capacity(len / 32));
        // Which texts Calamine has to read, and what stands between their tags.
        let mut asked: Vec<(usize, Span)> = Vec::new();
        // Most texts are written as the one before.
        let mut way = 0;
        loop {
            if spans.len() % 65_536 == 0 {
                check_cancel(cancel).map_err(|_| GiveUp)?;
            }
            let rest = &file[at..];
            if !rest.starts_with(BEFORE[way].0) {
                way = 1 - way;
            }
            let (before, trims) = BEFORE[way];
            let text = rest.starts_with(before).then(|| {
                let start = at + before.len();
                let raw = raw_text(&file, start)?;
                let len = raw.end - start;
                if !file[raw.end..].starts_with(AFTER) || len > limits.field_bytes {
                    return Err(GiveUp);
                }
                at = raw.end + AFTER.len();
                Ok(match (raw.plain, trims) {
                    (true, false) => Some(Span::new(start, len)),
                    (true, true) => {
                        let (spaces, len) = trimmed(&file, start, len);
                        Some(Span::new(start + spaces, len))
                    }
                    (false, _) => decoded(&file[start..raw.end], trims, &mut beside),
                })
            });
            let from = file.len() - rest.len();
            match text {
                Some(Ok(Some(span))) => {
                    spans.push(span);
                    continue;
                }
                None if !rest.starts_with(OPEN) => break,
                _ => {}
            }
            let start = from + OPEN.len();
            let end = element_end(&file, start, CLOSE).ok_or(GiveUp)?;
            at = end + CLOSE.len();
            asked.push((spans.len(), Span::new(start, end - start)));
            spans.push(Span::default());
        }
        let after = file[at..len].strip_prefix(b"</sst>").ok_or(GiveUp)?;
        if !after.trim_ascii().is_empty() {
            return Err(GiveUp);
        }
        let mut own = Self {
            file,
            beside,
            spans,
        };
        own.ask(&asked, limits, cancel)?;
        Ok(own)
    }

    fn ask(&mut self, asked: &[(usize, Span)], limits: &Limits, cancel: &AtomicBool) -> Read<()> {
        if asked.is_empty() {
            return Ok(());
        }
        let items = asked.iter().map(|(_, at)| &self.file[at.start()..at.end()]);
        let texts = texts_of(items, limits, cancel)?;
        for ((nth, _), text) in asked.iter().zip(texts) {
            self.spans[*nth] = put_beside(&mut self.beside, text.as_bytes())?;
        }
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.spans.len()
    }

    /// Where text `nth` stands. None when there are not as many.
    #[inline(always)]
    pub(super) fn span(&self, nth: usize) -> Option<Span> {
        self.spans.get(nth).copied()
    }

    /// Text `nth`, when there are as many.
    pub(super) fn text(&self, nth: usize) -> Option<&[u8]> {
        let spans = self.spans.get(nth..)?;
        (!spans.is_empty()).then(|| self.at(spans).text(0))
    }

    /// The texts that stand at `spans`.
    pub(super) fn at<'t>(&'t self, spans: &'t [Span]) -> Spans<'t> {
        Spans::new(&self.file, &self.beside, spans, 1)
    }
}

/// Put a text beside those of a file, and give where it is.
pub(super) fn put_beside(beside: &mut Vec<u8>, text: &[u8]) -> Read<Span> {
    let start = beside.len();
    if start + text.len() > Span::MOST {
        return Err(GiveUp);
    }
    beside.extend_from_slice(text);
    Ok(Span::beside(start, text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(part: &str) -> Read<Vec<String>> {
        let mut file = part.as_bytes().to_vec();
        file.resize(part.len() + PADDING, 0);
        let mut limits = Limits::default();
        limits.field_bytes = 40;
        let texts = SharedTexts::read(file, part.len(), &limits, &AtomicBool::new(false))?;
        let spans: Vec<Span> = (0..texts.len())
            .map(|nth| texts.span(nth).unwrap())
            .collect();
        assert!(texts.span(texts.len()).is_none());
        let all = texts.at(&spans);
        let all = (0..spans.len()).map(|nth| String::from_utf8(all.text(nth).to_vec()).unwrap());
        Ok(all.collect())
    }

    #[test]
    fn texts_are_those_of_the_part_in_its_order() {
        let table = |items: &str| {
            let head = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\r\n";
            format!("{head}<sst xmlns=\"a\" count=\"9\" uniqueCount=\"8\">{items}</sst>")
        };
        let items = [
            "<si><t>plain</t></si>",
            "<si><t> a text of more than sixteen bytes\n</t></si>",
            "<si><t xml:space=\"preserve\"> spaced </t></si>",
            "<si><t>a &amp; b</t></si>",
            "<si><r><t>two </t></r><r><rPr><sz val=\"9\"/></rPr><t>runs</t></r></si>",
            "<si><t></t></si>",
            "<si><t/></si>",
            "<si/>",
            "<si><t>é</t></si>",
            "<si><t>_x005F_x000D_</t></si>",
        ];
        let expected = [
            "plain",
            "a text of more than sixteen bytes",
            " spaced ",
            "a & b",
            "tworuns",
            "",
            "",
            "",
            "é",
            "_x000D_",
        ];
        // An element without content is not read here.
        let readable: Vec<&str> = items.into_iter().filter(|item| *item != "<si/>").collect();
        let expected: Vec<&str> = (0..)
            .zip(expected)
            .filter(|(at, _)| *at != 7)
            .map(|(_, text)| text)
            .collect();
        assert_eq!(read(&table(&readable.concat())).unwrap(), expected);
        assert_eq!(read(&table(&items.concat())), Err(GiveUp));
        for count in 0..readable.len() {
            assert_eq!(
                read(&table(&readable[..count].concat())).unwrap(),
                expected[..count]
            );
        }
        assert_eq!(read("<sst xmlns=\"a\"/>").unwrap(), Vec::<String>::new());
        assert_eq!(read("<sst/>\n").unwrap(), Vec::<String>::new());
        for wrong in [
            String::new(),
            "<sst>".into(),
            "<a><sst></sst></a>".into(),
            table("<si><t>a</t></si> "),
            table("<si><t>a</t>"),
            table("<si><t>a</b></si>"),
            table("<!-- --><si><t>a</t></si>"),
            table("<si><t>a &unknown; b</t></si>"),
            table(&format!("<si><t>{}</t></si>", "x".repeat(41))),
            table(&format!("<si><r><t>{}</t></r></si>", "x".repeat(41))),
            table("<si><t>a</t></si>") + "a",
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?><sst></sst>".into(),
        ] {
            assert_eq!(read(&wrong), Err(GiveUp), "{wrong}");
        }
    }
}
