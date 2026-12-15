//! Locates the declarations that a malformed recipe document fails on.
//!
//! Serde names a character offset and its own internal types, which mean nothing to
//! someone who built the recipe in Python or TypeScript, and it stops at the first
//! fault. When a document does not parse, this walks it to each innermost declaration
//! that fails by itself and names that declaration instead. It runs only after a parse
//! failure.
//!
//! Each faulty part is then replaced by something harmless or left out, so that the
//! checks of what a recipe means can run on the rest. What was replaced is recorded as
//! [`Broken`], and those checks leave out whatever relies on it.
use crate::model::{
    Allocation, Column, Error, Expr, Feature, Field, GroupAggregate, Key, Output, Phase,
    Population, Recipe, Relationship, Source, Type,
};
use crate::validation::Broken;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};

const EXPRESSION_FIX: &str = "Write a constant as a literal (build.lit(2) in Python) and a field as a reference (build.ref(source, field) in Python).";
const TYPE_FIX: &str = "Declare the type as an object, such as {\"kind\":\"decimal\"} (build.decimal_type() in Python).";
const DIVISION_FIX: &str = "Add a scale from 0 to 38, such as \"scale\":4 (a.divide(b, scale=4) in Python, a.divide(b, {scale: 4}) in TypeScript).";

/// Every key under which an operation holds another expression. `values` holds a list.
const OPERANDS: [&str; 14] = [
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
    "days",
    "months",
    "start",
    "end",
];

/// A word that the document had in place of `word`, which another fault already names.
/// The parts that hold it are replaced here without a fault of their own.
pub(crate) fn refused_word() -> Json {
    json!("\u{0}refused")
}

/// The diagnostic for text that is not a JSON document at all.
pub(crate) fn not_json(cause: &serde_json::Error) -> Error {
    invalid(format!("the recipe document is not valid JSON: {cause}")).with_remediation(
        "Supply the text of a saved .iresiphi document, or a declaration made with the builders.",
    )
}

fn invalid(message: String) -> Error {
    Error::new("INVALID_RECIPE", Phase::Validation, message)
}

/// What can still be read of a document that is not a recipe.
pub(crate) struct Readable {
    /// What is wrong with the document.
    pub(crate) faults: Vec<Error>,
    /// The recipe without its faulty parts, and what those are. None when too little is
    /// left to check.
    pub(crate) rest: Option<(Recipe, Broken)>,
}

/// Find what is wrong with a JSON document that is not a recipe.
pub(crate) fn readable(mut document: Json) -> Readable {
    let mut repair = Repair::default();
    repair.recipe(&mut document);
    let mut rest = None;
    match serde_json::from_value(document) {
        // Without its name, what refers to a declaration would be reported too.
        Ok(recipe) if !repair.unnamed => rest = Some((recipe, repair.broken)),
        Ok(_) => {}
        Err(cause) => repair.faults.push(invalid(cause.to_string())),
    }
    Readable {
        faults: repair.faults,
        rest,
    }
}

#[derive(Default)]
struct Repair {
    faults: Vec<Error>,
    broken: Broken,
    /// Set when a faulty part does not say what it is called.
    unnamed: bool,
}

/// A null fits wherever an expression does.
fn null_literal() -> Json {
    json!({"op": "literal", "value": {"kind": "null"}})
}

fn reads_as<T: DeserializeOwned>(value: &Json) -> Result<(), serde_json::Error> {
    serde_json::from_value::<T>(value.clone()).map(drop)
}

fn join(at: &str, key: &str) -> String {
    if at.is_empty() {
        key.into()
    } else {
        format!("{at}.{key}")
    }
}

/// What a declaration is called.
fn name(value: &Json, key: &str) -> Option<String> {
    value[key].as_str().map(str::to_owned)
}

impl Repair {
    fn fault(&mut self, at: &str, reason: String, remediation: Option<&str>) {
        let error = invalid(if at.is_empty() {
            reason
        } else {
            format!("{at}: {reason}")
        });
        self.faults.push(match remediation {
            Some(remediation) => error.with_remediation(remediation),
            None => error,
        });
    }

    /// Whether `value` now reads as a `T`, after its parts were repaired. If not, that
    /// is a fault of its own.
    fn sound<T: DeserializeOwned>(&mut self, value: &Json, at: &str) -> bool {
        match reads_as::<T>(value) {
            Ok(()) => true,
            Err(cause) => {
                self.fault(at, cause.to_string(), None);
                false
            }
        }
    }

