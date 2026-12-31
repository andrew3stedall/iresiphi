//! Node bindings delegate recipe semantics to the core and convert result cells to JS values.
use iresiphi::{
    CancellationToken, ExecutionContext, Recipe, access::Access, model::Phase,
    validation::DataChecks,
};
use napi::{
    Env, JsObject, JsString, JsUnknown, Task,
    bindgen_prelude::{AsyncTask, Either, ObjectFinalize, Uint8Array},
};
use napi_derive::napi;
use serde_json::{Value, json};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
};

/// For the addon's own memory. Node and other addons keep theirs.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// What `work` gives, or an error when it panics. Some damaged files make the libraries that
/// decode them panic, and a panic that leaves the addon ends the whole Node process.
fn guarded<T>(work: impl FnOnce() -> Result<T, iresiphi::Error>) -> Result<T, iresiphi::Error> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| {
        let said = panic.downcast_ref::<String>().map(String::as_str);
        let said = said.or_else(|| panic.downcast_ref::<&str>().copied());
        Err(iresiphi::Error::new(
            "INTERNAL_ERROR",
            Phase::Execution,
            said.unwrap_or("worker panicked"),
        ))
    })
}
fn js_cell(env: &Env, cell: &iresiphi::model::Value) -> napi::Result<JsUnknown> {
    use iresiphi::model::Value::*;
    match cell {
        Null => Ok(env.get_null()?.into_unknown()),
        Boolean { value } => Ok(env.get_boolean(*value)?.into_unknown()),
        Int64 { value } => {
            let integer = value
                .parse::<i64>()
                .map_err(|_| napi::Error::from_reason("Invalid int64 in result"))?;
            env.create_bigint_from_i64(integer)?.into_unknown()
        }
        String { value } | Decimal { value } | Date { value } | Timestamp { value } => {
            Ok(env.create_string(value)?.into_unknown())
        }
    }
}

