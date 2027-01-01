//! Python bindings.
//!
//! Opaque handles own Rust state: a [`Recipe`], a [`Catalog`] or a finished
//! [`RunReport`]. Python inputs (recipe declarations, bindings, policy) are
//! converted once into Rust-owned JSON on the calling thread and parsed by the
//! same Rust model as the Rust API; no worker ever sees a Python object, buffer
//! or callback. Results are materialized as *copies*, one bounded batch per
//! call: `int` for Int64, `decimal.Decimal` built from the exact decimal text,
//! `datetime.date`, `str`, `bool` and `None`. Nothing passes through a float.
//!
//! A run executes on a dedicated Rust thread while the calling thread detaches
//! from the interpreter. While the worker is pending, the caller re-attaches
//! on a signal wakeup or after [`SIGNAL_CHECK`] to run Python signal handlers.
//! A `KeyboardInterrupt` requests cancellation through
//! the run's shared [`CancellationToken`], waits for the worker to finish and
//! raises `iresiphi.errors.RunInterrupted` (a `KeyboardInterrupt` subclass)
//! carrying the run report.
//!
//! No Python code runs while a handle's mutex is held: a thread that held it while
//! the interpreter switched threads would freeze every other user of the handle.
//! `Recipe`, `Catalog` and `RunResult` keep their value in a [`guarded::Guarded`], and
//! the iterators their position, which enforces this. Errors and Python objects are
//! built after it returns. So an iterator first claims its next records under the lock
//! ([`PyRun::claim`]) and then copies them, and each record goes to one caller.
use crate::{
    Cancellation, CancellationToken, Error, ExecutionContext, Policy, Recipe, RunPhase, RunReport,
    RunStatus,
    access::Access,
    model::{Catalog, Phase, Severity, Value},
    validation::{CheckStatus, DataChecks},
};
use pyo3::{
    exceptions::{PyKeyboardInterrupt, PyRuntimeError, PyUnicodeEncodeError},
    prelude::*,
    sync::PyOnceLock,
    types::{
        PyBool, PyBytes, PyDate, PyDict, PyFloat, PyInt, PyIterator, PyList, PyMapping, PyString,
        PyTuple, iter::BoundDictIterator,
    },
};
use serde_json::Value as Json;
use std::{
    collections::BTreeMap,
    io::Write,
    ops::Range,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};

/// For the module's own memory. Python and other extensions keep theirs.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Longest interval between signal checks while a Python caller waits on a run.
/// A caller must see Ctrl-C take effect within 100 ms, so this stays under it.
const SIGNAL_CHECK: Duration = Duration::from_millis(50);
/// Hard cap on rows copied into Python per batch.
const MAX_BATCH_ROWS: usize = 8192;

mod guarded {
    use pyo3::{Python, sync::MutexExt};
    use std::sync::Mutex;

    /// The Rust value behind a Python handle. No Python code may run while its lock
    /// is held: no Python API call, no `PyErr`, no import, and no creation or drop
    /// of a Python object.
    ///
    /// Python code can switch threads. The next thread could then wait for this lock
    /// while it holds the interpreter, which the lock's holder needs to go on, and
    /// the process would freeze. So [`Guarded::with`] is the only way to the value,
    /// and its closure must be `Send`: one that captures `Python<'_>` or
    /// `Bound<'_, _>` does not compile. Return a Rust value or error from the
    /// closure, and convert it to Python afterwards.
    ///
    /// Never put a `Py<T>` in here. It is `Send`, so the compiler allows it, but
    /// dropping one can run Python code.
    pub(super) struct Guarded<T>(Mutex<T>);

    impl<T> Guarded<T> {
        pub(super) fn new(value: T) -> Self {
            Self(Mutex::new(value))
        }
        /// Run `f` on the value under the lock. The interpreter is released while
        /// this waits for another thread. A poisoned lock is used as it is.
        pub(super) fn with<R>(&self, py: Python<'_>, f: impl FnOnce(&mut T) -> R + Send) -> R {
            let mut guard = self
                .0
                .lock_py_attached(py)
                .unwrap_or_else(|e| e.into_inner());
            f(&mut guard)
        }
    }
}
use guarded::Guarded;

// ---------------------------------------------------------------------------
// Errors: every failure is an `iresiphi.errors` exception carrying a full record.

fn record(code: &str, phase: Phase, message: impl Into<String>) -> Error {
    Error::new(code, phase, message).completed()
}

/// Build the Python exception for a diagnostic record. `class` names a class in
/// `iresiphi.errors`; `report` is the owning run handle, when there is one.
fn raise(py: Python<'_>, class: &str, error: &Error, report: Option<Py<PyRun>>) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let classes = py.import("iresiphi.errors")?;
        let mut value = serde_json::to_value(error)
            .map_err(|e| PyRuntimeError::new_err(format!("INTERNAL_ERROR: {e}")))?;
        let report_id = report.as_ref().and_then(|r| r.get().run_id_unchecked(py));
        value["report_id"] = report_id.clone().map(Json::String).unwrap_or(Json::Null);
        let record = json_to_py(py, &value)?;
        let instance = classes.getattr(class)?.call1((record, report, report_id))?;
        Ok(PyErr::from_value(instance))
    };
    build().unwrap_or_else(|failure| {
        let fallback = PyRuntimeError::new_err(format!("{}: {}", error.code, error.message));
        fallback.set_cause(py, Some(failure));
        fallback
    })
}
fn iresiphi_error(py: Python<'_>, error: &Error) -> PyErr {
    let class = if error.code == "HANDLE_CLOSED" {
        "HandleClosedError"
    } else {
        "IresiphiError"
    };
    raise(py, class, error, None)
}
fn closed_error(py: Python<'_>, handle: &str) -> PyErr {
    iresiphi_error(
        py,
        &record(
            "HANDLE_CLOSED",
            Phase::Python,
            format!("the {handle} handle is closed"),
        )
        .with_subject(handle.to_string())
        .with_remediation(
            "Use values returned before close, or open a new handle; closed handles release their Rust state.",
        ),
    )
}

// ---------------------------------------------------------------------------
// Python -> Rust: only portable declarative values cross the boundary.

fn non_portable(place: &str, message: impl Into<String>) -> Error {
    record("NON_PORTABLE", Phase::Portability, message)
        .with_subject(if place.is_empty() { "/" } else { place }.to_string())
        .with_remediation(
            "Recipes, bindings and policies are portable data: use str, int, bool, None, lists, dicts and the tagged literal builders in iresiphi.build. Host callbacks, floats and live objects are rejected.",
        )
}

/// What Python says went wrong, without the text that could not be encoded.
fn python_fault(py: Python<'_>, error: &PyErr) -> String {
    if error.is_instance_of::<PyUnicodeEncodeError>(py) {
        "Python string encoding failed".into()
    } else {
        error.to_string()
    }
}

/// How many dicts and lists a portable value may have inside each other before it is taken to
/// contain itself. The reader of a recipe or policy document allows no more than this.
const PORTABLE_DEPTH: usize = 127;

/// Convert a Python value into JSON, rejecting anything host-only. Exact numeric
/// domains must already be tagged strings (see `iresiphi.build.lit`).
fn py_to_json(value: &Bound<'_, PyAny>) -> Result<Json, Error> {
    portable(value, None)
}

/// A dict or list that is being converted.
enum Open<'py> {
    Object {
        rest: BoundDictIterator<'py>,
        /// The key of the value that is being converted.
        key: Option<Bound<'py, PyString>>,
        map: serde_json::Map<String, Json>,
    },
    Array {
        rest: Bound<'py, PyIterator>,
        items: Vec<Json>,
    },
}

