//! Text-only transport delegates all recipe semantics to the core.
use iresiphi::{
    CancellationToken, ExecutionContext, Recipe, access::Access, model::Phase,
    validation::DataChecks,
};
use napi::{
    Env, JsString, Task,
    bindgen_prelude::{AsyncTask, Uint8Array},
};
use napi_derive::napi;
use serde_json::{Value, json};
use std::path::PathBuf;

/// For the addon's own memory. Node and other addons keep theirs.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn envelope(result: Result<Value, iresiphi::Error>) -> String {
    match result {
        Ok(value) => json!({"value": value}),
        Err(error) => json!({"error": error.completed()}),
    }
    .to_string()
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
    envelope((|| {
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
    })())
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
    envelope((|| {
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
    })())
}
/// Why a run with this manifest holds no rows of the output `name`.
#[napi]
pub fn missing_table(name: String, manifest: String) -> String {
    envelope(
        parse(&manifest, "INVALID_ARGUMENT", Phase::Node)
            .and_then(|manifest| Err(iresiphi::engine::missing_table(&name, &manifest))),
    )
}
/// Fail when a run with this manifest has no evidence of this kind in its result.
#[napi]
pub fn check_evidence(kind: String, manifest: String) -> String {
    envelope(
        parse(&manifest, "INVALID_ARGUMENT", Phase::Node)
            .and_then(|manifest| iresiphi::engine::check_evidence(&kind, &manifest))
            .map(|()| Value::Null),
    )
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
impl Task for RunTask {
    type Output = String;
    type JsValue = JsString;
    fn compute(&mut self) -> napi::Result<String> {
        let context = ExecutionContext::default();
        let Access {
            bindings,
            policy,
            destination,
        } = &self.access;
        let report = match destination {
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
        Ok(serde_json::to_string(&report).map_err(|e| napi::Error::from_reason(e.to_string()))?)
    }
    fn resolve(&mut self, env: Env, output: String) -> napi::Result<JsString> {
        env.create_string(&output)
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
    prepare()
        .map(AsyncTask::new)
        .map_err(|e| napi::Error::from_reason(json!({"error": e.completed()}).to_string()))
}
pub struct InspectTask {
    file: iresiphi::Binding,
    key: Vec<String>,
    policy: iresiphi::Policy,
}
impl Task for InspectTask {
    type Output = String;
    type JsValue = JsString;
    fn compute(&mut self) -> napi::Result<String> {
        let contents = iresiphi::inspect(&self.file, &self.key, &self.policy);
        Ok(envelope(contents.map(|contents| json!(contents))))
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
) -> napi::Result<AsyncTask<InspectTask>> {
    let prepare = || -> Result<InspectTask, iresiphi::Error> {
        let policy = policy
            .map(|policy| parse(&policy, "INVALID_POLICY", Phase::Policy))
            .transpose()?;
        let file = parse(&file, "INVALID_BINDING", Phase::Binding)?;
        let (file, policy) = iresiphi::access::resolve_file(file, copied(contents), policy)?;
        Ok(InspectTask { file, key, policy })
    };
    prepare()
        .map(AsyncTask::new)
        .map_err(|e| napi::Error::from_reason(json!({"error": e.completed()}).to_string()))
}
pub struct ReadBundleTask {
    path: PathBuf,
}
impl Task for ReadBundleTask {
    type Output = String;
    type JsValue = JsString;
    fn compute(&mut self) -> napi::Result<String> {
        Ok(envelope(
            iresiphi::sink::read_bundle(&self.path).map(|tables| json!(tables)),
        ))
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