fn envelope(work: impl FnOnce() -> Result<Value, iresiphi::Error>) -> String {
    match guarded(work) {
        Ok(value) => json!({"value": value}),
        Err(error) => json!({"error": error.completed()}),
    }
    .to_string()
}
/// The error of a call that gives no envelope. `refusal` in `runtime.js` reads it.
fn refused(error: iresiphi::Error) -> napi::Error {
    napi::Error::from_reason(json!({"error": error.completed()}).to_string())
}
fn parse<T: serde::de::DeserializeOwned>(
    text: &str,
    code: &str,
    phase: Phase,
) -> Result<T, iresiphi::Error> {
    serde_json::from_str(text).map_err(|e| iresiphi::Error::new(code, phase, e.to_string()))
}
/// What JavaScript holds in memory, copied so that a worker thread can read it.
fn copied(contents: Option<Vec<Uint8Array>>) -> Vec<Vec<u8>> {
    let contents = contents.unwrap_or_default();
    contents.iter().map(|bytes| bytes.to_vec()).collect()
}
fn access(
    bindings: &str,
    contents: Option<Vec<Uint8Array>>,
    policy: Option<&str>,
    destination: Option<&str>,
) -> Result<Access, iresiphi::Error> {
    iresiphi::access::resolve_with(
        parse(bindings, "INVALID_BINDING", Phase::Binding)?,
        copied(contents),
        policy
            .map(|policy| parse(policy, "INVALID_POLICY", Phase::Policy))
            .transpose()?,
        destination.map(std::path::Path::new),
    )
}
#[napi]
pub fn inspect_recipe(
    text: String,
    operation: String,
    bindings: Option<String>,
    policy: Option<String>,
    data_checks: Option<String>,
    contents: Option<Vec<Uint8Array>>,
) -> String {
    envelope(|| {
        let recipe = Recipe::from_json(&text)?;
        let data_checks = match data_checks {
            Some(word) => DataChecks::parse(&word)?,
            None => DataChecks::None,
        };
        let bound = match (bindings, policy) {
            (None, None) => None,
            (Some(b), p) => Some(access(&b, contents, p.as_deref(), None)?),
            (None, Some(_)) => {
                return Err(iresiphi::Error::new(
                    "INVALID_ARGUMENT",
                    Phase::Node,
                    "a policy applies to bindings; supply them too",
                ));
            }
        };
        Ok(match operation.as_str() {
            "load" => {
                json!({"json": recipe.to_json()?, "canonical": recipe.canonical_json()?, "hash": recipe.hash()?})
            }
            "readable" => json!(recipe.to_readable_json()?),
            "validate" => match bound {
                Some(a) => json!(iresiphi::validation::validate_bound(
                    &recipe,
                    &a.bindings,
                    &a.policy,
                    data_checks
                )),
                None => {
                    if data_checks != DataChecks::None {
                        return Err(iresiphi::Error::new(
                            "MISSING_BINDING",
                            Phase::Validation,
                            "data checks require bindings",
                        ));
                    }
                    json!(iresiphi::validate(&recipe))
                }
            },
            "explain" => match bound {
                Some(a) => json!(iresiphi::validation::explain_bound(
                    &recipe,
                    &a.bindings,
                    &a.policy
                )),
                None => json!(iresiphi::explain(&recipe)),
            },
            _ => {
                return Err(iresiphi::Error::new(
                    "INVALID_ARGUMENT",
                    Phase::Node,
                    "unknown operation",
                ));
            }
        })
    })
}
/// A recipe drawn as one HTML page, with the files and the counts of a run if given.
#[napi]
pub fn draw_recipe(
    text: String,
    bindings: Option<String>,
    run: Option<String>,
    contents: Option<Vec<Uint8Array>>,
) -> String {
    #[derive(serde::Deserialize)]
    struct Finished {
        manifest: Value,
        diagnostics: Vec<iresiphi::Error>,
    }
    envelope(|| {
        let recipe = Recipe::from_json(&text)?;
        let bindings = match bindings {
            Some(bindings) => Some(access(&bindings, contents, None, None)?.bindings),
            None => None,
        };
        let run: Option<Finished> = match run {
            Some(run) => Some(parse(&run, "INVALID_ARGUMENT", Phase::Node)?),
            None => None,
        };
        let counts = run.as_ref().map(|run| iresiphi::Counts {
            manifest: &run.manifest,
            diagnostics: &run.diagnostics,
        });
        iresiphi::draw(&recipe, bindings.as_ref(), counts).map(Value::String)
    })
}
/// Why a run with this manifest holds no rows of the output `name`.
#[napi]
pub fn missing_table(name: String, manifest: String) -> String {
    envelope(|| {
        parse(&manifest, "INVALID_ARGUMENT", Phase::Node)
            .and_then(|manifest| Err(iresiphi::engine::missing_table(&name, &manifest)))
    })
}
/// Fail when a run with this manifest has no evidence of this kind in its result.
#[napi]
pub fn check_evidence(kind: String, manifest: String) -> String {
    envelope(|| {
        parse(&manifest, "INVALID_ARGUMENT", Phase::Node)
            .and_then(|manifest| iresiphi::engine::check_evidence(&kind, &manifest))
            .map(|()| Value::Null)
    })
}
#[napi]
pub struct CancelToken {
    inner: CancellationToken,
}
#[napi]
impl CancelToken {
    #[napi(constructor)]
    pub fn new() -> Self {
        Self {
            inner: CancellationToken::new(),
        }
    }
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}
pub struct RunTask {
    format: iresiphi::sink::BundleFormat,
    recipe: Recipe,
    access: Access,
    cancel: CancellationToken,
}
/// Keep rows on the worker's heap. Only a requested slice crosses into JavaScript.
#[napi(custom_finalize)]
pub struct NativeReport {
    report: Option<iresiphi::RunReport>,
    cap: u32,
    /// How many bytes of the rows the JavaScript engine was told about.
    told: i64,
}

impl NativeReport {
    fn open(&self) -> napi::Result<&iresiphi::RunReport> {
        self.report
            .as_ref()
            .ok_or_else(|| napi::Error::from_reason("Run is closed"))
    }

    /// Tell the JavaScript engine how much memory the rows take. It sees only a small handle,
    /// and would not look for handles that nobody uses before the memory is full.
    fn tell(&mut self, mut env: Env) -> napi::Result<()> {
        // Of a run that wrote a bundle, the manifest gives the size that the rows would have.
        let held = self.report.as_ref().filter(|run| !run.tables.is_empty());
        let bytes = held.and_then(|run| run.manifest["retained_result_bytes"].as_i64());
        let bytes = bytes.unwrap_or(0);
        env.adjust_external_memory(bytes - self.told)?;
        self.told = bytes;
        Ok(())
    }
}