impl<'py> Open<'py> {
    fn new(value: &Bound<'py, PyAny>) -> PyResult<Option<Self>> {
        if let Ok(dict) = value.cast::<PyDict>() {
            return Ok(Some(Self::Object {
                rest: dict.iter(),
                key: None,
                map: serde_json::Map::new(),
            }));
        }
        if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
            return Ok(Some(Self::Array {
                rest: value.try_iter()?,
                items: Vec::new(),
            }));
        }
        Ok(None)
    }

    /// The next value in it that is to be converted. The bytes that `memory` holds are copied to
    /// `contents`, and their position there is left in their place.
    fn next(
        &mut self,
        py: Python<'py>,
        contents: &mut Option<&mut Vec<Vec<u8>>>,
    ) -> Result<Option<Bound<'py, PyAny>>, String> {
        let fault = |error: PyErr| python_fault(py, &error);
        let (rest, next_key, map) = match self {
            Self::Array { rest, .. } => return rest.next().transpose().map_err(fault),
            Self::Object { rest, key, map } => (rest, key, map),
        };
        for (key, item) in rest {
            let key = key.cast_into::<PyString>();
            let key = key.map_err(|_| "object keys must be str".to_owned())?;
            let text = key.to_str().map_err(fault)?;
            if text == "memory"
                && let Some(contents) = contents.as_deref_mut()
                && let Ok(bytes) = item.cast::<PyBytes>()
            {
                map.insert(text.to_owned(), contents.len().into());
                contents.push(bytes.as_bytes().to_vec());
                continue;
            }
            *next_key = Some(key);
            return Ok(Some(item));
        }
        Ok(None)
    }

    /// Keep the converted value that [`Open::next`] gave.
    fn add(&mut self, value: Json) {
        match self {
            Self::Array { items, .. } => items.push(value),
            Self::Object { key, map, .. } => {
                let key = key.take().expect("a value follows its key");
                map.insert(key.to_string_lossy().into_owned(), value);
            }
        }
    }

    fn close(self) -> Json {
        match self {
            Self::Array { items, .. } => Json::Array(items),
            Self::Object { map, .. } => Json::Object(map),
        }
    }
}

/// Where the value is that is being converted, as `/key/0`.
fn place(open: &[Open<'_>]) -> String {
    place_within(open, usize::MAX)
}

/// [`place`], or its start when it is longer than `longest`.
fn place_within(open: &[Open<'_>], longest: usize) -> String {
    let mut place = String::new();
    for open in open {
        place.push('/');
        match open {
            Open::Array { items, .. } => place.push_str(&items.len().to_string()),
            Open::Object { key, .. } => {
                let key = key.as_ref().map(|key| key.to_string_lossy());
                place.push_str(&key.unwrap_or_default());
            }
        }
        if let Some((end, _)) = place.char_indices().nth(longest) {
            place.truncate(end);
            place.push_str("...");
            break;
        }
    }
    place
}

/// [`py_to_json`] for bindings, whose bytes in memory go to `contents`. This does not call
/// itself for the values inside others, because a thread can have too small a stack for that.
fn portable(
    value: &Bound<'_, PyAny>,
    mut contents: Option<&mut Vec<Vec<u8>>>,
) -> Result<Json, Error> {
    let py = value.py();
    let mut open: Vec<Open<'_>> = Vec::new();
    let mut value = value.clone();
    loop {
        let opened = Open::new(&value);
        let opened = opened.map_err(|error| non_portable(&place(&open), python_fault(py, &error)));
        let mut converted = match opened? {
            Some(_) if open.len() == PORTABLE_DEPTH => {
                // Each level of a value that contains itself adds to the place.
                return Err(non_portable(&place_within(&open, 80), TOO_DEEP));
            }
            Some(opened) => {
                open.push(opened);
                None
            }
            None => Some(portable_scalar(&value).map_err(|why| non_portable(&place(&open), why))?),
        };
        // The next value, after closing what has none left.
        value = loop {
            let Some(innermost) = open.last_mut() else {
                return Ok(converted.expect("nothing is open only when a value was converted"));
            };
            if let Some(converted) = converted.take() {
                innermost.add(converted);
            }
            match innermost.next(py, &mut contents) {
                Ok(Some(value)) => break value,
                Ok(None) => converted = open.pop().map(Open::close),
                Err(why) => {
                    open.pop();
                    return Err(non_portable(&place(&open), why));
                }
            }
        };
    }
}

/// A portable value that has no others in it, or why `value` is not one.
fn portable_scalar(value: &Bound<'_, PyAny>) -> Result<Json, String> {
    let fault = |error: PyErr| python_fault(value.py(), &error);
    if value.is_none() {
        return Ok(Json::Null);
    }
    if let Ok(flag) = value.cast::<PyBool>() {
        return Ok(Json::Bool(flag.is_true()));
    }
    if value.is_instance_of::<PyInt>() {
        let text = value.str().map_err(fault)?.to_string();
        return serde_json::from_str(&text).map_err(|e| e.to_string());
    }
    if value.is_instance_of::<PyFloat>() {
        return Err(
            "binary floating-point values are not exact; use iresiphi.build.lit(Decimal(...)) or a tagged decimal string".into(),
        );
    }
    if let Ok(text) = value.cast::<PyString>() {
        return Ok(Json::String(text.to_str().map_err(fault)?.to_owned()));
    }
    // os.PathLike (pathlib.Path) is accepted for binding paths and roots.
    if value.hasattr("__fspath__").unwrap_or(false) {
        let path = value.call_method0("__fspath__").map_err(fault)?;
        if let Ok(text) = path.cast::<PyString>() {
            return Ok(Json::String(text.to_str().map_err(fault)?.to_owned()));
        }
        return Err("only str file-system paths are supported".into());
    }
    let kind = value.get_type().name().map(|name| name.to_string());
    let kind = kind.unwrap_or_else(|_| "object".into());
    if matches!(kind.as_str(), "Decimal" | "date" | "datetime") {
        return Err(format!(
            "a bare {kind} has no declared type; wrap it with iresiphi.build.lit(...)"
        ));
    }
    if value.is_callable() {
        return Err(format!(
            "host-only callable {kind} cannot be saved or executed portably; Python callbacks are rejected"
        ));
    }
    Err(format!("{kind} is not a portable recipe value"))
}

/// Text for a Rust model parse: `str` is used verbatim (it is a document);
/// anything else must be portable declarative data.
fn document_text(value: &Bound<'_, PyAny>) -> Result<String, Error> {
    if let Ok(text) = value.cast::<PyString>() {
        return text
            .to_str()
            .map(str::to_owned)
            .map_err(|error| non_portable("", python_fault(text.py(), &error)));
    }
    Ok(py_to_json(value)?.to_string())
}

/// The bindings a call was given, and the contents they hold in memory.
fn binding_document(value: &Bound<'_, PyAny>) -> Result<(Json, Vec<Vec<u8>>), Error> {
    if value.is_instance_of::<PyString>() {
        let bindings = parse_argument(value, "INVALID_BINDING", Phase::Binding)?;
        return Ok((bindings, Vec::new()));
    }
    let mut contents = Vec::new();
    let bindings = portable(value, Some(&mut contents))?;
    Ok((bindings, contents))
}

/// Why a parsed value cannot be written as JSON.
enum Unwritable {
    /// What it holds, by type and never by value.
    Value(String),
    Python(PyErr),
}
impl From<PyErr> for Unwritable {
    fn from(error: PyErr) -> Self {
        Self::Python(error)
    }
}
impl From<pyo3::CastError<'_, '_>> for Unwritable {
    fn from(error: pyo3::CastError<'_, '_>) -> Self {
        Self::Python(error.into())
    }
}

/// How deep a parsed value may go before it is taken to contain itself. The reader allows
/// fewer levels.
const PARSED_DEPTH: usize = 512;

const TOO_DEEP: &str = "it is nested too deeply, or contains itself";

/// The largest power of ten of a `Decimal` that is written out in full. The reader refuses
/// an exponent, and says so.
const WRITTEN_POWER: i64 = 1000;

fn write_text(text: &Bound<'_, PyString>, out: &mut Vec<u8>) -> Result<(), Unwritable> {
    if let Ok(text) = text.to_str() {
        serde_json::to_writer(out, text).map_err(|e| PyRuntimeError::new_err(e.to_string()))?;
        return Ok(());
    }
    // Half of a surrogate pair, which a JSON escape can give, has no UTF-8.
    let escaped = text.py().import("json")?.call_method1("dumps", (text,))?;
    out.extend_from_slice(escaped.cast::<PyString>()?.to_str()?.as_bytes());
    Ok(())
}

/// Write what `json.loads` returns as JSON again. `json.dumps` cannot write a `Decimal`,
/// and writes some floats with an exponent, which the reader refuses. A float is written by
/// its shortest decimal digits.
fn write_parsed(
    value: &Bound<'_, PyAny>,
    depth: usize,
    out: &mut Vec<u8>,
) -> Result<(), Unwritable> {
    let py = value.py();
    let refuse = |what: String| Err(Unwritable::Value(what));
    const NOT_FINITE: &str = "that is NaN or infinite, which JSON cannot hold";
    if depth > PARSED_DEPTH {
        return refuse(TOO_DEEP.into());
    }
    if value.is_none() {
        out.extend_from_slice(b"null");
    } else if let Ok(flag) = value.cast::<PyBool>() {
        out.extend_from_slice(if flag.is_true() { b"true" } else { b"false" });
    } else if let Ok(text) = value.cast::<PyString>() {
        write_text(text, out)?;
    } else if value.is_instance_of::<PyInt>() {
        if let Ok(number) = value.extract::<i64>() {
            out.extend_from_slice(number.to_string().as_bytes());
        } else {
            let digits = py.get_type::<PyInt>().call_method1("__repr__", (value,))?;
            out.extend_from_slice(digits.cast::<PyString>()?.to_str()?.as_bytes());
        }
    } else if let Ok(number) = value.cast::<PyFloat>() {
        let number = number.value();
        if !number.is_finite() {
            return refuse(format!("it holds a float {NOT_FINITE}"));
        }
        let digits = number.to_string();
        out.extend_from_slice(digits.as_bytes());
        // As Python writes it, so that 5.0 is not taken for an integer.
        if !digits.contains('.') {
            out.extend_from_slice(b".0");
        }
    } else if let Ok(object) = value.cast::<PyMapping>() {
        out.push(b'{');
        for (index, item) in object.items()?.iter().enumerate() {
            let (key, item): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item.extract()?;
            let Ok(key) = key.cast::<PyString>() else {
                let kind = key.get_type().name()?;
                return refuse(format!("it has an object key of type {kind}, not text"));
            };
            if index > 0 {
                out.push(b',');
            }
            write_text(key, out)?;
            out.push(b':');
            write_parsed(&item, depth + 1, out)?;
        }
        out.push(b'}');
    } else if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
        out.push(b'[');
        for (index, item) in value.try_iter()?.enumerate() {
            if index > 0 {
                out.push(b',');
            }
            write_parsed(&item?, depth + 1, out)?;
        }
        out.push(b']');
    } else if value.is_instance(DECIMAL.import(py, "decimal", "Decimal")?)? {
        if !value.call_method0("is_finite")?.is_truthy()? {
            return refuse(format!("it holds a Decimal {NOT_FINITE}"));
        }
        let (_, digits, exponent): (Bound<'_, PyAny>, Bound<'_, PyTuple>, i64) =
            value.call_method0("as_tuple")?.extract()?;
        let written = digits.len() as i64 + exponent.abs() <= WRITTEN_POWER;
        let form = if written { "f" } else { "e" };
        let digits = value.call_method1("__format__", (form,))?;
        out.extend_from_slice(digits.cast::<PyString>()?.to_str()?.as_bytes());
    } else {
        let kind = value.get_type().name()?;
        return refuse(format!("it holds a {kind}, which JSON cannot hold"));
    }
    Ok(())
}

/// A parsed JSON value as the bytes of a document, or as text that says why it is not one.
/// A binding does not know its source, so the refusal is raised where the binding is used.
#[pyfunction]
fn json_document(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let mut bytes = Vec::new();
    match write_parsed(value, 0, &mut bytes) {
        Ok(()) => Ok(PyBytes::new(py, &bytes).into_any().unbind()),
        Err(Unwritable::Value(why)) => {
            let why = format!("the value given is not parsed JSON: {why}");
            Ok(PyString::new(py, &why).into_any().unbind())
        }
        Err(Unwritable::Python(error)) => Err(error),
    }
}

fn parse_argument<T: serde::de::DeserializeOwned>(
    value: &Bound<'_, PyAny>,
    code: &str,
    phase: Phase,
) -> Result<T, Error> {
    let text = document_text(value)?;
    serde_json::from_str(&text).map_err(|e| record(code, phase, e.to_string()))
}

// ---------------------------------------------------------------------------
// Rust -> Python: exact copies.

static DECIMAL: PyOnceLock<Py<pyo3::types::PyType>> = PyOnceLock::new();

fn decimal<'py>(py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyAny>> {
    DECIMAL.import(py, "decimal", "Decimal")?.call1((text,))
}

