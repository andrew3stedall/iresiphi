//! Turn the text of a file into UTF-8 from the encoding its binding declares.
use super::{budgets::limit, check_cancel, err};
use crate::model::*;
use encoding_rs::{DecoderResult, Encoding, REPLACEMENT, UTF_8, UTF_16LE, X_USER_DEFINED};
use std::sync::atomic::AtomicBool;

pub(super) const ENCODING: &str = "encoding";

/// A declared encoding.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum TextEncoding {
    Named(&'static Encoding),
    /// UTF-16 in the byte order that the mark at the start of the file gives.
    Utf16,
}

impl TextEncoding {
    /// The encoding `binding` declares, which is UTF-8 unless it says otherwise.
    pub(super) fn from_binding(binding: &Binding) -> Result<Self> {
        let Some(declared) = binding.settings.get(ENCODING) else {
            return Ok(Self::Named(UTF_8));
        };
        let unknown = || {
            err(
                "INVALID_BINDING",
                format!(
                    "{ENCODING} {declared} is not known; use a name such as \"utf-8\", \"windows-1252\", \"utf-16\" or \"shift_jis\""
                ),
            )
        };
        let label = declared.as_str().ok_or_else(unknown)?;
        match Encoding::for_label(label.as_bytes()).ok_or_else(unknown)? {
            encoding if encoding == REPLACEMENT || encoding == X_USER_DEFINED => Err(unknown()),
            // Plain UTF-16 does not say which byte comes first.
            encoding if encoding == UTF_16LE && !label.trim().eq_ignore_ascii_case("utf-16le") => {
                Ok(Self::Utf16)
            }
            encoding => Ok(Self::Named(encoding)),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Named(encoding) => encoding.name(),
            Self::Utf16 => "UTF-16",
        }
    }

    pub(super) fn is_utf8(self) -> bool {
        self == Self::Named(UTF_8)
    }
}

fn invalid(why: String) -> Error {
    err("INVALID_CSV", why)
}

/// The encoding of a file, as its binding declares it and the mark at its start, if there is
/// one, allows.
pub(super) fn encoding_of(binding: &Binding, file: &[u8]) -> Result<&'static Encoding> {
    let declared = TextEncoding::from_binding(binding)?;
    Ok(match (declared, Encoding::for_bom(file)) {
        (TextEncoding::Named(encoding), None) => encoding,
        (TextEncoding::Named(encoding), Some((marked, _))) if marked == encoding => encoding,
        (TextEncoding::Utf16, Some((marked, _))) if marked != UTF_8 => marked,
        (TextEncoding::Utf16, None) => {
            return Err(invalid(
                "the file does not start with the mark that gives the byte order of UTF-16".into(),
            )
            .with_remediation("Declare the encoding as \"utf-16le\" or \"utf-16be\"."));
        }
        (_, Some((marked, _))) => {
            return Err(invalid(format!(
                "the file starts with the mark of a {} file, and is read as {}",
                marked.name(),
                declared.name()
            ))
            .with_remediation(format!(
                "Declare the encoding as \"{}\" in its binding.",
                marked.name().to_ascii_lowercase()
            )));
        }
    })
}