    /// Repair each item of the list `key`, named by its declared ID or name where it has
    /// one, and leave out those that `keep` gives false for. False when it is no list.
    fn items(
        &mut self,
        parent: &mut Json,
        at: &str,
        key: &str,
        mut keep: impl FnMut(&mut Self, &mut Json, &str) -> bool,
    ) -> bool {
        let at = join(at, key);
        let list = match parent.get_mut(key) {
            None | Some(Json::Null) => return true,
            Some(Json::Array(list)) => list,
            Some(value) => {
                self.fault(
                    &at,
                    format!("expected a list, found {}", found(value)),
                    None,
                );
                *value = json!([]);
                return false;
            }
        };
        let mut index = 0;
        list.retain_mut(|item| {
            let label = match item["id"].as_str().or_else(|| item["name"].as_str()) {
                Some(name) => format!("{name:?}"),
                None => index.to_string(),
            };
            index += 1;
            keep(self, item, &format!("{at}[{label}]"))
        });
        true
    }

    /// Leave out a declaration that could not be repaired.
    fn leave_out(&mut self, value: &Json) -> bool {
        match name(value, "id") {
            Some(id) => {
                self.broken.ids.insert(id);
            }
            None => self.unnamed = true,
        }
        false
    }

    fn recipe(&mut self, value: &mut Json) {
        self.broken.repaired = true;
        let mut lists = true;
        lists &= self.items(value, "", "sources", Self::source);
        lists &= self.items(value, "", "relationships", Self::relationship);
        lists &= self.items(value, "", "features", Self::feature);
        lists &= self.items(value, "", "populations", |repair, v, at| {
            if reads_as::<Population>(v).is_ok() {
                return true;
            }
            repair.optional(v, at, "filter");
            repair.sound::<Population>(v, at) || repair.leave_out(v)
        });
        lists &= self.items(value, "", "outputs", Self::output);
        self.unnamed |= !lists;
    }

    fn source(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Source>(value).is_ok() {
            return true;
        }
        let id = name(value, "id").unwrap_or_default();
        let fields = value.pointer_mut("/projection/fields");
        if let Some(fields) = fields.and_then(Json::as_object_mut) {
            fields.retain(|name, field| {
                let at = format!("{at}.projection.fields[{name:?}]");
                let sound = self.field(field, &at);
                if !sound {
                    self.broken.fields.insert((id.clone(), name.clone()));
                }
                sound
            });
        }
        self.sound::<Source>(value, at) || self.leave_out(value)
    }
    fn field(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Field>(value).is_ok() {
            return true;
        }
        let typed = match value.get("data_type") {
            Some(data_type) => self.data_type(data_type, &join(at, "data_type")),
            None => true,
        };
        if !typed {
            value["data_type"] = json!({"kind": "string"});
        }
        self.sound::<Field>(value, at) && typed
    }

    fn relationship(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Relationship>(value).is_ok() {
            return true;
        }
        let mut read = true;
        for key in ["from_keys", "to_keys"] {
            let mut keys = true;
            let list = self.items(value, at, key, |repair, v, at| {
                keys &= match v {
                    Json::Object(_) => repair.expression(v, at),
                    _ => repair.sound::<Key>(v, at),
                };
                keys
            });
            read &= list && keys;
        }
        let sound = self.sound::<Relationship>(value, at);
        // Without one of its keys it would match other records.
        (read && sound) || self.leave_out(value)
    }

    fn feature(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Feature>(value).is_ok() {
            return true;
        }
        let read = self.optional(value, at, "expr");
        if !self.sound::<Feature>(value, at) {
            return self.leave_out(value);
        }
        if !read && let Some(id) = name(value, "id") {
            self.broken.ids.insert(id);
        }
        true
    }

