//! Read cloud objects and deterministic ordered prefixes from Azure Blob / ADLS Gen2
//! (`az://`, `abfss://`), AWS S3 (`s3://`), and Google Cloud Storage (`gs://`).
//!
//! Enforces `Policy::allowed_read_uris`, streaming `file_bytes` / `input_bytes` limits,
//! cancellation, and ETag/version `SOURCE_CHANGED` checks on concurrent modifications.
//! Credentials come exclusively from runtime environment/identity chains or permitted
//! files, never from `.iresiphi` recipe documents.
use super::{
    budgets::{charge, limit},
    check_cancel,
    cloud_auth::{
        AzureEntraOptions, acquire_azure_entra_token, check_output_uri, check_read_uri,
        normalize_cloud_uri, read_secret_env,
    },
    err,
};
use crate::model::{Binding, Bindings, Error, Phase, Policy, Result, SourceFile};
use futures::TryStreamExt;
use object_store::{
    ClientOptions, GetOptions, ObjectStore, ObjectStoreExt, PutMode, PutOptions, PutPayload,
    aws::{AmazonS3Builder, S3ConditionalPut},
    azure::MicrosoftAzureBuilder,
    gcp::GoogleCloudStorageBuilder,
    path::Path as ObjectPath,
};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    },
    time::Duration,
};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloudScheme {
    Az,
    Abfss,
    S3,
    Gs,
}

impl CloudScheme {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Az => "az",
            Self::Abfss => "abfss",
            Self::S3 => "s3",
            Self::Gs => "gs",
        }
    }
}

/// Parsed cloud object-storage address.
#[derive(Debug, Clone)]
pub(crate) struct CloudLocation {
    pub(crate) scheme: CloudScheme,
    pub(crate) account: Option<String>,
    pub(crate) bucket_or_container: String,
    pub(crate) key: String,
    pub(crate) fabric_endpoint: bool,
    pub(crate) raw_authority: String,
}

