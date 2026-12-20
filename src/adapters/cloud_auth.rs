//! Shared URI classification, Policy allowlist enforcement, and non-recipe cloud
//! authentication helpers (Azure Entra ID, AWS RDS IAM, GCP ADC) used by networked
//! database and cloud object storage connectors.
//!
//! Credentials, tokens, and passphrases are never stored inside `.iresiphi` recipes
//! and are never written into error messages or binding identities.
use super::{budgets::limit, check_cancel, err, files::open_permitted};
use crate::model::{Error, Phase, Policy, Result};
use chrono::Utc;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use url::Url;

const CLOUD_SCHEMES: [&str; 4] = ["az://", "abfss://", "s3://", "gs://"];
const DATABASE_SCHEMES: [&str; 5] = [
    "postgres://",
    "postgresql://",
    "mssql://",
    "azure_sql://",
    "azuresql://",
];
const SNOWFLAKE_SCHEMES: [&str; 1] = ["snowflake://"];

/// Whether `path` is written as a cloud object storage URI (`az://`, `abfss://`, `s3://`, `gs://`).
pub(crate) fn is_cloud_uri_str(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    CLOUD_SCHEMES.iter().any(|scheme| lower.starts_with(scheme))
}

/// Whether `path` is a cloud object storage URI.
pub(crate) fn is_cloud_uri(path: &Path) -> bool {
    path.to_str().is_some_and(is_cloud_uri_str)
}