fn int_from_text<'py>(py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyAny>> {
    if let Ok(value) = text.parse::<i64>() {
        return Ok(value.into_pyobject(py)?.into_any());
    }
    py.get_type::<PyInt>().call1((text,))
}

/// Materialize one tagged scalar as an owned Python value.
fn value_to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Null => py.None().into_bound(py),
        Value::Boolean { value } => PyBool::new(py, *value).to_owned().into_any(),
        Value::String { value } => PyString::new(py, value).into_any(),
        Value::Int64 { value } => {
            let parsed: i64 = value.parse().map_err(|_| {
                iresiphi_error(
                    py,
                    &record(
                        "INVALID_VALUE",
                        Phase::Python,
                        "Int64 text is not a signed 64-bit integer",
                    ),
                )
            })?;
            parsed.into_pyobject(py)?.into_any()
        }
        Value::Decimal { value } => decimal(py, value)?,
        Value::Date { value } => {
            let date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| {
                iresiphi_error(
                    py,
                    &record("INVALID_VALUE", Phase::Python, "invalid calendar date"),
                )
            })?;
            use chrono::Datelike;
            if !(1..=9999).contains(&date.year()) {
                return Err(iresiphi_error(
                    py,
                    &record(
                        "VALUE_OUT_OF_RANGE",
                        Phase::Python,
                        "date year is outside datetime.date's 1..9999 range",
                    )
                    .with_remediation(
                        "Read this value from a bundle or the tagged evidence text; it is not representable as datetime.date.",
                    ),
                ));
            }
            PyDate::new(py, date.year(), date.month() as u8, date.day() as u8)?.into_any()
        }
        // Python datetime has microsecond precision. UTC text preserves every
        // timestamp the core can represent, as it does in the Node binding.
        Value::Timestamp { value } => PyString::new(py, value).into_any(),
    })
}

/// Plain JSON (manifests, diagnostics, evidence). Numbers keep their exact
/// lexical form: integers become `int`, anything else `decimal.Decimal`.
fn json_to_py<'py>(py: Python<'py>, value: &Json) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Json::Null => py.None().into_bound(py),
        Json::Bool(flag) => PyBool::new(py, *flag).to_owned().into_any(),
        Json::Number(number) => {
            let text = number.to_string();
            if text.contains(['.', 'e', 'E']) {
                decimal(py, &text)?
            } else {
                int_from_text(py, &text)?
            }
        }
        Json::String(text) => PyString::new(py, text).into_any(),
        Json::Array(items) => {
            let list = PyList::empty(py);
            for item in items {
                list.append(json_to_py(py, item)?)?;
            }
            list.into_any()
        }
        Json::Object(map) => {
            let dict = PyDict::new(py);
            for (key, item) in map {
                dict.set_item(key, json_to_py(py, item)?)?;
            }
            dict.into_any()
        }
    })
}

fn to_py<T: serde::Serialize>(py: Python<'_>, value: &T) -> PyResult<Py<PyAny>> {
    let value = serde_json::to_value(value)
        .map_err(|e| iresiphi_error(py, &record("INTERNAL_ERROR", Phase::Python, e.to_string())))?;
    Ok(json_to_py(py, &value)?.unbind())
}

// ---------------------------------------------------------------------------
// Recipe and catalog handles.