impl CloudLocation {
    /// Parse an `az://`, `abfss://`, `s3://`, or `gs://` URI into container/bucket and key.
    pub(crate) fn parse(raw: &str, settings: &BTreeMap<String, serde_json::Value>) -> Result<Self> {
        let _ = normalize_cloud_uri(raw)?;
        let parsed = Url::parse(raw).map_err(|_| {
            err(
                "INVALID_BINDING",
                "cloud storage location must be a valid URI",
            )
        })?;
        let scheme = match parsed.scheme().to_ascii_lowercase().as_str() {
            "az" => CloudScheme::Az,
            "abfss" => CloudScheme::Abfss,
            "s3" => CloudScheme::S3,
            "gs" => CloudScheme::Gs,
            other => {
                return Err(err(
                    "INVALID_BINDING",
                    format!("unsupported cloud storage URI scheme {other:?}"),
                ));
            }
        };
        let host = parsed.host_str().unwrap_or_default().to_owned();
        let path_trimmed = parsed.path().trim_start_matches('/').to_owned();
        let mut raw_authority = String::new();
        if !parsed.username().is_empty() {
            raw_authority.push_str(parsed.username());
            raw_authority.push('@');
        }
        raw_authority.push_str(&host);
        if let Some(port) = parsed.port() {
            raw_authority.push(':');
            raw_authority.push_str(&port.to_string());
        }

        match scheme {
            CloudScheme::S3 | CloudScheme::Gs => Ok(Self {
                scheme,
                account: None,
                bucket_or_container: host,
                key: path_trimmed,
                fabric_endpoint: false,
                raw_authority,
            }),
            CloudScheme::Abfss => {
                // abfss://<filesystem>@<account>.dfs.core.windows.net/<path>
                // or abfss://<workspace>@onelake.dfs.fabric.microsoft.com/<path>
                let container = if !parsed.username().is_empty() {
                    parsed.username().to_owned()
                } else {
                    return Err(err(
                        "INVALID_BINDING",
                        "abfss:// URI must specify container@account.dfs.core.windows.net/path",
                    ));
                };
                let fabric = host.to_ascii_lowercase().contains("fabric.microsoft.com");
                let account = setting_str(settings, "account")
                    .map(str::to_owned)
                    .or_else(|| host.split('.').next().map(str::to_owned));
                Ok(Self {
                    scheme,
                    account,
                    bucket_or_container: container,
                    key: path_trimmed,
                    fabric_endpoint: fabric,
                    raw_authority,
                })
            }
            CloudScheme::Az => {
                // Supported forms:
                // 1. az://<container>@<account>[.blob.core.windows.net]/<key>
                // 2. az://<account>/<container>/<key> (when no explicit account setting/env)
                // 3. az://<container>/<key> (when account is set via settings or AZURE_STORAGE_ACCOUNT_NAME)
                if !parsed.username().is_empty() {
                    let account = setting_str(settings, "account")
                        .map(str::to_owned)
                        .or_else(|| host.split('.').next().map(str::to_owned));
                    return Ok(Self {
                        scheme,
                        account,
                        bucket_or_container: parsed.username().to_owned(),
                        key: path_trimmed,
                        fabric_endpoint: host.to_ascii_lowercase().contains("fabric.microsoft.com"),
                        raw_authority,
                    });
                }
                let explicit_account =
                    setting_str(settings, "account")
                        .map(str::to_owned)
                        .or_else(|| {
                            std::env::var("AZURE_STORAGE_ACCOUNT_NAME")
                                .ok()
                                .filter(|s| !s.is_empty())
                        });
                if let Some(account) = explicit_account {
                    Ok(Self {
                        scheme,
                        account: Some(account),
                        bucket_or_container: host,
                        key: path_trimmed,
                        fabric_endpoint: false,
                        raw_authority,
                    })
                } else if let Some((container, rest)) = path_trimmed.split_once('/') {
                    Ok(Self {
                        scheme,
                        account: Some(host),
                        bucket_or_container: container.to_owned(),
                        key: rest.to_owned(),
                        fabric_endpoint: false,
                        raw_authority,
                    })
                } else {
                    Ok(Self {
                        scheme,
                        account: Some(host),
                        bucket_or_container: path_trimmed,
                        key: String::new(),
                        fabric_endpoint: false,
                        raw_authority,
                    })
                }
            }
        }
    }

    /// Reconstruct a full URI for an object key within the same container/bucket.
    pub(crate) fn uri_for_key(&self, key: &str) -> String {
        let mut encoded = Url::parse("https://object.invalid").expect("valid placeholder URL");
        encoded
            .path_segments_mut()
            .expect("hierarchical URL")
            .extend(key.split('/'));
        let key = encoded.path().trim_start_matches('/');
        match self.scheme {
            CloudScheme::Az
                if !self.raw_authority.contains('@')
                    && self.account.as_deref() == Some(&self.raw_authority) =>
            {
                if key.is_empty() {
                    format!("az://{}/{}", self.raw_authority, self.bucket_or_container)
                } else {
                    format!(
                        "az://{}/{}/{key}",
                        self.raw_authority, self.bucket_or_container
                    )
                }
            }
            _ => {
                if key.is_empty() {
                    format!("{}://{}", self.scheme.as_str(), self.raw_authority)
                } else {
                    format!("{}://{}/{key}", self.scheme.as_str(), self.raw_authority)
                }
            }
        }
    }
}

/// Decoded bytes and version metadata read from a cloud object.
pub(crate) struct CloudObject {
    pub(crate) bytes: Vec<u8>,
    pub(crate) etag: Option<String>,
    pub(crate) version: Option<String>,
}

/// Drive cloud object-store I/O on a dedicated current-thread Tokio runtime,
/// honouring cancellation every 50 ms.
pub(crate) fn run_async<T: Send>(
    cancel: &AtomicBool,
    task: impl Future<Output = Result<T>> + Send,
) -> Result<T> {
    check_cancel(cancel)?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| err("SOURCE_ACCESS", "could not initialize cloud storage I/O"))?;
                runtime.block_on(async {
                    let stop = async {
                        loop {
                            check_cancel(cancel)?;
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    tokio::select! {
                        result = task => result,
                        result = stop => result,
                    }
                })
            })
            .join()
            .unwrap_or_else(|_| {
                Err(err(
                    "SOURCE_ACCESS",
                    "cloud storage operation stopped unexpectedly",
                ))
            })
    })
}

