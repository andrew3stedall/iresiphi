//! Which level of a nested JSON file each field of a source is read from.
use crate::model::*;

/// The levels a source reads, from the outermost in. Each is a JSON pointer in which `*`
/// stands for any element, so `/*/products/*` is each product of each invoice. The
/// document itself is `""`, and is listed only when a `header` field reads from it. The
/// last level is the one whose elements are the records. A source without an `array` has
/// one record for each row or file, and so only the level `""`.
pub(crate) fn levels(p: &Projection) -> Vec<String> {
    let Some(array) = &p.array else {
        return vec![String::new()];
    };
    let mut levels = vec![];
    if p.fields.values().any(|f| f.header) {
        levels.push(String::new());
    }
    let mut at = format!("{array}/*");
    for step in &p.each {
        let inner = format!("{at}{}/*", step.path);
        levels.push(std::mem::replace(&mut at, inner));
    }
    levels.push(at);
    levels
}

/// The level that `field` is read from, as [`levels`] writes it.
pub(crate) fn level_of(p: &Projection, field: &str) -> String {
    let mut levels = levels(p);
    if p.fields.get(field).is_some_and(|f| f.header) {
        return levels.swap_remove(0);
    }
    let inherits = |step: &ChildArray| step.inherit.iter().any(|f| f == field);
    let outward = match p.each.iter().position(inherits) {
        Some(step) => p.each.len() - step,
        None => 0,
    };
    levels.swap_remove(levels.len() - 1 - outward)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_field_is_at_the_level_it_is_read_from() {
        let field =
            |header| serde_json::json!({"path":"/x","data_type":{"kind":"string"},"header":header});
        let projection: Projection = serde_json::from_value(serde_json::json!({
            "array":"/invoices",
            "each":[{"path":"/products","inherit":["invoice"]},{"path":"/sales","inherit":["product"]}],
            "fields":{"supplier":field(true),"invoice":field(false),"product":field(false),"sale":field(false)}}))
        .unwrap();
        let expected = [
            ("supplier", ""),
            ("invoice", "/invoices/*"),
            ("product", "/invoices/*/products/*"),
            ("sale", "/invoices/*/products/*/sales/*"),
        ];
        assert_eq!(levels(&projection), expected.map(|(_, level)| level));
        for (field, level) in expected {
            assert_eq!(level_of(&projection, field), level);
        }
    }
}