impl ObjectFinalize for NativeReport {
    fn finalize(mut self, env: Env) -> napi::Result<()> {
        self.report = None;
        self.tell(env)
    }
}

#[napi]
impl NativeReport {
    // Release the rows at once, even if the handle is only collected later.
    #[napi]
    pub fn close(&mut self, env: Env) -> napi::Result<()> {
        self.report = None;
        self.tell(env)
    }

    #[napi(getter)]
    pub fn run_id(&self) -> napi::Result<String> {
        Ok(self.open()?.run_id.clone())
    }
    #[napi(getter)]
    pub fn status(&self) -> napi::Result<String> {
        Ok(self.open()?.status.as_str().to_owned())
    }
    #[napi(getter)]
    pub fn cap(&self) -> u32 {
        self.cap
    }
    #[napi]
    pub fn outputs(&self) -> napi::Result<Vec<String>> {
        Ok(self.open()?.tables.keys().cloned().collect())
    }
    #[napi]
    pub fn metadata(&self) -> napi::Result<String> {
        Ok(self.open()?.manifest.to_string())
    }
    #[napi]
    pub fn diagnostics(&self) -> napi::Result<String> {
        Ok(json!(self.open()?.diagnostics).to_string())
    }
    #[napi]
    pub fn first_error(&self) -> napi::Result<String> {
        let errors = &self.open()?.diagnostics;
        Ok(json!(
            errors
                .iter()
                .find(|e| e.severity.as_str() == "error")
                .or_else(|| errors.first())
        )
        .to_string())
    }
    #[napi]
    pub fn schema(&self, name: String) -> napi::Result<String> {
        Ok(self.open()?.manifest["schema"][&name]["columns"].to_string())
    }
    #[napi]
    pub fn count(&self, name: String) -> napi::Result<String> {
        let report = self.open()?;
        Ok(envelope(|| {
            let rows = report.tables.get(&name).map(|rows| json!(rows.len()));
            rows.ok_or_else(|| iresiphi::engine::missing_table(&name, &report.manifest))
        }))
    }
    #[napi]
    pub fn slice(
        &self,
        env: Env,
        name: String,
        offset: f64,
        size: u32,
    ) -> napi::Result<Either<JsObject, String>> {
        let report = self.open()?;
        let Some(rows) = report.tables.get(&name) else {
            return Ok(Either::B(envelope(|| {
                Err(iresiphi::engine::missing_table(&name, &report.manifest))
            })));
        };
        let start = (offset as usize).min(rows.len());
        let count = (rows.len() - start).min(size.min(self.cap) as usize);
        let mut batch = env.create_array_with_length(count)?;
        // Map order differs from the declared column order used by Run.batch.
        let columns = report.manifest["schema"][&name]["columns"]
            .as_array()
            .ok_or_else(|| napi::Error::from_reason("Missing result schema"))?;
        let names = columns
            .iter()
            .map(|c| {
                c["name"]
                    .as_str()
                    .ok_or_else(|| napi::Error::from_reason("Missing column name"))
            })
            .collect::<napi::Result<Vec<_>>>()?;
        for (i, row) in rows[start..start + count].iter().enumerate() {
            let mut values = env.create_array_with_length(names.len())?;
            for (j, key) in names.iter().enumerate() {
                let cell = row
                    .get(*key)
                    .ok_or_else(|| napi::Error::from_reason("Missing result cell"))?;
                values.set_element(j as u32, js_cell(&env, cell)?)?;
            }
            batch.set_element(i as u32, values)?;
        }
        let mut result = env.create_object()?;
        result.set_named_property("keys", names)?;
        result.set_named_property("rows", batch)?;
        Ok(Either::A(result))
    }
    #[napi]
    pub fn evidence(&self, kind: String) -> napi::Result<String> {
        let report = self.open()?;
        Ok(envelope(|| {
            report.evidence_of(&kind).map(|rows| json!(rows))
        }))
    }
}