/// A validated, Rust-owned `.iresiphi` recipe.
#[pyclass(name = "Recipe", module = "iresiphi._native", frozen)]
struct PyRecipe {
    inner: Guarded<Option<Recipe>>,
}
impl PyRecipe {
    fn owned(recipe: Recipe) -> Self {
        Self {
            inner: Guarded::new(Some(recipe)),
        }
    }
    /// A copy of the recipe; the copy is what runs, so closing a handle never
    /// affects work already started.
    fn snapshot(&self, py: Python<'_>) -> PyResult<Recipe> {
        self.recipe(py, |r| r.clone())
    }
    /// Run `f` on the recipe under its lock; the closed error is built after.
    fn recipe<R: Send>(
        &self,
        py: Python<'_>,
        f: impl FnOnce(&mut Recipe) -> R + Send,
    ) -> PyResult<R> {
        self.inner
            .with(py, |slot| slot.as_mut().map(f))
            .ok_or_else(|| closed_error(py, "Recipe"))
    }
}
#[pymethods]
impl PyRecipe {
    /// Load from a `.iresiphi` JSON document (`str`) or portable declarative data
    /// (`dict` built with `iresiphi.build`). Rust performs all validation.
    #[new]
    fn new(py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Self> {
        let text = document_text(document).map_err(|e| iresiphi_error(py, &e))?;
        let recipe = Recipe::from_json(&text).map_err(|e| iresiphi_error(py, &e.completed()))?;
        Ok(Self::owned(recipe))
    }
    #[staticmethod]
    fn from_json(py: Python<'_>, text: &str) -> PyResult<Self> {
        let recipe = Recipe::from_json(text).map_err(|e| iresiphi_error(py, &e.completed()))?;
        Ok(Self::owned(recipe))
    }
    fn to_json(&self, py: Python<'_>) -> PyResult<String> {
        self.recipe(py, |r| r.to_json())?
            .map_err(|e| iresiphi_error(py, &e.completed()))
    }
    fn canonical_json(&self, py: Python<'_>) -> PyResult<String> {
        self.recipe(py, |r| r.canonical_json())?
            .map_err(|e| iresiphi_error(py, &e.completed()))
    }
    /// SHA-256 of the canonical JSON: the recipe's semantic identity.
    #[getter]
    fn hash(&self, py: Python<'_>) -> PyResult<String> {
        self.recipe(py, |r| r.hash())?
            .map_err(|e| iresiphi_error(py, &e.completed()))
    }
    #[getter]
    fn name(&self, py: Python<'_>) -> PyResult<String> {
        self.recipe(py, |r| r.name.clone())
    }
    #[getter]
    fn format_version(&self, py: Python<'_>) -> PyResult<String> {
        self.recipe(py, |r| r.format_version.clone())
    }
    /// The recipe as plain portable data (tagged literals stay tagged strings).
    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &self.snapshot(py)?)
    }
    /// `validate(recipe)` or, with bindings and policy, bound validation with
    /// `data_checks` `"none"` (default) or `"full"`.
    #[pyo3(signature = (bindings=None, policy=None, data_checks="none"))]
    fn validate(
        &self,
        py: Python<'_>,
        bindings: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
        data_checks: &str,
    ) -> PyResult<Py<PyAny>> {
        let recipe = self.snapshot(py)?;
        let data_checks = DataChecks::parse(data_checks)
            .map_err(|error| iresiphi_error(py, &error.completed()))?;
        let report = match (bindings, policy) {
            (None, None) => {
                if data_checks != DataChecks::None {
                    return Err(iresiphi_error(
                        py,
                        &record(
                            "MISSING_BINDING",
                            Phase::Validation,
                            "data checks require bindings",
                        ),
                    ));
                }
                crate::validate(&recipe)
            }
            (Some(bindings), policy) if data_checks == DataChecks::Full => {
                let Access {
                    bindings, policy, ..
                } = arguments(py, bindings, policy, None)?;
                // Full data checks execute the recipe: run them on a worker the
                // caller can interrupt, exactly like `ExecutionContext.run`.
                let token = CancellationToken::new();
                let worker_token = token.clone();
                let (report, signal) =
                    wait_for_worker(py, "iresiphi-validate", &token, move || {
                        crate::validation::validate_bound_with_cancel(
                            &recipe,
                            &bindings,
                            &policy,
                            data_checks,
                            &worker_token,
                        )
                    })?;
                if let Some(signal) = signal {
                    if !signal.is_instance_of::<PyKeyboardInterrupt>(py) {
                        // A user signal handler raised something else: keep its
                        // type and attach the report so it is not lost.
                        let _ = signal
                            .value(py)
                            .setattr("iresiphi_report", to_py(py, &report)?);
                        return Err(signal);
                    }
                    let error = report
                        .checks
                        .iter()
                        .find(|c| c.id == "data" && c.status == CheckStatus::Cancelled)
                        .and_then(|c| c.diagnostic.clone())
                        .unwrap_or_else(|| {
                            record(
                                "INTERRUPTED",
                                Phase::Python,
                                "KeyboardInterrupt arrived after validation had finished its data checks",
                            )
                        });
                    let err = raise(py, "RunInterrupted", &error, None);
                    err.set_cause(py, Some(signal));
                    return Err(err);
                }
                report
            }
            (Some(bindings), policy) => {
                let Access {
                    bindings, policy, ..
                } = arguments(py, bindings, policy, None)?;
                // Checking the schemas opens the sources: do that work detached.
                py.detach(move || {
                    crate::validation::validate_bound(&recipe, &bindings, &policy, data_checks)
                })
            }
            _ => {
                return Err(iresiphi_error(
                    py,
                    &record(
                        "INVALID_ARGUMENT",
                        Phase::Validation,
                        "a policy applies to bindings; supply them too",
                    ),
                ));
            }
        };
        to_py(py, &report)
    }
    #[pyo3(signature = (bindings=None, policy=None))]
    fn explain(
        &self,
        py: Python<'_>,
        bindings: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let recipe = self.snapshot(py)?;
        let explanation = match (bindings, policy) {
            (None, None) => crate::explain(&recipe),
            (Some(bindings), policy) => {
                let Access {
                    bindings, policy, ..
                } = arguments(py, bindings, policy, None)?;
                py.detach(move || crate::validation::explain_bound(&recipe, &bindings, &policy))
            }
            _ => {
                return Err(iresiphi_error(
                    py,
                    &record(
                        "INVALID_ARGUMENT",
                        Phase::Explain,
                        "a policy applies to bindings; supply them too",
                    ),
                ));
            }
        };
        to_py(py, &explanation)
    }
    /// This recipe drawn as one HTML page. With ``bindings``, sources that share a file
    /// are drawn as that file. With ``result``, each step shows its row counts.
    #[pyo3(signature = (bindings=None, result=None))]
    fn draw(
        &self,
        py: Python<'_>,
        bindings: Option<&Bound<'_, PyAny>>,
        result: Option<PyRef<'_, PyRun>>,
    ) -> PyResult<String> {
        let recipe = self.snapshot(py)?;
        let bindings = match bindings {
            Some(bindings) => Some(arguments(py, bindings, None, None)?.bindings),
            None => None,
        };
        let report = result.map(|result| result.report(py)).transpose()?;
        let counts = report.as_ref().map(|report| crate::Counts {
            manifest: &report.manifest,
            diagnostics: &report.diagnostics,
        });
        crate::draw(&recipe, bindings.as_ref(), counts).map_err(|e| iresiphi_error(py, &e))
    }
    /// Copy a catalog declaration into this recipe (self-contained bundling).
    #[pyo3(signature = (catalog, id, alias=None))]
    fn bundle_from(
        &self,
        py: Python<'_>,
        catalog: &PyCatalog,
        id: &str,
        alias: Option<&str>,
    ) -> PyResult<()> {
        let catalog = catalog.snapshot(py)?;
        self.recipe(py, |r| {
            let mut updated = r.clone();
            updated.bundle_from(&catalog, id, alias)?;
            *r = updated;
            Ok(())
        })?
        .map_err(|e: Error| iresiphi_error(py, &e.completed()))
    }
    #[pyo3(signature = (id, provenance=None))]
    fn bundle_definition(
        &self,
        py: Python<'_>,
        id: &str,
        provenance: Option<String>,
    ) -> PyResult<()> {
        self.recipe(py, |r| {
            let mut updated = r.clone();
            updated.bundle_definition(id, provenance)?;
            *r = updated;
            Ok(())
        })?
        .map_err(|e: Error| iresiphi_error(py, &e.completed()))
    }
    /// Write this recipe as a new, readable `.iresiphi` file with the same hash. An
    /// existing file is never replaced.
    fn save(&self, py: Python<'_>, path: PathBuf) -> PyResult<()> {
        let text = self
            .recipe(py, |r| r.to_readable_json())?
            .map_err(|e| iresiphi_error(py, &e.completed()))?;
        let mut file = std::fs::File::create_new(path)?;
        Ok(file.write_all(text.as_bytes())?)
    }
    /// An independent handle over a copy of this recipe.
    fn copy(&self, py: Python<'_>) -> PyResult<Self> {
        Ok(Self::owned(self.snapshot(py)?))
    }
    /// Release the Rust recipe. Repeated close is harmless.
    fn close(&self, py: Python<'_>) {
        // Taken under the lock, freed after it.
        let taken = self.inner.with(py, |slot| slot.take());
        drop(taken);
    }
    #[getter]
    fn closed(&self, py: Python<'_>) -> bool {
        self.inner.with(py, |slot| slot.is_none())
    }
    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        _kind: &Bound<'_, PyAny>,
        _value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> bool {
        self.close(py);
        false
    }
}

