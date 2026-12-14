//! Text operations of an expression: cut, join, replace and pad. Positions count
//! characters, which are Unicode code points and not bytes.
use crate::model::{Error, Phase, Result};
use smol_str::{SmolStr, SmolStrBuilder, StrExt};

/// The longest text that joining or replacing makes, in bytes. Operations nest, and each
/// can multiply the length of the one inside it.
const LONGEST: usize = 1 << 20;

/// The longest text a recipe can pad to, in characters.
pub(crate) const LONGEST_PAD: u32 = 1000;

fn fits(bytes: usize) -> Result<()> {
    if bytes <= LONGEST {
        return Ok(());
    }
    Err(Error::new(
        "TEXT_TOO_LONG",
        Phase::Execution,
        format!("the text would be {bytes} bytes long, and the most is {LONGEST}"),
    ))
}

/// The byte at which character `position` starts. A negative position counts back from
/// the end, and one outside the text is its nearest end.
fn offset(text: &str, position: i64) -> usize {
    let from = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    if position >= 0 {
        let mut starts = text.char_indices();
        starts
            .nth(from(position.unsigned_abs()))
            .map_or(text.len(), |(at, _)| at)
    } else {
        let mut starts = text.char_indices().rev();
        starts
            .nth(from(position.unsigned_abs() - 1))
            .map_or(0, |(at, _)| at)
    }
}

/// The characters from `start` up to but not including `end`, or to the end of the text.
pub(crate) fn slice(text: &str, start: i64, end: Option<i64>) -> &str {
    let start = offset(text, start);
    let end = end.map_or(text.len(), |end| offset(text, end));
    text.get(start..end).unwrap_or("")
}

/// Part number `index` of the text between separators, counted from 0, or back from the
/// last when negative. There may be no such part.
pub(crate) fn part<'a>(text: &'a str, separator: &str, index: i64) -> Option<&'a str> {
    let mut parts = text.split(separator);
    let index = if index >= 0 {
        usize::try_from(index).ok()?
    } else {
        // Counted from the front too: splitting from the back can cut a run of
        // repeated separators in other places.
        let back = usize::try_from(index.unsigned_abs()).ok()?;
        parts.clone().count().checked_sub(back)?
    };
    parts.nth(index)
}

/// `values` with `separator` between them.
pub(crate) fn join(values: &[SmolStr], separator: &str) -> Result<SmolStr> {
    let between = separator.len() * values.len().saturating_sub(1);
    fits(values.iter().map(|v| v.len()).sum::<usize>() + between)?;
    let mut joined = SmolStrBuilder::new();
    for (i, value) in values.iter().enumerate() {
        if i > 0 {
            joined.push_str(separator);
        }
        joined.push_str(value);
    }
    Ok(joined.finish())
}

/// The text with every `old` in it replaced by `new`.
pub(crate) fn replace(text: &str, old: &str, new: &str) -> Result<SmolStr> {
    if new.len() > old.len() {
        let found = text.matches(old).count();
        fits(text.len() + found.saturating_mul(new.len() - old.len()))?;
    }
    Ok(text.replace_smolstr(old, new))
}

/// The text made `length` characters long with `fill`, before it or after it. A text
/// that is as long already is unchanged.
pub(crate) fn pad(text: &str, length: u32, fill: &str, before: bool) -> SmolStr {
    let missing = (length as usize).saturating_sub(text.chars().count());
    let mut padded = SmolStrBuilder::new();
    if !before {
        padded.push_str(text);
    }
    for _ in 0..missing {
        padded.push_str(fill);
    }
    if before {
        padded.push_str(text);
    }
    padded.finish()
}