/// Whether `path` is a networked database URI (`postgres://`, `mssql://`, `azure_sql://`, etc.).
pub(crate) fn is_database_uri_str(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    DATABASE_SCHEMES
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// Whether `path` is a networked database URI.
pub(crate) fn is_database_uri(path: &Path) -> bool {
    path.to_str().is_some_and(is_database_uri_str)
}

/// Whether `path` is a Snowflake destination/source URI (`snowflake://`).
pub(crate) fn is_snowflake_uri_str(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    SNOWFLAKE_SCHEMES
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// Whether `path` is a Snowflake URI.
pub(crate) fn is_snowflake_uri(path: &Path) -> bool {
    path.to_str().is_some_and(is_snowflake_uri_str)
}

/// Whether `path` is any remote URI that must never be canonicalized as a local filesystem path.
pub(crate) fn is_remote_uri_str(path: &str) -> bool {
    is_cloud_uri_str(path) || is_database_uri_str(path) || is_snowflake_uri_str(path)
}

/// Whether `path` is any remote URI.
pub(crate) fn is_remote_uri(path: &Path) -> bool {
    path.to_str().is_some_and(is_remote_uri_str)
}

/// Normalized representation of a cloud URI (`scheme://authority/path`) used for prefix checks.
pub(crate) fn normalize_cloud_uri(raw: &str) -> Result<String> {
    let parsed = Url::parse(raw).map_err(|_| {
        err(
            "INVALID_BINDING",
            "cloud storage location must be a valid URI",
        )
    })?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "az" | "abfss" | "s3" | "gs") {
        return Err(err(
            "INVALID_BINDING",
            format!("unsupported cloud storage URI scheme {scheme:?}"),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(err(
            "POLICY_DENIED",
            "cloud storage URIs must not carry query strings or fragments",
        ));
    }
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host.is_empty() {
        return Err(err(
            "INVALID_BINDING",
            "cloud storage URI requires a container, bucket, or account authority",
        ));
    }
    let mut authority = String::new();
    if !parsed.username().is_empty() {
        if parsed.password().is_some() {
            return Err(err(
                "POLICY_DENIED",
                "cloud storage URIs must not embed passwords or secrets",
            ));
        }
        authority.push_str(&parsed.username().to_ascii_lowercase());
        authority.push('@');
    }
    authority.push_str(&host);
    if let Some(port) = parsed.port() {
        authority.push(':');
        authority.push_str(&port.to_string());
    }
    let raw_path = parsed.path();
    let mut segments = Vec::new();
    for part in raw_path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains('\\') || part.contains('\0') {
            return Err(err(
                "POLICY_DENIED",
                "cloud storage URI contains forbidden path traversal",
            ));
        }
        segments.push(part);
    }
    if segments.is_empty() {
        Ok(format!("{scheme}://{authority}"))
    } else {
        Ok(format!("{scheme}://{authority}/{}", segments.join("/")))
    }
}

fn uri_matches_prefix(target: &str, allowed: &str) -> bool {
    let Ok(target) = normalize_cloud_uri(target) else {
        return false;
    };
    let Ok(allowed) = normalize_cloud_uri(allowed) else {
        return false;
    };
    target == allowed
        || target
            .strip_prefix(&allowed)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Enforce `policy.allowed_read_uris` for a cloud object URI (deny-all when empty).
pub(crate) fn check_read_uri(uri: &str, policy: &Policy) -> Result<()> {
    let _ = normalize_cloud_uri(uri)?;
    if policy
        .allowed_read_uris
        .iter()
        .any(|prefix| uri_matches_prefix(uri, prefix))
    {
        Ok(())
    } else {
        Err(err(
            "POLICY_DENIED",
            "cloud source URI lies outside allowed_read_uris",
        )
        .with_remediation(
            "Add the URI or its container/bucket prefix to policy.allowed_read_uris.",
        ))
    }
}

/// Enforce `policy.allowed_output_uris` for a cloud output destination URI (deny-all when empty).
pub(crate) fn check_output_uri(uri: &str, policy: &Policy) -> Result<()> {
    let _ = normalize_cloud_uri(uri).map_err(|mut e| {
        e.phase = Phase::Delivery;
        e
    })?;
    if policy
        .allowed_output_uris
        .iter()
        .any(|prefix| uri_matches_prefix(uri, prefix))
    {
        Ok(())
    } else {
        Err(Error::new(
            "POLICY_DENIED",
            Phase::Delivery,
            "cloud destination URI lies outside allowed_output_uris",
        )
        .with_remediation(
            "Add the destination URI or its container/bucket prefix to policy.allowed_output_uris.",
        ))
    }
}

/// Canonical string form of a database target for `allowed_database_targets`.
pub(crate) fn canonical_database_target(
    scheme: &str,
    host: &str,
    port: u16,
    database: &str,
) -> String {
    let scheme = normalize_db_scheme(scheme);
    let host = host.trim().to_ascii_lowercase();
    if database.is_empty() {
        format!("{scheme}://{host}:{port}")
    } else {
        format!("{scheme}://{host}:{port}/{database}")
    }
}

fn normalize_db_scheme(scheme: &str) -> &'static str {
    match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => "postgres",
        "mssql" | "azure_sql" | "azuresql" | "sqlserver" => "mssql",
        "snowflake" => "snowflake",
        _ => "database",
    }
}

struct ParsedDbRule {
    scheme: Option<&'static str>,
    host: String,
    port: Option<u16>,
    database: Option<String>,
}

fn parse_db_rule(rule: &str) -> Option<ParsedDbRule> {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (scheme, rest) = if let Some((s, tail)) = trimmed.split_once("://") {
        (Some(normalize_db_scheme(s)), tail)
    } else {
        (None, trimmed)
    };
    let (host_port, database) = match rest.split_once('/') {
        Some((hp, db)) => (
            hp,
            (!db.is_empty()).then(|| db.trim_end_matches('/').to_owned()),
        ),
        None => (rest, None),
    };
    if host_port.is_empty() {
        return None;
    }
    let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, after) = bracketed.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse::<u16>().ok()?),
            None if after.is_empty() => None,
            None => return None,
        };
        (h.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = host_port.rsplit_once(':') {
        (h.to_ascii_lowercase(), Some(p.parse::<u16>().ok()?))
    } else {
        (host_port.to_ascii_lowercase(), None)
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedDbRule {
        scheme,
        host,
        port,
        database,
    })
}

/// Enforce `policy.allowed_database_targets` for a networked database connection.
pub(crate) fn check_database_target(
    scheme: &str,
    host: &str,
    port: u16,
    database: &str,
    policy: &Policy,
) -> Result<()> {
    let norm_scheme = normalize_db_scheme(scheme);
    let norm_host = host.trim().to_ascii_lowercase();
    let allowed = policy.allowed_database_targets.iter().any(|entry| {
        let Some(rule) = parse_db_rule(entry) else {
            return false;
        };
        if let Some(rule_scheme) = rule.scheme
            && rule_scheme != norm_scheme
        {
            return false;
        }
        if rule.host != norm_host {
            return false;
        }
        if let Some(rule_port) = rule.port
            && rule_port != port
        {
            return false;
        }
        if let Some(rule_db) = &rule.database
            && rule_db != database
        {
            return false;
        }
        true
    });
    if allowed {
        Ok(())
    } else {
        Err(err(
            "POLICY_DENIED",
            "database target lies outside policy.allowed_database_targets",
        )
        .with_remediation(
            "Add the host, host:port, or scheme://host:port/database to policy.allowed_database_targets.",
        ))
    }
}