impl Task for RunTask {
    type Output = NativeReport;
    type JsValue = NativeReport;
    fn compute(&mut self) -> napi::Result<NativeReport> {
        let context = ExecutionContext::default();
        let Access {
            bindings,
            policy,
            destination,
        } = &self.access;
        let run = || match destination {
            Some(path) => context.run_bundle_with_format(
                &self.recipe,
                bindings,
                policy,
                path,
                self.format,
                &self.cancel,
            ),
            None => context.run(&self.recipe, bindings, policy, &self.cancel),
        };
        let report = guarded(|| Ok(run())).map_err(refused)?;
        Ok(NativeReport {
            report: Some(report),
            cap: policy.limits.batch_rows.clamp(1, 8192) as u32,
            told: 0,
        })
    }
    fn resolve(&mut self, env: Env, mut output: NativeReport) -> napi::Result<NativeReport> {
        output.tell(env)?;
        Ok(output)
    }
}
#[napi]
pub fn execute(
    text: String,
    bindings: String,
    policy: Option<String>,
    destination: Option<String>,
    cancel: &CancelToken,
    bundle_format: Option<String>,
    contents: Option<Vec<Uint8Array>>,
) -> napi::Result<AsyncTask<RunTask>> {
    let prepare = || -> Result<RunTask, iresiphi::Error> {
        let format =
            iresiphi::sink::BundleFormat::parse(bundle_format.as_deref().unwrap_or("csv"))?;
        if destination.is_none() && format != iresiphi::sink::BundleFormat::Csv {
            return Err(iresiphi::Error::new(
                "INVALID_BUNDLE_FORMAT",
                iresiphi::model::Phase::Delivery,
                "bundleFormat requires a destination",
            ));
        }
        Ok(RunTask {
            format,
            recipe: Recipe::from_json(&text)?,
            access: access(
                &bindings,
                contents,
                policy.as_deref(),
                destination.as_deref(),
            )?,
            cancel: cancel.inner.clone(),
        })
    };
    guarded(prepare).map(AsyncTask::new).map_err(refused)
}
pub struct InspectTask {
    file: iresiphi::Binding,
    key: Vec<String>,
    policy: iresiphi::Policy,
    layout: bool,
}
impl Task for InspectTask {
    type Output = String;
    type JsValue = JsString;
    fn compute(&mut self) -> napi::Result<String> {
        Ok(envelope(|| {
            iresiphi::inspect_with_layout(
                &self.file,
                &self.key,
                &self.policy,
                &std::sync::atomic::AtomicBool::new(false),
                self.layout,
            )
            .map(|contents| json!(contents))
        }))
    }
    fn resolve(&mut self, env: Env, output: String) -> napi::Result<JsString> {
        env.create_string(&output)
    }
}
/// What a file holds, read on a worker thread.
#[napi]
pub fn inspect_file(
    file: String,
    key: Vec<String>,
    policy: Option<String>,
    contents: Option<Vec<Uint8Array>>,
    layout: Option<bool>,
) -> napi::Result<AsyncTask<InspectTask>> {
    let prepare = || -> Result<InspectTask, iresiphi::Error> {
        let policy = policy
            .map(|policy| parse(&policy, "INVALID_POLICY", Phase::Policy))
            .transpose()?;
        let file = parse(&file, "INVALID_BINDING", Phase::Binding)?;
        let (file, policy) = iresiphi::access::resolve_file(file, copied(contents), policy)?;
        Ok(InspectTask {
            file,
            key,
            policy,
            layout: layout.unwrap_or(false),
        })
    };
    guarded(prepare).map(AsyncTask::new).map_err(refused)
}
pub struct ReadBundleTask {
    path: PathBuf,
}
impl Task for ReadBundleTask {
    type Output = String;
    type JsValue = JsString;
    fn compute(&mut self) -> napi::Result<String> {
        Ok(envelope(|| {
            iresiphi::sink::ordered_tables(&self.path).map(|tables| json!(tables))
        }))
    }
    fn resolve(&mut self, env: Env, output: String) -> napi::Result<JsString> {
        env.create_string(&output)
    }
}
/// Read the tables of a committed directory bundle on a worker thread.
#[napi]
pub fn read_bundle(path: String) -> AsyncTask<ReadBundleTask> {
    AsyncTask::new(ReadBundleTask { path: path.into() })
}