fn arguments(
    py: Python<'_>,
    bindings: &Bound<'_, PyAny>,
    policy: Option<&Bound<'_, PyAny>>,
    destination: Option<&std::path::Path>,
) -> PyResult<Access> {
    binding_document(bindings)
        .and_then(|(bindings, contents)| {
            let policy = policy
                .map(|policy| parse_argument(policy, "INVALID_POLICY", Phase::Policy))
                .transpose()?;
            crate::access::resolve_with(bindings, contents, policy, destination)
        })
        .map_err(|e| iresiphi_error(py, &e.completed()))
}

/// An in-memory catalog of reusable declarations.
#[pyclass(name = "Catalog", module = "iresiphi._native", frozen)]
struct PyCatalog {
    inner: Guarded<Option<Catalog>>,
}
impl PyCatalog {
    fn snapshot(&self, py: Python<'_>) -> PyResult<Catalog> {
        self.inner
            .with(py, |slot| slot.clone())
            .ok_or_else(|| closed_error(py, "Catalog"))
    }
}
#[pymethods]
impl PyCatalog {
    #[new]
    fn new(py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Self> {
        let catalog: Catalog = parse_argument(document, "INVALID_CATALOG", Phase::Catalog)
            .map_err(|e| iresiphi_error(py, &e))?;
        Ok(Self {
            inner: Guarded::new(Some(catalog)),
        })
    }
    fn close(&self, py: Python<'_>) {
        // Taken under the lock, freed after it.
        let taken = self.inner.with(py, |slot| slot.take());
        drop(taken);
    }
    #[getter]
    fn closed(&self, py: Python<'_>) -> bool {
        self.inner.with(py, |slot| slot.is_none())
    }
    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        _kind: &Bound<'_, PyAny>,
        _value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> bool {
        self.close(py);
        false
    }
}

// ---------------------------------------------------------------------------
// Cancellation.

/// The common run cancellation token. Clones share one request.
#[pyclass(name = "CancellationToken", module = "iresiphi._native", frozen)]
#[derive(Default)]
struct PyToken {
    inner: CancellationToken,
}
#[pymethods]
impl PyToken {
    #[new]
    fn new() -> Self {
        Self::default()
    }
    /// Request cancellation; safe from any thread, any number of times.
    fn cancel(&self) {
        self.inner.cancel();
    }
    #[getter]
    fn cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
    /// Cancel as soon as a run using this token enters `phase`
    /// (`"parse"`, `"join"`, `"write"` or `"committed"`).
    fn cancel_at(&self, py: Python<'_>, phase: &str) -> PyResult<()> {
        let phase = RunPhase::named(phase).ok_or_else(|| {
            iresiphi_error(
                py,
                &record(
                    "INVALID_ARGUMENT",
                    Phase::Cancellation,
                    format!("unknown run phase {phase:?}"),
                ),
            )
        })?;
        self.inner.cancel_at(phase);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Run results.

/// A finished run: status, manifest, diagnostics and (for memory runs) result
/// tables and evidence, owned by Rust until `close()`.
#[pyclass(name = "RunResult", module = "iresiphi._native", frozen)]
struct PyRun {
    inner: Guarded<Option<Arc<RunReport>>>,
    batch_rows: usize,
    batch_bytes: usize,
}
#[derive(Clone, Copy)]
enum Records {
    Table,
    Evidence,
}
impl PyRun {
    fn report(&self, py: Python<'_>) -> PyResult<Arc<RunReport>> {
        self.inner
            .with(py, |slot| slot.clone())
            .ok_or_else(|| closed_error(py, "RunResult"))
    }
    /// The run id, or `None` once closed. [`raise`] calls this, so it must not raise.
    fn run_id_unchecked(&self, py: Python<'_>) -> Option<String> {
        self.inner
            .with(py, |slot| slot.as_ref().map(|r| r.run_id.clone()))
    }
    fn limit(&self, py: Python<'_>, rows: Option<usize>) -> PyResult<usize> {
        let cap = self.batch_rows;
        match rows {
            None => Ok(cap),
            Some(0) => Err(iresiphi_error(
                py,
                &record(
                    "INVALID_ARGUMENT",
                    Phase::Python,
                    "batch rows must be positive",
                ),
            )),
            Some(rows) if rows > cap => Err(iresiphi_error(
                py,
                &record(
                    "RESOURCE_LIMIT",
                    Phase::Python,
                    format!("a batch of {rows} rows exceeds the batch row limit {cap}"),
                )
                .with_check("budget".to_string())
                .with_remediation("Ask for fewer rows at a time, up to the limit.")
                .with_loosening(format!(
                    "Raise limits.batch_rows in the policy. It goes up to {MAX_BATCH_ROWS}."
                )),
            )),
            Some(rows) => Ok(rows),
        }
    }
    fn table<'a>(
        py: Python<'_>,
        report: &'a RunReport,
        name: &str,
    ) -> PyResult<&'a crate::engine::Table> {
        report
            .table(name)
            .map_err(|error| iresiphi_error(py, &error.completed()))
    }
    /// The columns of a table in declared order.
    fn columns(report: &RunReport, name: &str) -> Vec<String> {
        report.manifest["schema"][name]["columns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|column| column["name"].as_str().map(str::to_owned))
            .collect()
    }
    /// Copy at most `rows` records starting at `offset`, stopping before the
    /// batch's decoded size would exceed the policy's per-batch byte budget.
    fn copy_batch<'py>(
        &self,
        py: Python<'py>,
        records: Records,
        name: &str,
        offset: usize,
        rows: Option<usize>,
    ) -> PyResult<Bound<'py, PyList>> {
        let rows = self.limit(py, rows)?;
        let report = self.report(py)?;
        let range = plan_batch(&report, records, name, offset, rows, self.batch_bytes)
            .map_err(|error| iresiphi_error(py, &error))?;
        copy_range(py, &report, records, name, range)
    }
    /// Claim the next records for one caller of a shared iterator. `None` is the end.
    ///
    /// The cursor moves under its lock, before anything is copied, so no two callers
    /// get the same record. An error leaves the cursor where it is, so every later
    /// call meets it again. The caller copies from the returned report, which a
    /// `close` in the meantime does not take away.
    fn claim(
        &self,
        py: Python<'_>,
        records: Records,
        name: &str,
        next: &Guarded<Option<usize>>,
        rows: usize,
    ) -> PyResult<Option<(Arc<RunReport>, Range<usize>)>> {
        let report = self.report(py)?;
        let claimed = next.with(py, |next| {
            let Some(offset) = *next else {
                return Ok(None);
            };
            let range = plan_batch(&report, records, name, offset, rows, self.batch_bytes)?;
            if range.is_empty() {
                *next = None;
                return Ok(None);
            }
            *next = Some(range.end);
            Ok(Some(range))
        });
        claimed
            .map(|range| range.map(|range| (report, range)))
            .map_err(|error| iresiphi_error(py, &error))
    }
}
/// The records of one batch: at most `rows` from `offset` on, and no more than
/// `batch_bytes` decoded bytes. Empty at the end. A record that is larger than
/// `batch_bytes` by itself is an error. Runs under a cursor's lock, so no Python here.
fn plan_batch(
    report: &RunReport,
    records: Records,
    name: &str,
    offset: usize,
    rows: usize,
    batch_bytes: usize,
) -> Result<Range<usize>, Error> {
    match records {
        Records::Table => {
            let table = report.table(name).map_err(|error| error.completed())?;
            plan(table, offset, rows, batch_bytes, |row| {
                Ok(row.iter().map(|(k, v)| k.len() + 16 + value_bytes(v)).sum())
            })
        }
        Records::Evidence => {
            let evidence = report
                .evidence_of(name)
                .map_err(|error| error.completed())?;
            plan(evidence, offset, rows, batch_bytes, |item| {
                crate::admission::evidence_size(item).map_err(|error| error.completed())
            })
        }
    }
}
/// [`plan_batch`] over the records themselves, each measured by `size`.
fn plan<T>(
    records: &[T],
    offset: usize,
    rows: usize,
    batch_bytes: usize,
    size: impl Fn(&T) -> Result<usize, Error>,
) -> Result<Range<usize>, Error> {
    let start = offset.min(records.len());
    let mut end = start;
    let mut bytes = 0usize;
    for item in records[start..].iter().take(rows) {
        let size = size(item)?;
        if size > batch_bytes {
            return Err(record(
                "RESOURCE_LIMIT",
                Phase::Python,
                format!(
                    "one record of {size} decoded bytes exceeds the batch byte limit {batch_bytes}"
                ),
            )
            .with_check("budget".to_string()));
        }
        if bytes + size > batch_bytes {
            break;
        }
        bytes += size;
        end += 1;
    }
    Ok(start..end)
}
/// Copy one row into Python: the columns in `order`, then any others.
fn copy_row<'py>(
    py: Python<'py>,
    order: &[String],
    row: &BTreeMap<String, Value>,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    for column in order {
        if let Some(value) = row.get(column) {
            dict.set_item(column, value_to_py(py, value)?)?;
        }
    }
    for (column, value) in row {
        if !order.contains(column) {
            dict.set_item(column, value_to_py(py, value)?)?;
        }
    }
    Ok(dict)
}
/// Copy the records of a range from [`plan_batch`] into Python.
fn copy_range<'py>(
    py: Python<'py>,
    report: &RunReport,
    records: Records,
    name: &str,
    range: Range<usize>,
) -> PyResult<Bound<'py, PyList>> {
    let list = PyList::empty(py);
    match records {
        Records::Table => {
            let order = PyRun::columns(report, name);
            for row in &PyRun::table(py, report, name)?[range] {
                list.append(copy_row(py, &order, row)?)?;
            }
        }
        Records::Evidence => {
            let evidence = report
                .evidence_of(name)
                .map_err(|error| iresiphi_error(py, &error.completed()))?;
            for item in &evidence[range] {
                list.append(json_to_py(py, item)?)?;
            }
        }
    }
    Ok(list)
}
fn value_bytes(value: &Value) -> usize {
    match value {
        Value::Null | Value::Boolean { .. } => 1,
        Value::Int64 { value }
        | Value::String { value }
        | Value::Decimal { value }
        | Value::Date { value }
        | Value::Timestamp { value } => value.len(),
    }
}
#[pymethods]
impl PyRun {
    #[getter]
    fn run_id(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.report(py)?.run_id.clone())
    }
    /// `succeeded`, `succeeded_with_unresolved`, `failed` or `cancelled`.
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.report(py)?.status.to_string())
    }
    #[getter]
    fn manifest(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &self.report(py)?.manifest)
    }
    #[getter]
    fn diagnostics(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        to_py(py, &self.report(py)?.diagnostics)
    }
    /// Names of the memory result tables.
    #[getter]
    fn outputs(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        Ok(self.report(py)?.tables.keys().cloned().collect())
    }
    /// Typed column schema of a memory result table: a list of
    /// `{"name": ..., "type": {"kind": ...}}`.
    fn schema(&self, py: Python<'_>, table: &str) -> PyResult<Py<PyAny>> {
        let report = self.report(py)?;
        Self::table(py, &report, table)?;
        to_py(py, &report.manifest["schema"][table]["columns"])
    }
    fn row_count(&self, py: Python<'_>, table: &str) -> PyResult<usize> {
        let report = self.report(py)?;
        Ok(Self::table(py, &report, table)?.len())
    }
    /// Number of evidence records of `kind` that the run made. After a run with a
    /// `destination` they are in that directory.
    #[pyo3(signature = (kind="primary"))]
    fn evidence_count(&self, py: Python<'_>, kind: &str) -> PyResult<usize> {
        let report = self.report(py)?;
        report
            .evidence_count(kind)
            .map_err(|error| iresiphi_error(py, &error.completed()))
    }
    /// Largest number of rows one batch may copy.
    #[getter]
    fn batch_row_limit(&self) -> usize {
        self.batch_rows
    }
    /// Copy one batch of rows from `table`. Returns a list of dicts.
    #[pyo3(signature = (table, offset=0, rows=None))]
    fn batch<'py>(
        &self,
        py: Python<'py>,
        table: &str,
        offset: usize,
        rows: Option<usize>,
    ) -> PyResult<Bound<'py, PyList>> {
        self.copy_batch(py, Records::Table, table, offset, rows)
    }
    /// Iterate over copied batches of `table`; each step copies one batch.
    #[pyo3(signature = (table, rows=None))]
    fn batches(
        slf: Py<Self>,
        py: Python<'_>,
        table: &str,
        rows: Option<usize>,
    ) -> PyResult<PyBatches> {
        let this = slf.get();
        let rows = this.limit(py, rows)?;
        Self::table(py, &*this.report(py)?, table)?;
        Ok(PyBatches {
            run: slf,
            records: Records::Table,
            name: table.to_owned(),
            rows,
            next: Guarded::new(Some(0)),
        })
    }
    /// Iterate over every row of `table`; each step copies one row.
    fn rows(slf: Py<Self>, py: Python<'_>, table: &str) -> PyResult<PyRows> {
        let report = slf.get().report(py)?;
        Self::table(py, &report, table)?;
        Ok(PyRows {
            run: slf,
            order: Self::columns(&report, table),
            name: table.to_owned(),
            next: Guarded::new(Some(0)),
        })
    }
    /// Copy one batch of evidence records (`primary`, `candidate`, `detail`,
    /// `allocation` or `duplicate`).
    /// Records are plain JSON; scalar values stay tagged exact text.
    #[pyo3(signature = (kind="primary", offset=0, rows=None))]
    fn evidence<'py>(
        &self,
        py: Python<'py>,
        kind: &str,
        offset: usize,
        rows: Option<usize>,
    ) -> PyResult<Bound<'py, PyList>> {
        self.copy_batch(py, Records::Evidence, kind, offset, rows)
    }
    #[pyo3(signature = (kind="primary", rows=None))]
    fn evidence_batches(
        slf: Py<Self>,
        py: Python<'_>,
        kind: &str,
        rows: Option<usize>,
    ) -> PyResult<PyBatches> {
        let this = slf.get();
        let rows = this.limit(py, rows)?;
        this.report(py)?
            .evidence_of(kind)
            .map_err(|error| iresiphi_error(py, &error.completed()))?;
        Ok(PyBatches {
            run: slf,
            records: Records::Evidence,
            name: kind.to_owned(),
            rows,
            next: Guarded::new(Some(0)),
        })
    }
    /// Release retained tables, evidence and the report. Values already copied
    /// into Python stay valid. Repeated close is harmless.
    fn close(&self, py: Python<'_>) {
        // Taken under the lock, freed after it.
        let taken = self.inner.with(py, |slot| slot.take());
        drop(taken);
    }
    #[getter]
    fn closed(&self, py: Python<'_>) -> bool {
        self.inner.with(py, |slot| slot.is_none())
    }
    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }
    fn __exit__(
        &self,
        py: Python<'_>,
        _kind: &Bound<'_, PyAny>,
        _value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> bool {
        self.close(py);
        false
    }
    fn __repr__(&self, py: Python<'_>) -> String {
        self.inner.with(py, |slot| match slot {
            Some(r) => format!("<iresiphi.RunResult {} {}>", r.run_id, r.status),
            None => "<iresiphi.RunResult closed>".into(),
        })
    }
}