    fn output(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Output>(value).is_ok() {
            return true;
        }
        let id = name(value, "id").unwrap_or_default();
        let unnamed = std::mem::take(&mut self.unnamed);
        let own = |name: Option<String>| name.map(|name| (id.clone(), name));
        let column = json!({"name": "", "expr": null_literal()});
        let mut lists = self.items(value, at, "columns", |repair, v, at| {
            let name = repair.part::<Column>(v, at, &["expr"], &column);
            repair.broken.columns.extend(own(name));
            true
        });
        self.optional(value, at, "eligibility");
        self.optional(value, at, "filter");
        lists &= self.items(value, at, "aggregates", |repair, v, at| {
            let mut measure = column.clone();
            measure["function"] = json!("count_non_null");
            let refused = v["function"] == refused_word();
            if refused {
                v["function"] = measure["function"].clone();
            }
            let broken = repair.part::<GroupAggregate>(v, at, &["expr", "filter"], &measure);
            let refused = refused.then(|| name(v, "name")).flatten();
            repair.broken.groups.extend(own(broken.or(refused)));
            true
        });
        lists &= self.items(value, at, "computed", |repair, v, at| {
            let name = repair.part::<Column>(v, at, &["expr"], &column);
            repair.broken.groups.extend(own(name));
            true
        });
        lists &= self.items(value, at, "allocations", |repair, v, at| {
            let parts = ["weight", "recipient_filter"];
            let name = repair.part::<Allocation>(v, at, &parts, &Json::Null);
            repair.broken.columns.extend(own(name));
            !v.is_null()
        });
        // What reads a part without a name relies on the whole output.
        let named = !std::mem::replace(&mut self.unnamed, unnamed);
        let sound = self.sound::<Output>(value, at);
        (lists && named && sound) || self.leave_out(value)
    }

    /// Repair a part of an output that has a name and holds expressions under
    /// `operands`. Put `instead` in its place, under its name, if it has another fault.
    /// Gives the name of one that was not sound.
    fn part<T: DeserializeOwned>(
        &mut self,
        value: &mut Json,
        at: &str,
        operands: &[&str],
        instead: &Json,
    ) -> Option<String> {
        if reads_as::<T>(value).is_ok() {
            return None;
        }
        let called = name(value, "name");
        let mut read = true;
        for key in operands {
            read &= self.optional(value, at, key);
        }
        if !self.sound::<T>(value, at) {
            read = false;
            *value = instead.clone();
            match &called {
                Some(name) if value.is_object() => value["name"] = json!(name),
                Some(_) => {}
                None => self.unnamed = true,
            }
        }
        called.filter(|_| !read)
    }

    /// Repair the expression `key`, if there is one.
    fn optional(&mut self, parent: &mut Json, at: &str, key: &str) -> bool {
        match parent.get_mut(key) {
            None | Some(Json::Null) => true,
            Some(value) => self.expression(value, &join(at, key)),
        }
    }

    /// Replace each faulty part of an expression by a null. False when that can change
    /// its type.
    fn expression(&mut self, value: &mut Json, at: &str) -> bool {
        if reads_as::<Expr>(value).is_ok() {
            return true;
        }
        if !value.is_object() {
            let reason = format!("expected an expression, found {}", found(value));
            self.fault(at, reason, Some(EXPRESSION_FIX));
            *value = null_literal();
            return false;
        }
        if value["op"] == refused_word() || value["value"]["kind"] == refused_word() {
            *value = null_literal();
            return false;
        }
        let mut read = true;
        for key in OPERANDS {
            // A slice counts characters under these words.
            if !(value["op"] == "slice" && ["start", "end"].contains(&key)) {
                read &= self.optional(value, at, key);
            }
        }
        let mut values = true;
        let list = self.items(value, at, "values", |repair, v, at| {
            values &= repair.expression(v, at);
            true
        });
        if !list {
            *value = null_literal();
            return false;
        }
        read &= values;
        if let Some(data_type) = value.get("data_type")
            && !self.data_type(data_type, &join(at, "data_type"))
        {
            *value = null_literal();
            return false;
        }
        // A division that does not say how many decimal places its result keeps.
        if value["op"] == "divide" && value["scale"].is_null() {
            let reason =
                "a division must declare its scale, the number of decimal places to keep".into();
            self.fault(at, reason, Some(DIVISION_FIX));
            value["scale"] = json!(0);
        }
        if !self.sound::<Expr>(value, at) {
            *value = null_literal();
            return false;
        }
        read
    }

    fn data_type(&mut self, value: &Json, at: &str) -> bool {
        if !value.is_object() {
            let reason = format!("expected a data type, found {}", found(value));
            self.fault(at, reason, Some(TYPE_FIX));
            return false;
        }
        value["kind"] != refused_word() && self.sound::<Type>(value, at)
    }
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