fn setting_str<'a>(
    settings: &'a BTreeMap<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    settings
        .get(key)
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            settings
                .get("storage")
                .and_then(serde_json::Value::as_object)
                .and_then(|map| map.get(key))
                .and_then(serde_json::Value::as_str)
        })
        .filter(|s| !s.is_empty())
}

fn setting_bool(settings: &BTreeMap<String, serde_json::Value>, key: &str) -> bool {
    settings
        .get(key)
        .and_then(serde_json::Value::as_bool)
        .or_else(|| {
            settings
                .get("storage")
                .and_then(serde_json::Value::as_object)
                .and_then(|map| map.get(key))
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

fn parse_sas_pairs(sas: &str) -> Vec<(String, String)> {
    let trimmed = sas.trim().trim_start_matches('?');
    url::form_urlencoded::parse(trimmed.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Build an [`ObjectStore`] client for `loc` using non-recipe credentials from settings/env.
pub(crate) async fn build_store(
    loc: &CloudLocation,
    settings: &BTreeMap<String, serde_json::Value>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Arc<dyn ObjectStore>> {
    let timeout = policy.limits.statement_timeout();
    let connect_timeout = policy.limits.connect_timeout();
    let base_client = ClientOptions::new()
        .with_timeout(timeout)
        .with_connect_timeout(connect_timeout);

    match loc.scheme {
        CloudScheme::Az | CloudScheme::Abfss => {
            let mut builder =
                MicrosoftAzureBuilder::from_env().with_container_name(&loc.bucket_or_container);
            if let Some(account) = &loc.account {
                builder = builder.with_account(account);
            }
            if loc.fabric_endpoint {
                builder = builder.with_use_fabric_endpoint(true);
            }
            let endpoint = setting_str(settings, "endpoint")
                .map(str::to_owned)
                .or_else(|| {
                    std::env::var("AZURE_STORAGE_ENDPOINT")
                        .ok()
                        .filter(|s| !s.is_empty())
                });
            let mut allow_http = false;
            if let Some(ep) = endpoint {
                if ep.starts_with("http://") {
                    allow_http = true;
                }
                builder = builder.with_endpoint(ep);
            }
            if std::env::var("AZURE_STORAGE_USE_EMULATOR")
                .ok()
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            {
                allow_http = true;
                builder = builder.with_use_emulator(true);
            }
            if allow_http {
                builder = builder.with_allow_http(true);
            }
            builder = builder.with_client_options(base_client.with_allow_http(allow_http));

            let auth_mode = setting_str(settings, "auth_mode");
            if setting_bool(settings, "anonymous") {
                builder = builder.with_skip_signature(true);
            } else if let Some(sas_env) = setting_str(settings, "sas_token_env") {
                let sas = read_secret_env(sas_env)?;
                builder = builder.with_sas_authorization(parse_sas_pairs(&sas));
            } else if let Some(key_env) = setting_str(settings, "account_key_env") {
                let key = read_secret_env(key_env)?;
                builder = builder.with_access_key(key);
            } else if auth_mode.is_some_and(|m| {
                matches!(
                    m.to_ascii_lowercase().as_str(),
                    "entra_id"
                        | "azure_entra"
                        | "default_azure_credential"
                        | "managed_identity"
                        | "workload_identity"
                )
            }) || setting_str(settings, "token_env").is_some()
                || setting_str(settings, "token_file").is_some()
            {
                let options = AzureEntraOptions {
                    tenant_id: setting_str(settings, "tenant_id").map(str::to_owned),
                    client_id: setting_str(settings, "client_id").map(str::to_owned),
                    client_secret_env: setting_str(settings, "client_secret_env")
                        .map(str::to_owned),
                    token_env: setting_str(settings, "token_env").map(str::to_owned),
                    token_file: setting_str(settings, "token_file").map(PathBuf::from),
                    authority_host: setting_str(settings, "authority_host").map(str::to_owned),
                    imds_endpoint: setting_str(settings, "imds_endpoint").map(str::to_owned),
                };
                let token = acquire_azure_entra_token(
                    "https://storage.azure.com/.default",
                    &options,
                    policy,
                    cancel,
                )
                .await?;
                builder = builder.with_bearer_token_authorization(token);
            }
            let store = builder.build().map_err(|_| {
                err(
                    "SOURCE_ACCESS",
                    "could not initialize Azure Blob / ADLS Gen2 object store",
                )
            })?;
            Ok(Arc::new(store))
        }
        CloudScheme::S3 => {
            let mut builder = AmazonS3Builder::from_env()
                .with_bucket_name(&loc.bucket_or_container)
                .with_conditional_put(S3ConditionalPut::ETagMatch);
            if let Some(region) = setting_str(settings, "region") {
                builder = builder.with_region(region);
            }
            let endpoint = setting_str(settings, "endpoint")
                .map(str::to_owned)
                .or_else(|| {
                    std::env::var("AWS_ENDPOINT_URL")
                        .ok()
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    std::env::var("AWS_ENDPOINT_URL_S3")
                        .ok()
                        .filter(|s| !s.is_empty())
                });
            let mut allow_http = false;
            if let Some(ep) = endpoint {
                if ep.starts_with("http://") {
                    allow_http = true;
                }
                builder = builder
                    .with_endpoint(ep)
                    .with_virtual_hosted_style_request(false);
            }
            if allow_http {
                builder = builder.with_allow_http(true);
            }
            builder = builder.with_client_options(base_client.with_allow_http(allow_http));
            if setting_bool(settings, "anonymous") {
                builder = builder.with_skip_signature(true);
            }
            let store = builder
                .build()
                .map_err(|_| err("SOURCE_ACCESS", "could not initialize AWS S3 object store"))?;
            Ok(Arc::new(store))
        }
        CloudScheme::Gs => {
            let mut builder =
                GoogleCloudStorageBuilder::from_env().with_bucket_name(&loc.bucket_or_container);
            let endpoint = setting_str(settings, "endpoint")
                .map(str::to_owned)
                .or_else(|| {
                    std::env::var("STORAGE_EMULATOR_HOST")
                        .ok()
                        .filter(|s| !s.is_empty())
                });
            let mut allow_http = false;
            if let Some(ep) = endpoint {
                let normalized = if ep.starts_with("http://") || ep.starts_with("https://") {
                    ep
                } else {
                    format!("http://{ep}")
                };
                if normalized.starts_with("http://") {
                    allow_http = true;
                }
                builder = builder.with_url(normalized).with_skip_signature(true);
            } else if setting_bool(settings, "anonymous") {
                builder = builder.with_skip_signature(true);
            }
            builder = builder.with_client_options(base_client.with_allow_http(allow_http));
            let store = builder
                .build()
                .map_err(|_| err("SOURCE_ACCESS", "could not initialize GCS object store"))?;
            Ok(Arc::new(store))
        }
    }
}

/// Expand any cloud prefix URIs (ending with `/` or with `prefix: true`) into a
/// deterministic lexicographically ordered list of object URIs, checking every URI
/// against `policy.allowed_read_uris`.
pub(super) fn expand_bindings<'a>(
    bindings: &'a Bindings,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Cow<'a, Bindings>> {
    let mut expanded = Cow::Borrowed(bindings);
    for (name, binding) in bindings {
        if let Cow::Owned(binding) = expand_binding(binding, policy, cancel)
            .map_err(|error| super::tag_source(error, name))?
        {
            expanded.to_mut().insert(name.clone(), binding);
        }
    }
    Ok(expanded)
}

pub(super) fn expand_binding<'a>(
    binding: &'a Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Cow<'a, Binding>> {
    let prefix_mode = setting_bool(&binding.settings, "prefix");
    if binding.adapter.is_remote_database()
        || matches!(
            binding.adapter,
            crate::model::Adapter::Sqlite | crate::model::Adapter::Onelake
        )
        || !binding.path.iter().any(|file| {
            file.path().and_then(Path::to_str).is_some_and(|uri| {
                super::cloud_auth::is_cloud_uri_str(uri) && (prefix_mode || uri.ends_with('/'))
            })
        })
    {
        return Ok(Cow::Borrowed(binding));
    }
    super::bindings::check_settings(binding)?;
    let mut resolved = binding.clone();
    resolved.path = expand_cloud_paths(binding, policy, cancel)?
        .try_into()
        .map_err(|reason| err("INVALID_BINDING", reason))?;
    super::bindings::check_settings(&resolved)?;
    Ok(Cow::Owned(resolved))
}

fn expand_cloud_paths(
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<SourceFile>> {
    let prefix_mode = setting_bool(&binding.settings, "prefix");
    let mut expanded = Vec::new();
    for path in binding.path.iter() {
        let Some(raw) = path.path().and_then(Path::to_str) else {
            expanded.push(path.clone());
            continue;
        };
        if !super::cloud_auth::is_cloud_uri_str(raw) {
            expanded.push(path.clone());
            continue;
        }
        check_read_uri(raw, policy)?;
        let is_prefix = prefix_mode || raw.ends_with('/');
        if !is_prefix {
            expanded.push(path.clone());
            continue;
        }
        let settings = BTreeMap::new();
        let loc = CloudLocation::parse(raw, &settings)?;
        let policy_owned = policy.clone();
        let uris = run_async(cancel, async move {
            let store = build_store(&loc, &settings, &policy_owned, cancel).await?;
            ordered_object_uris(store.as_ref(), &loc, &policy_owned, cancel).await
        })?;
        for uri in uris {
            check_read_uri(&uri, policy)?;
            expanded.push(PathBuf::from(uri).into());
        }
    }
    Ok(expanded)
}

async fn ordered_object_uris(
    store: &dyn ObjectStore,
    loc: &CloudLocation,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    let prefix = if loc.key.is_empty() {
        None
    } else {
        Some(
            ObjectPath::from_url_path(&loc.key)
                .map_err(|_| err("INVALID_BINDING", "invalid cloud object prefix"))?,
        )
    };
    let mut stream = store.list(prefix.as_ref());
    let mut keys = Vec::new();
    let mut listing_bytes = 0usize;
    while let Some(meta) = stream.try_next().await.map_err(|_| {
        err(
            "SOURCE_ACCESS",
            "could not list objects under the cloud storage prefix",
        )
    })? {
        check_cancel(cancel)?;
        let key = meta.location.to_string();
        if meta.size == 0 && key.ends_with('/') {
            continue;
        }
        listing_bytes =
            listing_bytes.saturating_add(key.len().saturating_add(std::mem::size_of::<String>()));
        limit(
            listing_bytes <= policy.limits.input_bytes,
            "cloud object listing bytes",
        )?;
        keys.push(key);
    }
    keys.sort();
    if keys.is_empty() {
        return Err(err(
            "SOURCE_ACCESS",
            "cloud storage prefix matched no objects",
        ));
    }
    Ok(keys
        .into_iter()
        .map(|k| loc.uri_for_key(&k))
        .collect::<Vec<_>>())
}

/// Read one cloud object into memory while enforcing `allowed_read_uris`,
/// `limits.file_bytes`, `limits.input_bytes`, cancellation, and `SOURCE_CHANGED`
/// detection via ETag / version comparison.
pub(crate) fn read_cloud_bytes(
    uri: &str,
    settings: &BTreeMap<String, serde_json::Value>,
    policy: &Policy,
    total: &mut usize,
    meter: Option<&AtomicUsize>,
    cancel: &AtomicBool,
) -> Result<CloudObject> {
    check_read_uri(uri, policy)?;
    let loc = CloudLocation::parse(uri, settings)?;
    if loc.key.is_empty() {
        return Err(err(
            "INVALID_BINDING",
            "cloud storage URI must name an object path",
        ));
    }
    let settings = settings.clone();
    let policy_owned = policy.clone();
    let start_total = *total;
    let obj = run_async(cancel, async move {
        let store = build_store(&loc, &settings, &policy_owned, cancel).await?;
        let obj_path = ObjectPath::from_url_path(&loc.key)
            .map_err(|_| err("INVALID_BINDING", "invalid cloud object path"))?;
        let before = store.head(&obj_path).await.map_err(map_read_error)?;
        limit(
            before.size <= policy_owned.limits.file_bytes as u64,
            "encoded file bytes",
        )?;
        let get_opts = GetOptions {
            if_match: before.e_tag.clone(),
            ..Default::default()
        };
        let response = store
            .get_opts(&obj_path, get_opts)
            .await
            .map_err(map_read_error)?;
        if response.meta.size != before.size
            || response.meta.e_tag != before.e_tag
            || response.meta.version != before.version
            || response.meta.last_modified != before.last_modified
        {
            return Err(err(
                "SOURCE_CHANGED",
                "cloud object changed before its body was read",
            ));
        }
        let mut bytes = Vec::with_capacity(before.size as usize);
        let mut running = start_total;
        let mut stream = response.into_stream();
        while let Some(chunk) = stream.try_next().await.map_err(map_read_error)? {
            check_cancel(cancel)?;
            let n = chunk.len();
            limit(
                bytes.len().saturating_add(n) <= policy_owned.limits.file_bytes,
                "encoded file bytes",
            )?;
            running = running.saturating_add(n);
            limit(
                running <= policy_owned.limits.input_bytes,
                "aggregate encoded input bytes",
            )?;
            charge(
                meter,
                n,
                policy_owned.limits.input_bytes,
                "aggregate encoded input bytes",
            )?;
            bytes.extend_from_slice(&chunk);
        }
        let after = store.head(&obj_path).await.map_err(map_read_error)?;
        let changed = bytes.len() as u64 != before.size
            || after.size != before.size
            || (before.e_tag.is_some() && after.e_tag != before.e_tag)
            || (before.version.is_some() && after.version != before.version)
            || after.last_modified != before.last_modified;
        if changed {
            return Err(err(
                "SOURCE_CHANGED",
                "cloud object changed while reading; materialization is not certified",
            ));
        }
        Ok(CloudObject {
            bytes,
            etag: before.e_tag,
            version: before.version,
        })
    })?;
    *total = total.saturating_add(obj.bytes.len());
    Ok(obj)
}

/// List object keys relative to a cloud prefix URI (used by OneLake Delta log reader).
pub(crate) fn list_cloud_prefix(
    uri: &str,
    settings: &BTreeMap<String, serde_json::Value>,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    check_read_uri(uri, policy)?;
    let loc = CloudLocation::parse(uri, settings)?;
    let settings = settings.clone();
    let policy_owned = policy.clone();
    run_async(cancel, async move {
        let store = build_store(&loc, &settings, &policy_owned, cancel).await?;
        let prefix = if loc.key.is_empty() {
            None
        } else {
            Some(ObjectPath::from(loc.key.as_str()))
        };
        let mut stream = store.list(prefix.as_ref());
        let mut keys = Vec::new();
        while let Some(meta) = stream.try_next().await.map_err(map_read_error)? {
            check_cancel(cancel)?;
            keys.push(meta.location.to_string());
        }
        keys.sort();
        Ok(keys)
    })
}

/// Write an object atomically without overwriting (`PutMode::Create`).
pub(crate) async fn put_new_object(
    store: &Arc<dyn ObjectStore>,
    path: &ObjectPath,
    bytes: Vec<u8>,
) -> Result<()> {
    let opts = PutOptions {
        mode: PutMode::Create,
        ..Default::default()
    };
    store
        .put_opts(path, PutPayload::from(bytes), opts)
        .await
        .map_err(map_write_error)?;
    Ok(())
}

/// Check that a destination cloud URI is permitted and return its parsed location.
pub(crate) fn parse_output_location(uri: &str, policy: &Policy) -> Result<CloudLocation> {
    check_output_uri(uri, policy)?;
    CloudLocation::parse(uri, &BTreeMap::new()).map_err(|mut e| {
        e.phase = Phase::Delivery;
        e
    })
}

fn map_read_error(cause: object_store::Error) -> Error {
    match cause {
        object_store::Error::NotFound { .. } => {
            err("SOURCE_ACCESS", "the bound cloud object does not exist")
        }
        object_store::Error::Precondition { .. } => err(
            "SOURCE_CHANGED",
            "cloud object changed while reading; materialization is not certified",
        ),
        object_store::Error::PermissionDenied { .. }
        | object_store::Error::Unauthenticated { .. } => err(
            "SOURCE_ACCESS",
            "cloud storage authentication or permission failed",
        ),
        _ => err("SOURCE_ACCESS", "could not read from cloud object storage"),
    }
}

fn map_write_error(cause: object_store::Error) -> Error {
    match cause {
        object_store::Error::AlreadyExists { .. } | object_store::Error::Precondition { .. } => {
            Error::new(
                "OUTPUT_EXISTS",
                Phase::Delivery,
                "cloud destination already exists; bundles never overwrite",
            )
        }
        object_store::Error::PermissionDenied { .. }
        | object_store::Error::Unauthenticated { .. } => Error::new(
            "OUTPUT_IO",
            Phase::Delivery,
            "cloud storage write authentication or permission failed",
        ),
        _ => Error::new(
            "OUTPUT_IO",
            Phase::Delivery,
            "could not write bundle object to cloud storage",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_azure_adls_s3_and_gcs_uris() {
        let empty = BTreeMap::new();
        let az = CloudLocation::parse("az://myacct/mycontainer/dir/file.csv", &empty).unwrap();
        assert_eq!(az.scheme, CloudScheme::Az);
        assert_eq!(az.account.as_deref(), Some("myacct"));
        assert_eq!(az.bucket_or_container, "mycontainer");
        assert_eq!(az.key, "dir/file.csv");
        assert_eq!(
            az.uri_for_key("dir/file.csv"),
            "az://myacct/mycontainer/dir/file.csv"
        );

        let abfss = CloudLocation::parse(
            "abfss://lake@myacct.dfs.core.windows.net/tables/sales/part-0.parquet",
            &empty,
        )
        .unwrap();
        assert_eq!(abfss.scheme, CloudScheme::Abfss);
        assert_eq!(abfss.account.as_deref(), Some("myacct"));
        assert_eq!(abfss.bucket_or_container, "lake");
        assert_eq!(abfss.key, "tables/sales/part-0.parquet");
        assert!(!abfss.fabric_endpoint);

        let fabric = CloudLocation::parse(
            "abfss://workspace@onelake.dfs.fabric.microsoft.com/lakehouse.Lakehouse/Tables/items",
            &empty,
        )
        .unwrap();
        assert!(fabric.fabric_endpoint);
        assert_eq!(fabric.bucket_or_container, "workspace");

        let s3 = CloudLocation::parse("s3://acme-bucket/2026/a.json", &empty).unwrap();
        assert_eq!(s3.bucket_or_container, "acme-bucket");
        assert_eq!(s3.key, "2026/a.json");

        let gs = CloudLocation::parse("gs://gcp-bucket/data/x.parquet", &empty).unwrap();
        assert_eq!(gs.bucket_or_container, "gcp-bucket");
        assert_eq!(gs.key, "data/x.parquet");
    }
}

#[cfg(test)]
mod prefix_tests {
    use super::*;
    use object_store::memory::InMemory;

    #[tokio::test]
    async fn prefix_listing_orders_keys_and_preserves_reserved_characters() {
        let store = InMemory::new();
        for key in ["data/z.csv", "data/a #.csv", "database/no.csv"] {
            store
                .put(&ObjectPath::parse(key).unwrap(), vec![1].into())
                .await
                .unwrap();
        }
        let location = CloudLocation::parse("s3://bucket/data/", &BTreeMap::new()).unwrap();
        let uris = ordered_object_uris(
            &store,
            &location,
            &Policy::default(),
            &AtomicBool::new(false),
        )
        .await
        .unwrap();
        assert_eq!(
            uris,
            ["s3://bucket/data/a%20%23.csv", "s3://bucket/data/z.csv"]
        );
    }
}