/// Bounded iteration: each `next()` copies exactly one batch, which no other caller gets.
#[pyclass(name = "BatchIterator", module = "iresiphi._native", frozen)]
struct PyBatches {
    run: Py<PyRun>,
    records: Records,
    name: String,
    rows: usize,
    next: Guarded<Option<usize>>,
}
#[pymethods]
impl PyBatches {
    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }
    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyList>>> {
        let run = self.run.get();
        run.claim(py, self.records, &self.name, &self.next, self.rows)?
            .map(|(report, range)| copy_range(py, &report, self.records, &self.name, range))
            .transpose()
    }
}

/// Every row of a table in turn: each `next()` copies one row, which no other caller gets.
#[pyclass(name = "RowIterator", module = "iresiphi._native", frozen)]
struct PyRows {
    run: Py<PyRun>,
    /// Kept, since looking it up again for each row is slow.
    order: Vec<String>,
    name: String,
    next: Guarded<Option<usize>>,
}
#[pymethods]
impl PyRows {
    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }
    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyDict>>> {
        let run = self.run.get();
        run.claim(py, Records::Table, &self.name, &self.next, 1)?
            .map(|(report, range)| {
                let row = &PyRun::table(py, &report, &self.name)?[range.start];
                copy_row(py, &self.order, row)
            })
            .transpose()
    }
}

