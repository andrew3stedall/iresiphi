//! Locates the declaration a malformed recipe document fails on.
//!
//! Serde names a character offset and its own internal types, which mean
//! nothing to someone who built the recipe in Python or TypeScript. When a
//! document does not parse, this walks it to the innermost declaration that
//! fails by itself and names that declaration instead. It runs only after a
//! parse failure.
use crate::model::{
    Allocation, Column, Error, Expr, Feature, Field, GroupAggregate, Key, Output, Phase,
    Population, Recipe, Relationship, Source, Type,
};
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

const EXPRESSION_FIX: &str = "Write a constant as a literal (build.lit(2) in Python) and a field as a reference (build.ref(source, field) in Python).";
const TYPE_FIX: &str = "Declare the type as an object, such as {\"kind\":\"decimal\"} (build.decimal_type() in Python).";
const DIVISION_FIX: &str = "Add a scale from 0 to 38, such as \"scale\":4 (a.divide(b, scale=4) in Python, a.divide(b, {scale: 4}) in TypeScript).";

struct Fault {
    at: String,
    reason: String,
    remediation: Option<&'static str>,
}

/// The diagnostic for text that is not a JSON document at all.
pub(crate) fn not_json(cause: &serde_json::Error) -> Error {
    invalid(format!("the recipe document is not valid JSON: {cause}")).with_remediation(
        "Supply the text of a saved .iresiphi document, or a declaration made with the builders.",
    )
}

/// The diagnostic for a JSON document that is not a recipe.
pub(crate) fn not_a_recipe(document: &Json, cause: &serde_json::Error) -> Error {
    let Some(fault) = recipe(document) else {
        return invalid(cause.to_string());
    };
    let mut message = if fault.at.is_empty() {
        fault.reason
    } else {
        format!("{}: {}", fault.at, fault.reason)
    };
    // Builders emit one line, where a position says nothing. It helps in a
    // document someone edits by hand.
    if cause.line() > 1 {
        message.push_str(&format!(
            " (line {} column {})",
            cause.line(),
            cause.column()
        ));
    }
    let error = invalid(message);
    match fault.remediation {
        Some(remediation) => error.with_remediation(remediation),
        None => error,
    }
}

fn invalid(message: String) -> Error {
    Error::new("INVALID_RECIPE", Phase::Validation, message)
}

/// The fault in `value` read as a `T`: the one `inner` finds in a nested
/// declaration, or else the one at `value` itself.
fn fault<T: DeserializeOwned>(
    value: &Json,
    at: &str,
    inner: impl FnOnce() -> Option<Fault>,
) -> Option<Fault> {
    let cause = serde_json::from_value::<T>(value.clone()).err()?;
    inner().or_else(|| {
        Some(Fault {
            at: at.into(),
            reason: cause.to_string(),
            remediation: None,
        })
    })
}

/// The first fault among the items of the list `key`, each named by its
/// declared ID or name where it has one.
fn items(
    parent: &Json,
    at: &str,
    key: &str,
    check: impl Fn(&Json, &str) -> Option<Fault>,
) -> Option<Fault> {
    let list = match &parent[key] {
        Json::Null => return None,
        Json::Array(list) => list,
        value => {
            return Some(Fault {
                at: join(at, key),
                reason: format!("expected a list, found {}", found(value)),
                remediation: None,
            });
        }
    };
    list.iter().enumerate().find_map(|(index, item)| {
        let label = match item["id"].as_str().or_else(|| item["name"].as_str()) {
            Some(name) => format!("{name:?}"),
            None => index.to_string(),
        };
        check(item, &format!("{}[{label}]", join(at, key)))
    })
}

/// The fault in the optional expression `key`.
fn optional(parent: &Json, at: &str, key: &str) -> Option<Fault> {
    match &parent[key] {
        Json::Null => None,
        value => expression(value, &join(at, key)),
    }
}

fn join(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.into()
    } else {
        format!("{at}.{key}")
    }
}