/// `file` in UTF-8. A UTF-8 file is returned as it is, for its reader to check.
pub(super) fn to_utf8(
    binding: &Binding,
    file: Vec<u8>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let encoding = encoding_of(binding, &file)?;
    if encoding == UTF_8 {
        return Ok(file);
    }
    let unreadable = |at: usize| {
        invalid(format!("byte {at} is not {} text", encoding.name()))
            .with_remediation("Correct the encoding in the file's binding, or the file itself.")
    };
    let mark = Encoding::for_bom(&file);
    let text = &file[mark.map_or(0, |(_, length)| length)..];
    let skipped = file.len() - text.len();
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut utf8 = Vec::with_capacity(text.len());
    let mut buffer = vec![0; 1 << 16];
    let mut read = 0;
    loop {
        check_cancel(cancel)?;
        let (result, taken, written) =
            decoder.decode_to_utf8_without_replacement(&text[read..], &mut buffer, true);
        let start = read;
        read += taken;
        if let DecoderResult::Malformed(length, after) = result {
            let length = usize::from(length) + usize::from(after);
            return Err(unreadable((skipped + read).saturating_sub(length)));
        }
        let decoded = &buffer[..written];
        // Where a Windows code page has no character, the decoder gives a control
        // character. Each byte of such a page is one character.
        if encoding.is_single_byte() && encoding.name().starts_with("windows-") {
            let unassigned = |pair: &[u8]| pair[0] == 0xC2 && pair[1] < 0xA0;
            if let Some(at) = decoded.windows(2).position(unassigned) {
                let before = decoded[..at].iter().filter(|b| **b & 0xC0 != 0x80).count();
                return Err(unreadable(skipped + start + before));
            }
        }
        limit(
            utf8.len().saturating_add(written) <= policy.limits.file_bytes,
            "file bytes as UTF-8",
        )?;
        utf8.extend_from_slice(decoded);
        if result == DecoderResult::InputEmpty {
            return Ok(utf8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(encoding: &str, file: &[u8]) -> Result<String> {
        let binding =
            serde_json::json!({"path": "a", "adapter": "csv", "settings": {"encoding": encoding}});
        let policy = serde_json::json!({"allowed_read_roots": [], "allowed_output_roots": []});
        let binding = serde_json::from_value(binding).unwrap();
        let policy = serde_json::from_value(policy).unwrap();
        let cancel = AtomicBool::new(false);
        let text = to_utf8(&binding, file.to_vec(), &policy, &cancel)?;
        Ok(String::from_utf8(text).unwrap())
    }

    fn utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
        text.encode_utf16().flat_map(unit).collect()
    }

    #[test]
    fn text_is_read_in_the_declared_encoding() {
        let le = |text: &str| utf16(text, u16::to_le_bytes);
        let be = |text: &str| utf16(text, u16::to_be_bytes);
        for (encoding, file, text) in [
            ("windows-1252", b"caf\xE9 \x80".to_vec(), "café €"),
            ("latin1", b"\xE9".to_vec(), "é"),
            ("ISO-8859-15", b"\xA4".to_vec(), "€"),
            ("shift_jis", b"\x93\xFA\x96\x7B".to_vec(), "日本"),
            ("utf-16", le("\u{feff}é😀"), "é😀"),
            ("UTF-16", be("\u{feff}é😀"), "é😀"),
            ("utf-16le", le("\u{feff}é"), "é"),
            ("utf-16le", le("é"), "é"),
            ("utf-16be", be("é"), "é"),
            ("utf-8", "é".into(), "é"),
            ("windows-1252", vec![], ""),
        ] {
            assert_eq!(read(encoding, &file).unwrap(), text, "{encoding}");
        }
        // Longer than one step, with characters that take two and three bytes.
        let long = "é€x".repeat(50_000);
        assert_eq!(read("utf-16le", &le(&long)).unwrap(), long);
        assert_eq!(
            read("windows-1252", &b"\xE9\x80x".repeat(50_000)).unwrap(),
            long
        );
    }

    #[test]
    fn text_in_another_encoding_is_refused() {
        let mut late = b"\xE9".repeat(70_000);
        late.push(0x81);
        for (encoding, file, message) in [
            (
                "windows-1252",
                &b"ab\x81"[..],
                "byte 2 is not windows-1252 text",
            ),
            ("windows-1252", &late, "byte 70000 is not windows-1252 text"),
            (
                "windows-1252",
                b"\xEF\xBB\xBFa",
                "the file starts with the mark of a UTF-8 file, and is read as windows-1252",
            ),
            (
                "windows-1252",
                b"\xFF\xFEa\0",
                "the file starts with the mark of a UTF-16LE file, and is read as windows-1252",
            ),
            (
                "utf-8",
                b"\xFE\xFF\0a",
                "the file starts with the mark of a UTF-16BE file, and is read as UTF-8",
            ),
            (
                "utf-16be",
                b"\xFF\xFEa\0",
                "the file starts with the mark of a UTF-16LE file, and is read as UTF-16BE",
            ),
            (
                "utf-16",
                b"a\0",
                "the file does not start with the mark that gives the byte order of UTF-16",
            ),
            ("utf-16le", b"a\0b", "byte 2 is not UTF-16LE text"),
            ("utf-16le", b"a\0\0\xD8a\0", "byte 2 is not UTF-16LE text"),
            ("shift_jis", b"a\x93", "byte 1 is not Shift_JIS text"),
        ] {
            let error = read(encoding, file).unwrap_err();
            assert_eq!(
                (error.code.as_str(), error.message.as_str()),
                ("INVALID_CSV", message)
            );
        }
        for encoding in ["ascii-ish", "replacement", "x-user-defined", ""] {
            assert_eq!(read(encoding, b"a").unwrap_err().code, "INVALID_BINDING");
        }
    }
}