// ---------------------------------------------------------------------------
// Execution.

/// One execution context: one active run at a time (`RUN_BUSY` otherwise).
#[pyclass(name = "ExecutionContext", module = "iresiphi._native", frozen)]
#[derive(Default)]
struct PyContext {
    inner: Arc<ExecutionContext>,
}
#[pymethods]
impl PyContext {
    #[new]
    fn new() -> Self {
        Self::default()
    }
    /// Run `recipe` to memory results, or deliver a bundle at a NEW `destination`.
    ///
    /// Returns a `RunResult` for `succeeded`/`succeeded_with_unresolved`. A failed
    /// run raises `IresiphiError`; a cancelled run raises `RunCancelled`; a
    /// `KeyboardInterrupt` raises `RunInterrupted`. Each carries the run report.
    #[pyo3(signature = (recipe, bindings, policy=None, cancel=None, destination=None, *, bundle_format="csv"))]
    fn run(
        &self,
        py: Python<'_>,
        recipe: &PyRecipe,
        bindings: &Bound<'_, PyAny>,
        policy: Option<&Bound<'_, PyAny>>,
        cancel: Option<&PyToken>,
        destination: Option<PathBuf>,
        bundle_format: &str,
    ) -> PyResult<Py<PyRun>> {
        let format =
            crate::sink::BundleFormat::parse(bundle_format).map_err(|e| iresiphi_error(py, &e))?;
        if destination.is_none() && format != crate::sink::BundleFormat::Csv {
            return Err(iresiphi_error(
                py,
                &record(
                    "INVALID_BUNDLE_FORMAT",
                    Phase::Delivery,
                    "bundle_format requires a destination",
                ),
            ));
        }
        let recipe = recipe.snapshot(py)?;
        let Access {
            bindings,
            policy,
            destination,
        } = arguments(py, bindings, policy, destination.as_deref())?;
        let batch_rows = policy.limits.batch_rows.clamp(1, MAX_BATCH_ROWS);
        let batch_bytes = policy.limits.batch_bytes.max(1);
        let token = cancel.map(|c| c.inner.clone()).unwrap_or_default();
        let worker_token = token.clone();
        let context = self.inner.clone();
        let (report, signal) =
            wait_for_worker(py, "iresiphi-run", &token, move || match destination {
                Some(path) => context.run_bundle_with_format(
                    &recipe,
                    &bindings,
                    &policy,
                    &path,
                    format,
                    &worker_token,
                ),
                None => context.run(&recipe, &bindings, &policy, &worker_token),
            })?;
        let status = report.status;
        let primary = report
            .diagnostics
            .iter()
            .find(|d| d.severity == Severity::Error)
            .or_else(|| report.diagnostics.first())
            .cloned();
        let handle = Py::new(
            py,
            PyRun {
                inner: Guarded::new(Some(Arc::new(report))),
                batch_rows,
                batch_bytes,
            },
        )?;
        if let Some(signal) = signal {
            if !signal.is_instance_of::<PyKeyboardInterrupt>(py) {
                // A user signal handler raised something else: keep its type and
                // attach the report so the run is not lost.
                let _ = signal
                    .value(py)
                    .setattr("iresiphi_report", handle.clone_ref(py));
                return Err(signal);
            }
            let error = match (status, primary) {
                (RunStatus::Cancelled, Some(error)) => error,
                _ => record(
                    "INTERRUPTED",
                    Phase::Python,
                    format!(
                        "KeyboardInterrupt arrived after the run finished with status {status}; the result was not revoked"
                    ),
                ),
            };
            let err = raise(py, "RunInterrupted", &error, Some(handle));
            err.set_cause(py, Some(signal));
            return Err(err);
        }
        match status {
            RunStatus::Succeeded | RunStatus::SucceededWithUnresolved => Ok(handle),
            RunStatus::Cancelled => {
                let error = primary
                    .unwrap_or_else(|| record("CANCELLED", Phase::Execution, "run cancelled"));
                Err(raise(py, "RunCancelled", &error, Some(handle)))
            }
            RunStatus::Failed => {
                let error = primary
                    .unwrap_or_else(|| record("EXECUTION_ERROR", Phase::Execution, "run failed"));
                Err(raise(py, "IresiphiError", &error, Some(handle)))
            }
        }
    }
}

/// Run `work` on a dedicated Rust thread while the caller waits detached from
/// the interpreter. While the worker is pending, re-attach on a signal wakeup
/// or after [`SIGNAL_CHECK`] to run Python signal handlers. The first exception
/// a handler raises cancels `token`; the worker is
/// still awaited so its shutdown completes and its result is kept. Returns the
/// result and that exception. A worker that panics or cannot start raises
/// `INTERNAL_ERROR`, caused by the signal exception if there was one.
fn wait_for_worker<T: Send + 'static>(
    py: Python<'_>,
    name: &str,
    token: &CancellationToken,
    work: impl FnOnce() -> T + Send + 'static,
) -> PyResult<(T, Option<PyErr>)> {
    let (sender, receiver) = mpsc::channel();
    let wake = WorkerWake::default();
    let worker_wake = wake.clone();
    // The worker owns Rust copies only; it never touches the interpreter.
    let worker = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = sender.send(result);
            drop(sender);
            worker_wake.finish();
        })
        .map_err(|e| {
            iresiphi_error(
                py,
                &record("INTERNAL_ERROR", Phase::Execution, e.to_string()),
            )
        })?;
    let mut receiver = Some(receiver);
    let mut signal: Option<PyErr> = None;
    let outcome = loop {
        let waiting = receiver.take().expect("receiver present while waiting");
        let wake = &wake;
        let (waiting, received) = py.detach(move || {
            let received = wake.recv(&waiting);
            (waiting, received)
        });
        receiver = Some(waiting);
        match received {
            Ok(outcome) => break Some(outcome),
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Re-attached: run Python signal handlers. The first interrupt requests
        // cooperative cancellation; the worker is still awaited.
        if let Err(error) = py.check_signals() {
            token.cancel();
            signal.get_or_insert(error);
        }
    };
    let _ = py.detach(move || worker.join());
    match outcome {
        Some(Ok(result)) => Ok((result, signal)),
        failure => {
            let detail = match failure {
                Some(Err(payload)) => payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "worker panicked".into()),
                _ => "worker exited without a report".into(),
            };
            let err = iresiphi_error(py, &record("INTERNAL_ERROR", Phase::Execution, detail));
            if let Some(signal) = signal {
                err.set_cause(py, Some(signal));
            }
            Err(err)
        }
    }
}

