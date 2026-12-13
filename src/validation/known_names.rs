//! What to suggest when a name is not known.

/// What to say after refusing the name `unknown`: the name it is close to, or every
/// name there is.
pub(crate) fn known_names(unknown: &str, known: &[&str]) -> String {
    let closest = known
        .iter()
        .map(|name| (edits(unknown, name), name))
        .min()
        .filter(|(edits, name)| edits * 2 <= name.chars().count());
    match closest {
        Some((_, name)) => format!("did you mean {name}?"),
        None => format!("it has {}", known.join(", ")),
    }
}

/// How many characters to insert, remove or replace to turn `a` into `b`.
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let replaced = diagonal + usize::from(x != *y);
            diagonal = row[j + 1];
            row[j + 1] = replaced.min(diagonal + 1).min(row[j] + 1);
        }
    }
    row[b.len()]
}
