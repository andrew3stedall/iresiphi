//! The real path of a file, written the way people and policies write paths.
//!
//! Windows gives real paths in a form of its own, `\\?\C:\data` for `C:\data`. The two
//! never compare as equal, and `\\?\C:` by itself cannot be looked up.
use std::path::{Path, PathBuf};

/// `path` with every link resolved. It has to exist.
pub(crate) fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let found = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(plain) = found.to_str().and_then(plain) {
        return Ok(plain.into());
    }
    Ok(found)
}

/// The ordinary spelling of a `\\?\` path, or nothing if it means another file or none.
#[cfg(any(windows, test))]
fn plain(verbatim: &str) -> Option<String> {
    let rest = verbatim.strip_prefix(r"\\?\")?;
    // Windows drops a dot or space that ends an ordinary name.
    if rest.split('\\').any(|name| name.ends_with(['.', ' '])) {
        return None;
    }
    if let Some(share) = rest.strip_prefix(r"UNC\") {
        return Some(format!(r"\\{share}"));
    }
    let drive = rest.as_bytes();
    (drive.len() >= 3 && drive[0].is_ascii_alphabetic() && drive[1..3] == *br":\")
        .then(|| rest.to_owned())
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn a_verbatim_path_is_written_plainly_only_when_it_names_the_same_file() {
        for (verbatim, expected) in [
            (r"\\?\C:\data\a.csv", Some(r"C:\data\a.csv")),
            (r"\\?\C:\", Some(r"C:\")),
            (r"\\?\UNC\server\share\a.csv", Some(r"\\server\share\a.csv")),
            (r"\\?\C:\data.\a.csv", None),
            (r"\\?\C:\data\a.csv ", None),
            (r"\\?\Volume{0a}\a.csv", None),
            (r"C:\data\a.csv", None),
        ] {
            assert_eq!(plain(verbatim).as_deref(), expected, "{verbatim}");
        }
    }
}