#[derive(Clone, Default)]
struct WorkerWake {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    state: Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
impl WorkerWake {
    const RUNNING: u32 = 0;
    const WAITING: u32 = 1;
    const FINISHED: u32 = 2;

    fn finish(&self) {
        use std::sync::atomic::Ordering::Release;

        if self.state.swap(Self::FINISHED, Release) == Self::WAITING {
            // SAFETY: the Arc holds an aligned, live futex word for the syscall.
            unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.state.as_ptr(),
                    libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
                    1,
                );
            }
        }
    }

    fn recv<T>(&self, receiver: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
        use std::sync::atomic::Ordering::Acquire;

        if self
            .state
            .compare_exchange(Self::RUNNING, Self::WAITING, Acquire, Acquire)
            != Err(Self::FINISHED)
        {
            let timeout = libc::timespec {
                tv_sec: SIGNAL_CHECK.as_secs() as libc::time_t,
                tv_nsec: SIGNAL_CHECK.subsec_nanos().into(),
            };
            // SAFETY: the Arc keeps the aligned word alive and the kernel only
            // reads the timespec. The kernel checks the expected value before
            // sleeping, so completion racing with this call cannot be missed.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_futex,
                    self.state.as_ptr(),
                    libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
                    Self::WAITING,
                    &timeout as *const libc::timespec,
                )
            };
            // A signal delivered to this thread can interrupt the futex. The
            // timeout also checks signals delivered elsewhere or queued by Python.
            if result == -1
                && !matches!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EINTR | libc::ETIMEDOUT | libc::EAGAIN)
                )
            {
                return receiver.recv_timeout(SIGNAL_CHECK);
            }
        }

        // A ready report always wins, including when the wait was interrupted.
        receiver.try_recv().map_err(|error| match error {
            mpsc::TryRecvError::Empty => mpsc::RecvTimeoutError::Timeout,
            mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
        })
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
impl WorkerWake {
    fn finish(&self) {}

    fn recv<T>(&self, receiver: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
        receiver.recv_timeout(SIGNAL_CHECK)
    }
}

/// Explicitly clean inactive run-owned staging inside an approved output root.
#[pyfunction]
fn cleanup_staging(
    py: Python<'_>,
    directory: PathBuf,
    policy: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let policy: Policy = parse_argument(policy, "INVALID_POLICY", Phase::Policy)
        .map_err(|e| iresiphi_error(py, &e))?;
    let report = py
        .detach(move || crate::sink::cleanup_staging(&directory, &policy))
        .map_err(|e| iresiphi_error(py, &e.completed()))?;
    let json = serde_json::to_value(report).map_err(|e| {
        iresiphi_error(py, &record("INTERNAL_ERROR", Phase::Cleanup, e.to_string()))
    })?;
    Ok(json_to_py(py, &json)?.unbind())
}

/// What a file holds, before there is a recipe for it.
#[pyfunction]
#[pyo3(signature = (file, key=None, policy=None, layout=false))]
fn inspect(
    py: Python<'_>,
    file: &Bound<'_, PyAny>,
    key: Option<Vec<String>>,
    policy: Option<&Bound<'_, PyAny>>,
    layout: bool,
) -> PyResult<Py<PyAny>> {
    let (binding, policy) = binding_document(file)
        .and_then(|(file, contents)| {
            let policy = policy
                .map(|policy| parse_argument(policy, "INVALID_POLICY", Phase::Policy))
                .transpose()?;
            crate::access::resolve_file(file, contents, policy)
        })
        .map_err(|e| iresiphi_error(py, &e.completed()))?;
    let token = CancellationToken::new();
    let cancel = token.clone();
    let (contents, signal) = wait_for_worker(py, "iresiphi-inspect", &token, move || {
        crate::inspect_with_layout(
            &binding,
            &key.unwrap_or_default(),
            &policy,
            cancel.flag(),
            layout,
        )
    })?;
    if let Some(signal) = signal {
        return Err(signal);
    }
    to_py(
        py,
        &contents.map_err(|e| iresiphi_error(py, &e.completed()))?,
    )
}

/// Read a committed directory bundle back into exact Python rows.
#[pyfunction]
fn read_bundle(py: Python<'_>, path: PathBuf) -> PyResult<Py<PyAny>> {
    let tables = py
        .detach(move || crate::sink::ordered_tables(&path))
        .map_err(|e| iresiphi_error(py, &e.completed()))?;
    let result = PyDict::new(py);
    for (name, table) in &tables {
        let list = PyList::empty(py);
        for row in &table.rows {
            let dict = PyDict::new(py);
            for (column, value) in table.columns.iter().zip(row) {
                dict.set_item(column, value_to_py(py, value)?)?;
            }
            list.append(dict)?;
        }
        result.set_item(name, list)?;
    }
    Ok(result.into_any().unbind())
}

fn tagged_error_message(error: serde_json::Error) -> String {
    let message = error.to_string();
    // Serde's type/value errors display unexpected scalars with their contents.
    // The final expectation comes from the Value deserializer's schema.
    for prefix in ["invalid type: ", "invalid value: "] {
        if let Some((unexpected, expected)) = message
            .strip_prefix(prefix)
            .and_then(|detail| detail.rsplit_once(", expected "))
        {
            for (display, kind) in [
                ("string \"", "string"),
                ("integer `", "integer"),
                ("boolean `", "boolean"),
                ("floating point `", "floating point"),
            ] {
                if unexpected.starts_with(display) {
                    return format!("{prefix}{kind}, expected {expected}");
                }
            }
        }
    }
    message
}

/// Convert one tagged exact value (`{"kind": ..., "value": ...}`) to Python.
#[pyfunction]
fn from_tagged(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let json = py_to_json(value).map_err(|e| iresiphi_error(py, &e))?;
    let tagged: Value = serde_json::from_value(json).map_err(|error| {
        iresiphi_error(
            py,
            &record("INVALID_VALUE", Phase::Python, tagged_error_message(error)),
        )
    })?;
    let tagged = crate::validation::canonical_value(&tagged)
        .map_err(|e| iresiphi_error(py, &e.completed()))?;
    Ok(value_to_py(py, &tagged)?.unbind())
}

#[pymodule(gil_used = true)]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<PyRecipe>()?;
    module.add_class::<PyCatalog>()?;
    module.add_class::<PyToken>()?;
    module.add_class::<PyContext>()?;
    module.add_class::<PyRun>()?;
    module.add_class::<PyBatches>()?;
    module.add_class::<PyRows>()?;
    module.add_function(wrap_pyfunction!(inspect, module)?)?;
    module.add_function(wrap_pyfunction!(read_bundle, module)?)?;
    module.add_function(wrap_pyfunction!(cleanup_staging, module)?)?;
    module.add_function(wrap_pyfunction!(from_tagged, module)?)?;
    module.add_function(wrap_pyfunction!(json_document, module)?)?;
    module.add("FORMAT_VERSION", "0.1")?;
    module.add("__version__", env!("CARGO_PKG_VERSION"))?;
    module.add("MAX_BATCH_ROWS", MAX_BATCH_ROWS)?;
    module.add("SIGNAL_CHECK_MS", SIGNAL_CHECK.as_millis() as u64)?;
    Ok(())
}