/// Validate that an environment variable name is well-formed (never an inline secret).
pub(crate) fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !name.as_bytes()[0].is_ascii_digit()
}

/// Read a secret from an environment variable without revealing its value in diagnostics.
pub(crate) fn read_secret_env(var: &str) -> Result<String> {
    if !valid_env_name(var) {
        return Err(err(
            "INVALID_BINDING",
            "secret environment variable name must contain ASCII letters, digits, or underscores",
        ));
    }
    std::env::var(var).map_err(|_| {
        err(
            "SOURCE_ACCESS",
            format!("required secret environment variable {var} is not set"),
        )
        .with_remediation("Supply credentials via environment variables or permitted secret files, never in recipes.")
    })
}

/// Read a secret from a file below `policy.allowed_read_roots`, bounded to 64 KiB.
pub(crate) fn read_secret_file(path: &Path, roots: &[PathBuf], label: &str) -> Result<String> {
    let file = open_permitted(path, roots)?;
    let mut text = String::new();
    file.take(65537)
        .read_to_string(&mut text)
        .map_err(|_| err("SOURCE_ACCESS", format!("could not read {label}")))?;
    limit(text.len() <= 65536, label)?;
    Ok(text.trim_end_matches(['\r', '\n']).to_owned())
}

/// Non-secret configuration for Azure Entra ID token acquisition.
#[derive(Debug, Clone, Default)]
pub(crate) struct AzureEntraOptions {
    pub tenant_id: Option<String>,
    pub client_id: Option<String>,
    pub client_secret_env: Option<String>,
    pub token_env: Option<String>,
    pub token_file: Option<PathBuf>,
    pub authority_host: Option<String>,
    pub imds_endpoint: Option<String>,
}

