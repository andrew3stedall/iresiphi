//! Find the records of a table in the pages of its SQLite database file, whose format is
//! that of <https://www.sqlite.org/fileformat2.html>.
//!
//! The pages of a table form a tree: its inner pages name others, and the leaves hold the
//! records in the order of their rowids. The start of a record that is too long for a page
//! is in its leaf, and the rest in a chain of pages. Every number that the file gives is
//! checked before it is used, so a damaged file is given up.
use super::{GiveUp, Read};
use crate::columns::Span;
use std::ops::Range;

/// The first byte of an inner page of a table, and of a leaf.
const INNER: u8 = 5;
const LEAF: u8 = 13;
/// How many pages there are above a leaf at most. SQLite does not go deeper either.
const DEEPEST: usize = 19;

/// How the bytes of a database file are divided into pages, which are counted from 1.
#[derive(Clone, Copy)]
pub(super) struct Pages {
    size: usize,
    /// How much of a page is used. The rest of it is for extensions of SQLite.
    usable: usize,
    count: usize,
}

/// A record in a leaf.
pub(super) struct Cell {
    pub(super) rowid: i64,
    /// Where it starts in the file.
    pub(super) start: usize,
    /// Its size.
    pub(super) size: usize,
    /// How much of it is in the leaf, which is all of it for most.
    pub(super) here: usize,
}

/// The unsigned number in `N` bytes from `at` on.
#[inline(always)]
fn number<const N: usize>(bytes: &[u8], at: usize) -> Read<usize> {
    let bytes = bytes.get(at..at + N).ok_or(GiveUp)?;
    Ok(bytes
        .iter()
        .fold(0, |all, byte| all << 8 | usize::from(*byte)))
}

/// The number that starts at `at`, where nine bytes can be read, and where the next thing
/// starts. A small one takes a single byte.
#[inline(always)]
pub(super) fn varint(text: &[u8], at: usize) -> (u64, usize) {
    match text[at] {
        small @ 0..0x80 => (small.into(), at + 1),
        _ => long_varint(text, at),
    }
}

#[inline]
fn long_varint(text: &[u8], at: usize) -> (u64, usize) {
    let bytes: &[u8; 9] = text[at..at + 9]
        .try_into()
        .expect("the range has nine bytes");
    let mut value = 0;
    for (nth, byte) in bytes[..8].iter().enumerate() {
        value = value << 7 | u64::from(byte & 0x7f);
        if *byte < 0x80 {
            return (value, at + nth + 1);
        }
    }
    (value << 8 | u64::from(bytes[8]), at + 9)
}

impl Pages {
    /// The pages of `image`, which SQLite could open.
    pub(super) fn of(image: &[u8]) -> Read<Self> {
        // The largest size does not fit in its two bytes.
        let size = match number::<2>(image, 16)? {
            1 => 1 << 16,
            size => size,
        };
        let usable = size.saturating_sub(number::<1>(image, 20)?);
        if !size.is_power_of_two() || usable < 480 || image.len() > Span::MOST {
            return Err(GiveUp);
        }
        let mut count = image.len() / size;
        // The file says how many there are, unless something wrote it that did not know how.
        let said = number::<4>(image, 28)?;
        if said > 0 && number::<4>(image, 24)? == number::<4>(image, 92)? {
            count = count.min(said);
        }
        Ok(Self {
            size,
            usable,
            count,
        })
    }

    pub(super) fn size(&self) -> usize {
        self.size
    }