fn recipe(value: &Json) -> Option<Fault> {
    fault::<Recipe>(value, "", || {
        items(value, "", "sources", source)
            .or_else(|| {
                items(value, "", "relationships", |v, at| {
                    fault::<Relationship>(v, at, || {
                        key(v, at, "from_keys").or_else(|| key(v, at, "to_keys"))
                    })
                })
            })
            .or_else(|| {
                items(value, "", "features", |v, at| {
                    fault::<Feature>(v, at, || optional(v, at, "expr"))
                })
            })
            .or_else(|| {
                items(value, "", "populations", |v, at| {
                    fault::<Population>(v, at, || optional(v, at, "filter"))
                })
            })
            .or_else(|| items(value, "", "outputs", output))
    })
}

/// The fault in the list of keys `name`, of which each is a field's name or an expression.
fn key(value: &Json, at: &str, name: &str) -> Option<Fault> {
    items(value, at, name, |v, at| match v {
        Json::Object(_) => expression(v, at),
        _ => fault::<Key>(v, at, || None),
    })
}

fn source(value: &Json, at: &str) -> Option<Fault> {
    fault::<Source>(value, at, || {
        let fields = value["projection"]["fields"].as_object()?;
        fields.iter().find_map(|(name, field)| {
            let at = format!("{at}.projection.fields[{name:?}]");
            fault::<Field>(field, &at, || {
                data_type(field.get("data_type")?, &join(&at, "data_type"))
            })
        })
    })
}

fn output(value: &Json, at: &str) -> Option<Fault> {
    fault::<Output>(value, at, || {
        items(value, at, "columns", |v, at| {
            fault::<Column>(v, at, || optional(v, at, "expr"))
        })
        .or_else(|| optional(value, at, "eligibility"))
        .or_else(|| optional(value, at, "filter"))
        .or_else(|| {
            items(value, at, "aggregates", |v, at| {
                fault::<GroupAggregate>(v, at, || {
                    optional(v, at, "expr").or_else(|| optional(v, at, "filter"))
                })
            })
        })
        .or_else(|| {
            items(value, at, "computed", |v, at| {
                fault::<Column>(v, at, || optional(v, at, "expr"))
            })
        })
        .or_else(|| {
            items(value, at, "allocations", |v, at| {
                fault::<Allocation>(v, at, || {
                    optional(v, at, "weight").or_else(|| optional(v, at, "recipient_filter"))
                })
            })
        })
    })
}

fn expression(value: &Json, at: &str) -> Option<Fault> {
    if !value.is_object() {
        return Some(Fault {
            at: at.into(),
            reason: format!("expected an expression, found {}", found(value)),
            remediation: Some(EXPRESSION_FIX),
        });
    }
    fault::<Expr>(value, at, || {
        // Every key under which an operation holds another expression.
        [
            "left",
            "right",
            "expr",
            "condition",
            "then",
            "otherwise",
            "date",
            "valid_from",
            "valid_to",
            "filter",
        ]
        .iter()
        .find_map(|key| optional(value, at, key))
        .or_else(|| items(value, at, "values", expression))
        .or_else(|| data_type(value.get("data_type")?, &join(at, "data_type")))
        .or_else(|| unscaled_division(value, at))
    })
}

/// A division that does not say how many decimal places its result keeps.
fn unscaled_division(value: &Json, at: &str) -> Option<Fault> {
    (value["op"] == "divide" && value["scale"].is_null()).then(|| Fault {
        at: at.into(),
        reason: "a division must declare its scale, the number of decimal places to keep".into(),
        remediation: Some(DIVISION_FIX),
    })
}

fn data_type(value: &Json, at: &str) -> Option<Fault> {
    if !value.is_object() {
        return Some(Fault {
            at: at.into(),
            reason: format!("expected a data type, found {}", found(value)),
            remediation: Some(TYPE_FIX),
        });
    }
    fault::<Type>(value, at, || None)
}

/// A short description of a value found where a declaration belongs.
fn found(value: &Json) -> String {
    const SHOWN: usize = 40;
    match value {
        Json::String(text) if text.chars().count() > SHOWN => "a long string".into(),
        Json::String(text) => format!("the string {text:?}"),
        Json::Number(number) => format!("the number {number}"),
        Json::Bool(value) => format!("the boolean {value}"),
        Json::Null => "null".into(),
        Json::Array(_) => "a list".into(),
        Json::Object(_) => "an object".into(),
    }
}