/// Acquire an Azure Entra ID OAuth2 access token using a standard non-recipe
/// DefaultAzureCredential chain:
/// 1. Explicit token (`token_env` or `token_file`)
/// 2. Service Principal (`tenant_id`/`AZURE_TENANT_ID`, `client_id`/`AZURE_CLIENT_ID`, `client_secret_env`/`AZURE_CLIENT_SECRET`)
/// 3. Workload Identity (`AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_FEDERATED_TOKEN_FILE`)
/// 4. Managed Identity (App Service `IDENTITY_ENDPOINT` or IMDS `169.254.169.254`)
/// 5. Azure CLI (`az account get-access-token`)
pub(crate) async fn acquire_azure_entra_token(
    scope: &str,
    options: &AzureEntraOptions,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<String> {
    check_cancel(cancel)?;
    if let Some(env_name) = &options.token_env {
        return read_secret_env(env_name);
    }
    if let Some(token_file) = &options.token_file {
        return read_secret_file(token_file, &policy.allowed_read_roots, "Azure token file");
    }
    if let Ok(token) = std::env::var("IRESIPHI_AZURE_ACCESS_TOKEN")
        && !token.is_empty()
    {
        return Ok(token);
    }

    let timeout = policy.limits.connect_timeout();
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "could not initialize Azure authentication HTTP client",
            )
        })?;

    let authority = options
        .authority_host
        .clone()
        .or_else(|| std::env::var("AZURE_AUTHORITY_HOST").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://login.microsoftonline.com".to_owned());
    let authority = authority.trim_end_matches('/');

    let tenant_id = options
        .tenant_id
        .clone()
        .or_else(|| std::env::var("AZURE_TENANT_ID").ok())
        .filter(|s| !s.is_empty());
    let client_id = options
        .client_id
        .clone()
        .or_else(|| std::env::var("AZURE_CLIENT_ID").ok())
        .filter(|s| !s.is_empty());
    let client_secret = match &options.client_secret_env {
        Some(env_name) => Some(read_secret_env(env_name)?),
        None => std::env::var("AZURE_CLIENT_SECRET")
            .ok()
            .filter(|s| !s.is_empty()),
    };

    // 2. Service Principal (client credentials)
    if let (Some(tenant), Some(cid), Some(secret)) = (&tenant_id, &client_id, &client_secret) {
        check_cancel(cancel)?;
        let url = format!("{authority}/{tenant}/oauth2/v2.0/token");
        let resp = client
            .post(&url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", cid.as_str()),
                ("client_secret", secret.as_str()),
                ("scope", scope),
            ])
            .send()
            .await
            .map_err(|_| {
                err(
                    "SOURCE_ACCESS",
                    "Azure Entra ID service principal token request failed",
                )
            })?;
        return parse_oauth_token_response(resp, "Azure Entra ID service principal").await;
    }

    // 3. Workload Identity (federated token assertion)
    if let (Some(tenant), Some(cid), Ok(token_file)) = (
        &tenant_id,
        &client_id,
        std::env::var("AZURE_FEDERATED_TOKEN_FILE"),
    ) && !token_file.is_empty()
    {
        check_cancel(cancel)?;
        let assertion = std::fs::read_to_string(&token_file)
            .map_err(|_| err("SOURCE_ACCESS", "could not read AZURE_FEDERATED_TOKEN_FILE"))?;
        let assertion = assertion.trim();
        let url = format!("{authority}/{tenant}/oauth2/v2.0/token");
        let resp = client
            .post(&url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", cid.as_str()),
                (
                    "client_assertion_type",
                    "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
                ),
                ("client_assertion", assertion),
                ("scope", scope),
            ])
            .send()
            .await
            .map_err(|_| {
                err(
                    "SOURCE_ACCESS",
                    "Azure Entra ID workload identity token request failed",
                )
            })?;
        return parse_oauth_token_response(resp, "Azure Entra ID workload identity").await;
    }

    // 4a. App Service / Container Apps Managed Identity
    let resource = scope.strip_suffix("/.default").unwrap_or(scope);
    if let (Ok(endpoint), Ok(header)) = (
        std::env::var("IDENTITY_ENDPOINT"),
        std::env::var("IDENTITY_HEADER"),
    ) && !endpoint.is_empty()
    {
        check_cancel(cancel)?;
        let mut req = client
            .get(&endpoint)
            .header("X-IDENTITY-HEADER", header)
            .query(&[("api-version", "2019-08-01"), ("resource", resource)]);
        if let Some(cid) = &client_id {
            req = req.query(&[("client_id", cid.as_str())]);
        }
        let resp = req.send().await.map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "Azure Managed Identity token request failed",
            )
        })?;
        return parse_oauth_token_response(resp, "Azure Managed Identity").await;
    }

    // 4b. IMDS Managed Identity (when explicitly configured or running on Azure VM)
    if let Some(imds) = options
        .imds_endpoint
        .clone()
        .or_else(|| std::env::var("AZURE_IMDS_ENDPOINT").ok())
        .filter(|s| !s.is_empty())
    {
        check_cancel(cancel)?;
        let url = format!(
            "{}/metadata/identity/oauth2/token",
            imds.trim_end_matches('/')
        );
        let mut req = client
            .get(&url)
            .header("Metadata", "true")
            .query(&[("api-version", "2018-02-01"), ("resource", resource)]);
        if let Some(cid) = &client_id {
            req = req.query(&[("client_id", cid.as_str())]);
        }
        let resp = req
            .send()
            .await
            .map_err(|_| err("SOURCE_ACCESS", "Azure IMDS token request failed"))?;
        return parse_oauth_token_response(resp, "Azure IMDS").await;
    }

    // 5. Azure CLI fallback (`az account get-access-token`)
    check_cancel(cancel)?;
    let az_output = std::process::Command::new("az")
        .args([
            "account",
            "get-access-token",
            "--resource",
            resource,
            "--output",
            "json",
        ])
        .output();
    if let Ok(output) = az_output
        && output.status.success()
        && let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && let Some(token) = payload
            .get("accessToken")
            .and_then(serde_json::Value::as_str)
        && !token.is_empty()
    {
        return Ok(token.to_owned());
    }

    Err(err(
        "SOURCE_ACCESS",
        "could not acquire an Azure Entra ID access token from configured credential sources",
    )
    .with_remediation(
        "Configure AZURE_TENANT_ID/AZURE_CLIENT_ID/AZURE_CLIENT_SECRET, AZURE_FEDERATED_TOKEN_FILE, Managed Identity, Azure CLI login, or token_env/token_file.",
    ))
}

async fn parse_oauth_token_response(resp: reqwest::Response, provider: &str) -> Result<String> {
    if !resp.status().is_success() {
        return Err(err(
            "SOURCE_ACCESS",
            format!("{provider} returned HTTP {}", resp.status().as_u16()),
        ));
    }
    let body: serde_json::Value = resp.json().await.map_err(|_| {
        err(
            "SOURCE_ACCESS",
            format!("{provider} returned invalid token JSON"),
        )
    })?;
    body.get("access_token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            err(
                "SOURCE_ACCESS",
                format!("{provider} response omitted access_token"),
            )
        })
}