    /// Where page `number` starts in the file, and what is used of it.
    #[inline]
    fn page<'t>(&self, image: &'t [u8], number: usize) -> Read<(usize, &'t [u8])> {
        // Tables other than that of the names start after the first page.
        if number < 2 || number > self.count {
            return Err(GiveUp);
        }
        let start = (number - 1) * self.size;
        Ok((start, &image[start..start + self.usable]))
    }

    /// How many cells `page` has: in a leaf the records, and in an inner page those that name
    /// other pages.
    fn cells(&self, page: &[u8]) -> Read<usize> {
        let cells = number::<2>(page, 3)?;
        // One takes four bytes or more, and two that say where it is.
        match cells <= (self.size - 8) / 6 {
            true => Ok(cells),
            false => Err(GiveUp),
        }
    }

    /// The leaves of the table that starts at page `root`, in the order of their records.
    pub(super) fn leaves(&self, image: &[u8], root: u32) -> Read<Vec<u32>> {
        let mut leaves = Vec::new();
        // The next page to look at is the last of these.
        let mut waiting = vec![(root as usize, 0)];
        while let Some((number, depth)) = waiting.pop() {
            let (_, page) = self.page(image, number)?;
            let cells = self.cells(page)?;
            // Only a table without records has an empty page.
            if cells == 0 && (depth > 0 || page[0] != LEAF) || depth > DEEPEST {
                return Err(GiveUp);
            }
            match page[0] {
                LEAF => leaves.push(number as u32),
                INNER => {
                    waiting.push((self::number::<4>(page, 8)?, depth + 1));
                    for nth in (0..cells).rev() {
                        let cell = self::number::<2>(page, 12 + 2 * nth)?;
                        waiting.push((self::number::<4>(page, cell)?, depth + 1));
                    }
                }
                _ => return Err(GiveUp),
            }
            // No page is in a tree twice.
            if leaves.len() + waiting.len() > self.count {
                return Err(GiveUp);
            }
        }
        Ok(leaves)
    }

    /// Do `each` with every record of the leaf `number`, in order. Sixteen bytes and more
    /// follow the file in `text`.
    #[inline]
    pub(super) fn records(
        &self,
        text: &[u8],
        number: u32,
        mut each: impl FnMut(Cell) -> Read<()>,
    ) -> Read<()> {
        let (page_start, page) = self.page(text, number as usize)?;
        let places = page.get(8..8 + 2 * self.cells(page)?).ok_or(GiveUp)?;
        let most_here = self.usable - 35;
        for place in places.chunks_exact(2) {
            let place = usize::from(place[0]) << 8 | usize::from(place[1]);
            if place >= self.usable {
                return Err(GiveUp);
            }
            let (size, at) = varint(text, page_start + place);
            let (rowid, start) = varint(text, at);
            let size = usize::try_from(size).map_err(|_| GiveUp)?;
            let here = match size <= most_here {
                true => size,
                false => self.here(size, text.len())?,
            };
            if start + here > page_start + self.usable {
                return Err(GiveUp);
            }
            each(Cell {
                rowid: rowid as i64,
                start,
                size,
                here,
            })?;
        }
        Ok(())
    }

    /// How much of a record of `size` bytes is in its leaf, when it does not fit there.
    #[cold]
    fn here(&self, size: usize, most: usize) -> Read<usize> {
        if size > most {
            return Err(GiveUp);
        }
        let least = (self.usable - 12) * 32 / 255 - 23;
        let here = least + (size - least) % (self.usable - 4);
        Ok(if here <= self.usable - 35 {
            here
        } else {
            least
        })
    }

    /// Add all of `cell` to `to`. `left` is how many pages may still be read for this, so
    /// that a chain that has no end is given up.
    pub(super) fn whole(
        &self,
        image: &[u8],
        cell: &Cell,
        to: &mut Vec<u8>,
        left: &mut usize,
    ) -> Read<Range<usize>> {
        let start = to.len();
        let end = start + cell.size;
        let here = cell.start..cell.start + cell.here;
        to.extend_from_slice(&image[here.clone()]);
        let mut next = number::<4>(image, here.end)?;
        while to.len() < end {
            *left = left.checked_sub(1).ok_or(GiveUp)?;
            let (_, page) = self.page(image, next)?;
            next = number::<4>(page, 0)?;
            let rest = (end - to.len()).min(self.usable - 4);
            to.extend_from_slice(&page[4..4 + rest]);
        }
        Ok(start..end)
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_takes_one_to_nine_bytes() {
        let read = |bytes: &[u8]| {
            let mut text = bytes.to_vec();
            text.resize(16, 0xff);
            varint(&text, 0)
        };
        assert_eq!(read(&[0]), (0, 1));
        assert_eq!(read(&[0x7f]), (127, 1));
        assert_eq!(read(&[0x81, 0]), (128, 2));
        assert_eq!(read(&[0xff, 0x7f]), (16383, 2));
        assert_eq!(read(&[0x81, 0x80, 0]), (16384, 3));
        assert_eq!(read(&[0xff; 9]), (u64::MAX, 9));
        assert_eq!(
            read(&[0x81, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 5]),
            (1 << 57 | 5, 9)
        );
    }
}