/// Generate a standard AWS RDS IAM authentication token using AWS SigV4 presigned query parameters.
/// Uses `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, optional `AWS_SESSION_TOKEN` from the environment.
pub(crate) fn generate_aws_rds_iam_token(
    host: &str,
    port: u16,
    user: &str,
    region: &str,
) -> Result<String> {
    let access_key = std::env::var("AWS_ACCESS_KEY_ID").map_err(|_| {
        err(
            "SOURCE_ACCESS",
            "AWS RDS IAM authentication requires AWS_ACCESS_KEY_ID",
        )
    })?;
    let secret_key = std::env::var("AWS_SECRET_ACCESS_KEY").map_err(|_| {
        err(
            "SOURCE_ACCESS",
            "AWS RDS IAM authentication requires AWS_SECRET_ACCESS_KEY",
        )
    })?;
    let session_token = std::env::var("AWS_SESSION_TOKEN")
        .ok()
        .filter(|s| !s.is_empty());
    let now = Utc::now();
    Ok(sign_aws_rds_iam_token(
        host,
        port,
        user,
        region,
        &access_key,
        &secret_key,
        session_token.as_deref(),
        &now.format("%Y%m%dT%H%M%SZ").to_string(),
        &now.format("%Y%m%d").to_string(),
    ))
}

const AWS_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'!')
    .add(b'"')
    .add(b'#')
    .add(b'$')
    .add(b'%')
    .add(b'&')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b'+')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

fn aws_encode(value: &str) -> String {
    utf8_percent_encode(value, AWS_ENCODE_SET).to_string()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_pad = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&digest);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

#[allow(clippy::too_many_arguments)]
fn sign_aws_rds_iam_token(
    host: &str,
    port: u16,
    user: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
    session_token: Option<&str>,
    amz_date: &str,
    date_stamp: &str,
) -> String {
    let credential_scope = format!("{date_stamp}/{region}/rds-db/aws4_request");
    let credential = format!("{access_key}/{credential_scope}");
    let mut params = BTreeMap::new();
    params.insert("Action", "connect".to_owned());
    params.insert("DBUser", user.to_owned());
    params.insert("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned());
    params.insert("X-Amz-Credential", credential);
    params.insert("X-Amz-Date", amz_date.to_owned());
    params.insert("X-Amz-Expires", "900".to_owned());
    params.insert("X-Amz-SignedHeaders", "host".to_owned());
    if let Some(token) = session_token {
        params.insert("X-Amz-Security-Token", token.to_owned());
    }
    let canonical_query = params
        .iter()
        .map(|(k, v)| format!("{}={}", aws_encode(k), aws_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let authority = format!("{host}:{port}");
    let canonical_headers = format!("host:{authority}\n");
    let empty_hash = crate::validation::hex(&Sha256::digest(b""));
    let canonical_request =
        format!("GET\n/\n{canonical_query}\n{canonical_headers}\nhost\n{empty_hash}");
    let request_hash = crate::validation::hex(&Sha256::digest(canonical_request.as_bytes()));
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{request_hash}");
    let k_date = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"rds-db");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = crate::validation::hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    format!("{authority}/?{canonical_query}&X-Amz-Signature={signature}")
}

/// Acquire a GCP OAuth2 access token from ADC / metadata server for workload identity / OAuth flows.
pub(crate) async fn acquire_gcp_token(
    scope: &str,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<String> {
    check_cancel(cancel)?;
    if let Ok(token) = std::env::var("IRESIPHI_GCP_ACCESS_TOKEN")
        && !token.is_empty()
    {
        return Ok(token);
    }
    let timeout = policy.limits.connect_timeout();
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "could not initialize GCP authentication HTTP client",
            )
        })?;

    if let Ok(host) = std::env::var("GCE_METADATA_HOST")
        && !host.is_empty()
    {
        let base = if host.starts_with("http://") || host.starts_with("https://") {
            host
        } else {
            format!("http://{host}")
        };
        let url = format!(
            "{}/computeMetadata/v1/instance/service-accounts/default/token",
            base.trim_end_matches('/')
        );
        let resp = client
            .get(&url)
            .header("Metadata-Flavor", "Google")
            .query(&[("scopes", scope)])
            .send()
            .await
            .map_err(|_| err("SOURCE_ACCESS", "GCP metadata token request failed"))?;
        return parse_oauth_token_response(resp, "GCP metadata server").await;
    }

    // Standard authorized_user ADC JSON via GOOGLE_APPLICATION_CREDENTIALS
    if let Ok(path) = std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
        && !path.is_empty()
    {
        let text = std::fs::read_to_string(&path).map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "could not read GOOGLE_APPLICATION_CREDENTIALS",
            )
        })?;
        let cred: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "GOOGLE_APPLICATION_CREDENTIALS is not valid JSON",
            )
        })?;
        if cred.get("type").and_then(serde_json::Value::as_str) == Some("authorized_user")
            && let (Some(cid), Some(secret), Some(refresh)) = (
                cred.get("client_id").and_then(serde_json::Value::as_str),
                cred.get("client_secret")
                    .and_then(serde_json::Value::as_str),
                cred.get("refresh_token")
                    .and_then(serde_json::Value::as_str),
            )
        {
            let token_uri = cred
                .get("token_uri")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("https://oauth2.googleapis.com/token");
            let resp = client
                .post(token_uri)
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", cid),
                    ("client_secret", secret),
                    ("refresh_token", refresh),
                ])
                .send()
                .await
                .map_err(|_| err("SOURCE_ACCESS", "GCP ADC refresh token exchange failed"))?;
            return parse_oauth_token_response(resp, "GCP ADC").await;
        }
    }

    Err(err(
        "SOURCE_ACCESS",
        "could not acquire a GCP access token from Application Default Credentials",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_uri_prefix_matching_respects_boundaries() {
        let mut policy = Policy::default();
        policy.allowed_read_uris = vec![
            "s3://acme-data/invoices".into(),
            "az://acct/container/2026/".into(),
            "abfss://fs@acct.dfs.core.windows.net/lake".into(),
            "gs://bucket-a".into(),
        ];
        assert!(check_read_uri("s3://acme-data/invoices/jan.csv", &policy).is_ok());
        assert!(check_read_uri("s3://acme-data/invoices", &policy).is_ok());
        assert!(check_read_uri("s3://acme-data/invoices_other/jan.csv", &policy).is_err());
        assert!(check_read_uri("s3://acme-data/invoices/../secret.csv", &policy).is_err());
        assert!(check_read_uri("az://acct/container/2026/a.parquet", &policy).is_ok());
        assert!(check_read_uri("abfss://fs@acct.dfs.core.windows.net/lake/t", &policy).is_ok());
        assert!(check_read_uri("gs://bucket-a/file.json", &policy).is_ok());
        assert!(check_read_uri("gs://bucket-ab/file.json", &policy).is_err());
    }

    #[test]
    fn database_target_allowlist_checks_scheme_host_port_database() {
        let mut policy = Policy::default();
        policy.allowed_database_targets = vec![
            "postgres://db.example.com:5432/analytics".into(),
            "sql.example.com/finance".into(),
            "readonly.internal:1433".into(),
        ];
        assert!(
            check_database_target("postgres", "db.example.com", 5432, "analytics", &policy).is_ok()
        );
        assert!(
            check_database_target("postgres", "DB.EXAMPLE.COM", 5432, "analytics", &policy).is_ok()
        );
        assert!(
            check_database_target("postgres", "db.example.com", 5432, "other", &policy).is_err()
        );
        assert!(
            check_database_target("postgres", "db.example.com", 5433, "analytics", &policy)
                .is_err()
        );
        assert!(
            check_database_target("mssql", "db.example.com", 5432, "analytics", &policy).is_err()
        );
        assert!(
            check_database_target("mssql", "sql.example.com", 1433, "finance", &policy).is_ok()
        );
        assert!(
            check_database_target("azure_sql", "readonly.internal", 1433, "anydb", &policy).is_ok()
        );
    }

    #[test]
    fn aws_rds_iam_token_signature_is_deterministic() {
        let token = sign_aws_rds_iam_token(
            "mydb.example.us-east-1.rds.amazonaws.com",
            5432,
            "reader",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            None,
            "20261220T000000Z",
            "20261220",
        );
        assert!(token.starts_with(
            "mydb.example.us-east-1.rds.amazonaws.com:5432/?Action=connect&DBUser=reader&"
        ));
        assert!(token.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(token.contains("X-Amz-Signature="));
        assert_eq!(token.split("X-Amz-Signature=").nth(1).unwrap().len(), 64);
    }
}
