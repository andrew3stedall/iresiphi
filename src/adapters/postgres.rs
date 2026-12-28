//! Read and inspect PostgreSQL tables and read-only views over authorized Unix sockets
//! or TCP/TLS connections, with non-recipe authentication and optional pushdown.
use super::{
    budgets::{Used, limit},
    check_cancel,
    cloud_auth::{
        AzureEntraOptions, acquire_azure_entra_token, check_database_target,
        generate_aws_rds_iam_token, is_database_uri, read_secret_env, read_secret_file,
    },
    column_rows::ColumnCollector,
    err,
    files::open_permitted,
    formats::Formats,
    readings::Stored,
    values::{ValueFailures, blank_row, projected_names, value_from_text},
};
use crate::model::*;
use crate::placement::{Pushed, ScanAt, SqlValue};
use futures::{TryStreamExt, pin_mut};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime, pem::PemObject},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    future::Future,
    io::{self, Read},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::{
    Client, Config, IsolationLevel, NoTls, Transaction,
    tls::{ChannelBinding, TlsConnect, TlsStream},
    types::{ToSql, Type as PgType},
};
use tokio_rustls::{TlsConnector, client::TlsStream as RustlsStream};

pub(super) const SETTINGS: &[&str] = &[
    "host",
    "port",
    "database",
    "timezone",
    "user",
    "schema",
    "table",
    "sslmode",
    "sslrootcert",
    "sslcert",
    "sslkey",
    "auth_mode",
    "password_env",
    "password_file",
    "pgpass_file",
    "service",
    "service_file",
    "aws_region",
    "tenant_id",
    "client_id",
    "client_secret_env",
    "token_env",
    "token_file",
];

/// Outcome of reading a PostgreSQL source, including placement metadata when reduced.
pub(super) struct PgRead {
    pub(super) fingerprint: String,
    pub(super) bytes_read: usize,
    pub(super) total_rows: usize,
    pub(super) placement: Option<serde_json::Value>,
}

/// One table or view inspected by `inspect()`.
pub(super) struct InspectedPgTable {
    pub(super) name: String,
    pub(super) columns: Vec<(String, Stored)>,
    pub(super) rows: Vec<Vec<Option<String>>>,
}

fn unavailable(_: tokio_postgres::Error) -> Error {
    err(
        "SOURCE_ACCESS",
        "PostgreSQL could not connect or read the declared relation",
    )
    .with_remediation(
        "Check the host/socket, TLS mode, database, role, authentication, and SELECT permission.",
    )
}

fn opt_setting<'a>(binding: &'a Binding, name: &str) -> Result<Option<&'a str>> {
    match binding.settings.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value))
            if !value.is_empty() && value.len() <= 512 && !value.contains('\0') =>
        {
            Ok(Some(value.as_str()))
        }
        _ => Err(err(
            "INVALID_BINDING",
            format!("PostgreSQL setting {name} must be a non-empty string"),
        )),
    }
}

fn ident_setting(value: Option<String>, name: &str) -> Result<String> {
    match value {
        Some(v) if !v.is_empty() && v.len() <= 63 && !v.contains('\0') => Ok(v),
        _ => Err(err(
            "INVALID_BINDING",
            format!("PostgreSQL requires a valid {name} name"),
        )),
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Drive socket/TCP I/O on a separate runtime, including when a caller has its own.
fn run<T: Send>(cancel: &AtomicBool, read: impl Future<Output = Result<T>> + Send) -> Result<T> {
    check_cancel(cancel)?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| err("SOURCE_ACCESS", "could not initialize PostgreSQL I/O"))?;
                runtime.block_on(async {
                    let stop = async {
                        loop {
                            check_cancel(cancel)?;
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    tokio::select! {
                        result = read => result,
                        result = stop => result,
                    }
                })
            })
            .join()
            .unwrap_or_else(|_| Err(err("SOURCE_ACCESS", "PostgreSQL read stopped unexpectedly")))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SslMode {
    Disable,
    Require,
    VerifyCa,
    VerifyFull,
}

impl SslMode {
    fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "disable" => Ok(Self::Disable),
            "require" => Ok(Self::Require),
            "verify-ca" | "verify_ca" => Ok(Self::VerifyCa),
            "verify-full" | "verify_full" => Ok(Self::VerifyFull),
            _ => Err(err(
                "INVALID_BINDING",
                "PostgreSQL sslmode must be verify-full, verify-ca, require, or disable",
            )),
        }
    }
}

#[derive(Debug, Clone)]
enum Transport {
    UnixSocket(PathBuf),
    Tcp { host: String, port: u16 },
}

#[derive(Debug)]
struct ResolvedConnection {
    /// Opened, and so permitted, before any credential was looked up.
    #[cfg(target_os = "linux")]
    socket: Option<std::fs::File>,
    transport: Transport,
    database: String,
    user: String,
    sslmode: SslMode,
    sslrootcert: Option<PathBuf>,
    sslcert: Option<PathBuf>,
    sslkey: Option<PathBuf>,
    password: Option<String>,
}

/// Parse a `pg_service.conf` INI-style section for `[service]`.
fn load_service_section(
    service_name: &str,
    explicit_file: Option<&Path>,
    policy: &Policy,
) -> Result<BTreeMap<String, String>> {
    let text = if let Some(path) = explicit_file {
        read_secret_file(path, &policy.allowed_read_roots, "PostgreSQL service file")?
    } else {
        let path = std::env::var("PGSERVICEFILE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".pg_service.conf"))
            })
            .ok_or_else(|| {
                err(
                    "SOURCE_ACCESS",
                    "PostgreSQL service file location could not be determined",
                )
            })?;
        let file = std::fs::File::open(&path)
            .map_err(|_| err("SOURCE_ACCESS", "could not open PostgreSQL service file"))?;
        let mut buf = String::new();
        file.take(65537)
            .read_to_string(&mut buf)
            .map_err(|_| err("SOURCE_ACCESS", "could not read PostgreSQL service file"))?;
        limit(buf.len() <= 65536, "PostgreSQL service file bytes")?;
        buf
    };
    parse_pg_service(&text, service_name).ok_or_else(|| {
        err(
            "INVALID_BINDING",
            format!("PostgreSQL service {service_name:?} was not found"),
        )
    })
}

fn parse_pg_service(text: &str, service_name: &str) -> Option<BTreeMap<String, String>> {
    let mut in_section = false;
    let mut found = false;
    let mut values = BTreeMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if in_section {
                break;
            }
            if section.trim() == service_name {
                in_section = true;
                found = true;
            }
            continue;
        }
        if in_section && let Some((k, v)) = line.split_once('=') {
            values.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    found.then_some(values)
}

/// Lookup a matching password from a `.pgpass` file (`hostname:port:database:username:password`).
fn lookup_pgpass(
    explicit_file: Option<&Path>,
    policy: &Policy,
    host: &str,
    port: u16,
    database: &str,
    user: &str,
) -> Result<Option<String>> {
    let text = if let Some(path) = explicit_file {
        read_secret_file(path, &policy.allowed_read_roots, "PostgreSQL pgpass file")?
    } else {
        let path = std::env::var("PGPASSFILE")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".pgpass"))
            });
        let Some(path) = path.filter(|p| p.is_file()) else {
            return Ok(None);
        };
        let file = std::fs::File::open(&path)
            .map_err(|_| err("SOURCE_ACCESS", "could not open PostgreSQL pgpass file"))?;
        let mut buf = String::new();
        file.take(65537)
            .read_to_string(&mut buf)
            .map_err(|_| err("SOURCE_ACCESS", "could not read PostgreSQL pgpass file"))?;
        limit(buf.len() <= 65536, "PostgreSQL pgpass file bytes")?;
        buf
    };
    Ok(parse_pgpass_match(&text, host, port, database, user))
}

fn split_pgpass_line(line: &str) -> Option<Vec<String>> {
    let mut parts = Vec::with_capacity(5);
    let mut current = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' && parts.len() < 4 {
            parts.push(std::mem::take(&mut current));
        } else {
            current.push(ch);
        }
    }
    parts.push(current);
    (parts.len() == 5).then_some(parts)
}

fn parse_pgpass_match(
    text: &str,
    host: &str,
    port: u16,
    database: &str,
    user: &str,
) -> Option<String> {
    let port_str = port.to_string();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(fields) = split_pgpass_line(line) else {
            continue;
        };
        let matches = |pattern: &str, value: &str, fold: bool| {
            pattern == "*"
                || if fold {
                    pattern.eq_ignore_ascii_case(value)
                } else {
                    pattern == value
                }
        };
        if matches(&fields[0], host, true)
            && matches(&fields[1], &port_str, false)
            && matches(&fields[2], database, false)
            && matches(&fields[3], user, false)
        {
            return Some(fields[4].clone());
        }
    }
    None
}

async fn resolve_connection(
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<ResolvedConnection> {
    let service_vals = if let Some(service) = opt_setting(binding, "service")? {
        let explicit = opt_setting(binding, "service_file")?.map(Path::new);
        load_service_section(service, explicit, policy)?
    } else {
        BTreeMap::new()
    };

    let path = binding.path.first();
    let uri_parsed = if is_database_uri(path) {
        let raw = path
            .to_str()
            .ok_or_else(|| err("INVALID_BINDING", "PostgreSQL URI must be valid UTF-8"))?;
        let parsed = url::Url::parse(raw)
            .map_err(|_| err("INVALID_BINDING", "invalid PostgreSQL connection URI"))?;
        if parsed.password().is_some() {
            return Err(err(
                "POLICY_DENIED",
                "PostgreSQL URIs must not embed passwords; use password_env, password_file, pgpass_file, or IAM auth",
            ));
        }
        Some(parsed)
    } else {
        None
    };

    let setting_host = opt_setting(binding, "host")?.map(str::to_owned);
    let uri_host = uri_parsed
        .as_ref()
        .and_then(|u| u.host_str().map(str::to_owned));
    let service_host = service_vals.get("host").cloned();
    let host = setting_host.or(uri_host).or(service_host);

    let setting_port = match binding.settings.get("port") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Number(n)) => {
            let p = n
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .filter(|&p| p > 0)
                .ok_or_else(|| err("INVALID_BINDING", "PostgreSQL port must be 1..65535"))?;
            Some(p)
        }
        _ => {
            return Err(err(
                "INVALID_BINDING",
                "PostgreSQL port must be an integer 1..65535",
            ));
        }
    };
    let uri_port = uri_parsed.as_ref().and_then(url::Url::port);
    let service_port = service_vals.get("port").and_then(|s| s.parse::<u16>().ok());
    let port = setting_port.or(uri_port).or(service_port).unwrap_or(5432);

    let database = ident_setting(
        opt_setting(binding, "database")?
            .map(str::to_owned)
            .or_else(|| {
                uri_parsed
                    .as_ref()
                    .map(|u| u.path().trim_start_matches('/').to_owned())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| service_vals.get("dbname").cloned())
            .or_else(|| service_vals.get("database").cloned()),
        "database",
    )?;
    let user = ident_setting(
        opt_setting(binding, "user")?
            .map(str::to_owned)
            .or_else(|| {
                uri_parsed
                    .as_ref()
                    .map(|u| u.username().to_owned())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| service_vals.get("user").cloned()),
        "user",
    )?;

    let transport = match host {
        Some(h) if !h.starts_with('/') => {
            check_database_target("postgres", &h, port, &database, policy)?;
            Transport::Tcp { host: h, port }
        }
        Some(socket_dir) => Transport::UnixSocket(PathBuf::from(socket_dir)),
        None => {
            if path.as_os_str().is_empty() {
                return Err(err(
                    "INVALID_BINDING",
                    "PostgreSQL requires either a local Unix socket path or a TCP host",
                ));
            }
            Transport::UnixSocket(path.clone())
        }
    };

    // A socket has to be permitted before a credential is looked up or asked for, as the
    // target of a TCP connection was above.
    #[cfg(target_os = "linux")]
    let socket = match &transport {
        Transport::UnixSocket(path) => {
            Some(super::files::open_socket(path, &policy.allowed_read_roots)?)
        }
        Transport::Tcp { .. } => None,
    };
    #[cfg(not(target_os = "linux"))]
    if let Transport::UnixSocket(path) = &transport {
        let path = std::path::absolute(path).map_err(super::io_error)?;
        let roots = &policy.allowed_read_roots;
        if !roots.iter().any(|root| path.starts_with(root)) {
            return Err(err(
                "POLICY_DENIED",
                "source lies outside allowed read roots",
            ));
        }
    }

    let sslmode = match opt_setting(binding, "sslmode")?
        .or_else(|| service_vals.get("sslmode").map(String::as_str))
    {
        Some(mode) => SslMode::parse(mode)?,
        None => match transport {
            Transport::Tcp { .. } => SslMode::VerifyFull,
            Transport::UnixSocket(_) => SslMode::Disable,
        },
    };

    let sslrootcert = opt_setting(binding, "sslrootcert")?
        .map(PathBuf::from)
        .or_else(|| service_vals.get("sslrootcert").map(PathBuf::from));
    let sslcert = opt_setting(binding, "sslcert")?
        .map(PathBuf::from)
        .or_else(|| service_vals.get("sslcert").map(PathBuf::from));
    let sslkey = opt_setting(binding, "sslkey")?
        .map(PathBuf::from)
        .or_else(|| service_vals.get("sslkey").map(PathBuf::from));

    if sslcert.is_some() != sslkey.is_some() {
        return Err(err(
            "INVALID_BINDING",
            "PostgreSQL client TLS authentication requires both sslcert and sslkey",
        ));
    }

    let auth_mode = opt_setting(binding, "auth_mode")?.unwrap_or("password");
    let password = match auth_mode.to_ascii_lowercase().as_str() {
        "azure_entra" | "entra_id" | "azure_ad" => {
            let options = AzureEntraOptions {
                tenant_id: opt_setting(binding, "tenant_id")?.map(str::to_owned),
                client_id: opt_setting(binding, "client_id")?.map(str::to_owned),
                client_secret_env: opt_setting(binding, "client_secret_env")?.map(str::to_owned),
                token_env: opt_setting(binding, "token_env")?.map(str::to_owned),
                token_file: opt_setting(binding, "token_file")?.map(PathBuf::from),
            };
            Some(
                acquire_azure_entra_token(
                    "https://ossrdbms-aad.database.windows.net/.default",
                    &options,
                    policy,
                    cancel,
                )
                .await?,
            )
        }
        "aws_iam" | "rds_iam" => {
            let (host, port) = match &transport {
                Transport::Tcp { host, port } => (host.as_str(), *port),
                Transport::UnixSocket(_) => {
                    return Err(err(
                        "INVALID_BINDING",
                        "AWS RDS IAM authentication requires a TCP host",
                    ));
                }
            };
            let region = opt_setting(binding, "aws_region")?
                .map(str::to_owned)
                .or_else(|| std::env::var("AWS_REGION").ok().filter(|s| !s.is_empty()))
                .or_else(|| {
                    std::env::var("AWS_DEFAULT_REGION")
                        .ok()
                        .filter(|s| !s.is_empty())
                })
                .ok_or_else(|| {
                    err(
                        "INVALID_BINDING",
                        "AWS RDS IAM authentication requires aws_region or AWS_REGION",
                    )
                })?;
            Some(generate_aws_rds_iam_token(host, port, &user, &region)?)
        }
        "password" | "cert" | "trust" | "pgpass" => {
            if let Some(env_var) = opt_setting(binding, "password_env")? {
                Some(read_secret_env(env_var)?)
            } else if let Some(pass_file) = opt_setting(binding, "password_file")? {
                Some(read_secret_file(
                    Path::new(pass_file),
                    &policy.allowed_read_roots,
                    "PostgreSQL password file",
                )?)
            } else if let Some(pgpass) = opt_setting(binding, "pgpass_file")? {
                let host_key = match &transport {
                    Transport::Tcp { host, .. } => host.as_str(),
                    Transport::UnixSocket(_) => "localhost",
                };
                lookup_pgpass(
                    Some(Path::new(pgpass)),
                    policy,
                    host_key,
                    port,
                    &database,
                    &user,
                )?
            } else if let Some(svc_pw) = service_vals.get("password") {
                Some(svc_pw.clone())
            } else if let Ok(env_pw) = std::env::var("PGPASSWORD")
                && !env_pw.is_empty()
            {
                Some(env_pw)
            } else {
                let host_key = match &transport {
                    Transport::Tcp { host, .. } => host.as_str(),
                    Transport::UnixSocket(_) => "localhost",
                };
                lookup_pgpass(None, policy, host_key, port, &database, &user)?
            }
        }
        other => {
            return Err(err(
                "INVALID_BINDING",
                format!("unsupported PostgreSQL auth_mode {other:?}"),
            ));
        }
    };

    Ok(ResolvedConnection {
        #[cfg(target_os = "linux")]
        socket,
        transport,
        database,
        user,
        sslmode,
        sslrootcert,
        sslcert,
        sslkey,
        password,
    })
}

// ---------------------------------------------------------------------------
// Rustls TlsConnect adapter for tokio-postgres supporting verify-full,
// verify-ca, require, custom root CAs, and client TLS certificates.

#[derive(Debug)]
struct RequireAnyCertVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for RequireAnyCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct VerifyCaOnlyVerifier {
    inner: Arc<dyn ServerCertVerifier>,
}

impl ServerCertVerifier for VerifyCaOnlyVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(rustls::Error::InvalidCertificate(rustls::CertificateError::NotValidForName))
            | Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            Err(other) => Err(other),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn read_pem_bytes(path: &Path, roots: &[PathBuf], label: &str) -> Result<Vec<u8>> {
    let mut file = open_permitted(path, roots)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| err("SOURCE_ACCESS", format!("could not read {label}")))?;
    limit(bytes.len() <= 1_048_576, label)?;
    Ok(bytes)
}

fn build_tls_config(conn: &ResolvedConnection, policy: &Policy) -> Result<Arc<ClientConfig>> {
    // The ring provider is the one already compiled in for the cloud clients.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut roots = RootCertStore::empty();
    if let Some(ca_path) = &conn.sslrootcert {
        let pem = read_pem_bytes(
            ca_path,
            &policy.allowed_read_roots,
            "PostgreSQL sslrootcert",
        )?;
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| err("INVALID_BINDING", "invalid PEM certificate in sslrootcert"))?;
        if certs.is_empty() {
            return Err(err(
                "INVALID_BINDING",
                "sslrootcert contains no certificates",
            ));
        }
        roots.add_parsable_certificates(certs);
    } else if matches!(conn.sslmode, SslMode::VerifyFull | SslMode::VerifyCa) {
        let native = rustls_native_certs::load_native_certs();
        roots.add_parsable_certificates(native.certs);
    }

    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| {
            err(
                "SOURCE_ACCESS",
                "could not configure PostgreSQL TLS versions",
            )
        })?;

    let wants_auth = match conn.sslmode {
        SslMode::VerifyFull => builder.with_root_certificates(roots),
        SslMode::VerifyCa => {
            let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|_| {
                err(
                    "SOURCE_ACCESS",
                    "could not initialize PostgreSQL CA verifier",
                )
            })?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(VerifyCaOnlyVerifier { inner: webpki }))
        }
        SslMode::Require => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(RequireAnyCertVerifier { provider })),
        SslMode::Disable => unreachable!("TLS config not built for sslmode=disable"),
    };

    let config = if let (Some(cert_path), Some(key_path)) = (&conn.sslcert, &conn.sslkey) {
        let cert_pem = read_pem_bytes(cert_path, &policy.allowed_read_roots, "PostgreSQL sslcert")?;
        let key_pem = read_pem_bytes(key_path, &policy.allowed_read_roots, "PostgreSQL sslkey")?;
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| err("INVALID_BINDING", "invalid PEM certificate in sslcert"))?;
        let key = PrivateKeyDer::from_pem_slice(&key_pem)
            .map_err(|_| err("INVALID_BINDING", "invalid PEM private key in sslkey"))?;
        wants_auth.with_client_auth_cert(certs, key).map_err(|_| {
            err(
                "INVALID_BINDING",
                "invalid PostgreSQL client certificate or key",
            )
        })?
    } else {
        wants_auth.with_no_client_auth()
    };

    Ok(Arc::new(config))
}

struct PgRustlsConnect {
    config: Arc<ClientConfig>,
    server_name: ServerName<'static>,
}

struct PgRustlsStream<S>(RustlsStream<S>);

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for PgRustlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for PgRustlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for PgRustlsStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        let (_, conn) = self.0.get_ref();
        match conn.peer_certificates().and_then(|certs| certs.first()) {
            Some(cert) => {
                ChannelBinding::tls_server_end_point(Sha256::digest(cert.as_ref()).to_vec())
            }
            None => ChannelBinding::none(),
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> TlsConnect<S> for PgRustlsConnect {
    type Stream = PgRustlsStream<S>;
    type Error = io::Error;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let connector = TlsConnector::from(self.config);
            let tls_stream = connector.connect(self.server_name, stream).await?;
            Ok(PgRustlsStream(tls_stream))
        })
    }
}

async fn connect(binding: &Binding, policy: &Policy, cancel: &AtomicBool) -> Result<Client> {
    let conn = resolve_connection(binding, policy, cancel).await?;
    let timeout = policy.limits.connect_timeout();
    let stmt_ms = policy
        .limits
        .statement_timeout()
        .as_millis()
        .min(u64::MAX as u128);
    let mut cfg = Config::new();
    cfg.user(&conn.user)
        .dbname(&conn.database)
        .options(&format!(
            "-c statement_timeout={stmt_ms} -c search_path=pg_catalog -c DateStyle=ISO,YMD -c TimeZone=UTC"
        ));
    if let Some(password) = &conn.password {
        cfg.password(password);
    }

    match &conn.transport {
        Transport::UnixSocket(socket_path) => {
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                let _ = socket_path;
                let socket = conn.socket.as_ref().expect("a socket was opened for it");
                let path = format!("/proc/self/fd/{}", socket.as_raw_fd());
                let (client, connection) = tokio::time::timeout(timeout, async {
                    let stream = tokio::net::UnixStream::connect(path).await.map_err(|_| {
                        err(
                            "SOURCE_ACCESS",
                            "could not connect to the authorized PostgreSQL socket",
                        )
                    })?;
                    cfg.connect_raw(stream, NoTls).await.map_err(unavailable)
                })
                .await
                .map_err(|_| err("SOURCE_ACCESS", "PostgreSQL connection timed out"))??;
                tokio::spawn(connection);
                Ok(client)
            }
            #[cfg(all(unix, not(target_os = "linux")))]
            {
                let socket_path = std::path::absolute(socket_path).map_err(super::io_error)?;
                if !policy
                    .allowed_read_roots
                    .iter()
                    .any(|root| socket_path.starts_with(root))
                {
                    return Err(err(
                        "POLICY_DENIED",
                        "source lies outside allowed read roots",
                    ));
                }
                let (client, connection) = tokio::time::timeout(timeout, async {
                    let stream =
                        tokio::net::UnixStream::connect(socket_path)
                            .await
                            .map_err(|_| {
                                err(
                                    "SOURCE_ACCESS",
                                    "could not connect to the authorized PostgreSQL socket",
                                )
                            })?;
                    cfg.connect_raw(stream, NoTls).await.map_err(unavailable)
                })
                .await
                .map_err(|_| err("SOURCE_ACCESS", "PostgreSQL connection timed out"))??;
                tokio::spawn(connection);
                Ok(client)
            }
            #[cfg(not(unix))]
            {
                let _ = socket_path;
                Err(err(
                    "UNSUPPORTED_CAPABILITY",
                    "PostgreSQL Unix sockets are not available on this platform; use TCP with host and sslmode",
                ))
            }
        }
        Transport::Tcp { host, port } => match conn.sslmode {
            SslMode::Disable => {
                cfg.ssl_mode(tokio_postgres::config::SslMode::Disable);
                let (client, connection) = tokio::time::timeout(timeout, async {
                    let stream = tokio::net::TcpStream::connect((host.as_str(), *port))
                        .await
                        .map_err(|_| {
                            err(
                                "SOURCE_ACCESS",
                                "could not connect to the authorized PostgreSQL TCP host",
                            )
                        })?;
                    cfg.connect_raw(stream, NoTls).await.map_err(unavailable)
                })
                .await
                .map_err(|_| err("SOURCE_ACCESS", "PostgreSQL connection timed out"))??;
                tokio::spawn(connection);
                Ok(client)
            }
            SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => {
                cfg.ssl_mode(tokio_postgres::config::SslMode::Require);
                let server_name = ServerName::try_from(host.clone()).map_err(|_| {
                    err(
                        "INVALID_BINDING",
                        "PostgreSQL host is not a valid TLS server name",
                    )
                })?;
                let tls = PgRustlsConnect {
                    config: build_tls_config(&conn, policy)?,
                    server_name,
                };
                let (client, connection) = tokio::time::timeout(timeout, async {
                    let stream = tokio::net::TcpStream::connect((host.as_str(), *port))
                        .await
                        .map_err(|_| {
                            err(
                                "SOURCE_ACCESS",
                                "could not connect to the authorized PostgreSQL TCP host",
                            )
                        })?;
                    cfg.connect_raw(stream, tls).await.map_err(unavailable)
                })
                .await
                .map_err(|_| err("SOURCE_ACCESS", "PostgreSQL TLS connection timed out"))??;
                tokio::spawn(connection);
                Ok(client)
            }
        },
    }
}

struct Column<'a> {
    field: &'a str,
    declared: &'a Field,
    sql: String,
    text: bool,
}

struct Table<'a> {
    from_sql: String,
    columns: Vec<Column<'a>>,
    order: String,
}

async fn table<'a>(
    tx: &Transaction<'_>,
    source: &'a Source,
    binding: &Binding,
    formats: &Formats,
) -> Result<Table<'a>> {
    let schema = ident_setting(
        opt_setting(binding, "schema")?
            .map(str::to_owned)
            .or_else(|| Some("public".to_owned())),
        "schema",
    )?;
    let table = ident_setting(opt_setting(binding, "table")?.map(str::to_owned), "table")?;
    if source.projection.array.is_some() || source.projection.fields.values().any(|f| f.header) {
        return Err(err(
            "INVALID_PROJECTION",
            "a PostgreSQL projection declares no array or header fields",
        ));
    }
    let metadata = tx
        .query(
            "SELECT a.attname::text, a.atttypid, c.relkind::text
         FROM pg_catalog.pg_namespace n
         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
         WHERE n.nspname::text = $1 AND c.relname::text = $2
           AND c.relkind IN ('r', 'p', 'v', 'm')
           AND a.attnum > 0 AND NOT a.attisdropped",
            &[&schema, &table],
        )
        .await
        .map_err(unavailable)?;
    let mut relkind = String::new();
    let metadata = metadata
        .into_iter()
        .map(|row| {
            relkind = row.try_get::<_, String>(2).map_err(unavailable)?;
            Ok((
                row.try_get::<_, String>(0).map_err(unavailable)?,
                row.try_get::<_, u32>(1).map_err(unavailable)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    if metadata.is_empty() {
        return Err(err(
            "INVALID_BINDING",
            "PostgreSQL binding must name an ordinary table or view with columns",
        ));
    }
    let columns = source
        .projection
        .fields
        .iter()
        .map(|(field, declared)| {
            let name = declared.path.strip_prefix('/').unwrap_or(&declared.path);
            let pg_type = metadata.get(name).and_then(|oid| PgType::from_oid(*oid));
            let text = matches!(
                pg_type,
                Some(PgType::TEXT | PgType::VARCHAR | PgType::BPCHAR | PgType::NAME)
            );
            let compatible = match declared.data_type {
                Type::String => text,
                Type::Int64 => matches!(pg_type, Some(PgType::INT2 | PgType::INT4 | PgType::INT8)),
                Type::Decimal => matches!(
                    pg_type,
                    Some(PgType::NUMERIC | PgType::INT2 | PgType::INT4 | PgType::INT8)
                ),
                Type::Boolean => pg_type == Some(PgType::BOOL),
                Type::Date => pg_type == Some(PgType::DATE),
                Type::Timestamp => {
                    pg_type == Some(PgType::TIMESTAMPTZ)
                        || (pg_type == Some(PgType::TIMESTAMP) && formats.timezone(field).is_some())
                }
            };
            if !compatible {
                return Err(err(
                    "INVALID_PROJECTION",
                    format!(
                        "column for field {field} is missing or has an incompatible PostgreSQL type"
                    ),
                ));
            }
            Ok(Column {
                field,
                declared,
                sql: format!("src.{}", quote(name)),
                text,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let order = source
        .identity
        .iter()
        .map(|name| {
            let col = columns
                .iter()
                .find(|column| column.field == name)
                .ok_or_else(|| {
                    err(
                        "INVALID_PROJECTION",
                        "PostgreSQL requires projected identity columns",
                    )
                })?;
            let collation = if col.text {
                " COLLATE pg_catalog.\"C\""
            } else {
                ""
            };
            Ok(format!("{}{collation} NULLS FIRST", col.sql))
        })
        .collect::<Result<Vec<_>>>()?
        .join(", ");
    if order.is_empty() {
        return Err(err(
            "INVALID_PROJECTION",
            "PostgreSQL requires a source identity for stable ordering",
        ));
    }
    let qualified = format!("{}.{}", quote(&schema), quote(&table));
    let from_sql = if relkind == "r" {
        format!("ONLY {qualified}")
    } else {
        qualified
    };
    Ok(Table {
        from_sql,
        columns,
        order,
    })
}

pub(super) fn inspect(
    source: &Source,
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<()> {
    run(cancel, async {
        let mut client = connect(binding, policy, cancel).await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .start()
            .await
            .map_err(unavailable)?;
        let formats = Formats::from_binding(source, binding)?;
        let table = table(&tx, source, binding, &formats).await?;
        // A zero-row query checks SELECT privileges without fetching records.
        let columns = table
            .columns
            .iter()
            .map(|column| column.sql.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        tx.query(
            &format!("SELECT {columns} FROM {} AS src LIMIT 0", table.from_sql),
            &[],
        )
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)
    })
}

fn pg_stored(pg_type: Option<PgType>) -> Stored {
    match pg_type {
        Some(PgType::INT2 | PgType::INT4 | PgType::INT8 | PgType::NUMERIC) => Stored::Number,
        Some(PgType::BOOL) => Stored::Boolean,
        Some(PgType::DATE) => Stored::Date,
        Some(PgType::FLOAT4 | PgType::FLOAT8) => Stored::Real,
        Some(PgType::BYTEA) => Stored::Blob,
        Some(PgType::TEXT | PgType::VARCHAR | PgType::BPCHAR | PgType::NAME | PgType::UUID) => {
            Stored::Text
        }
        _ => Stored::Other,
    }
}

/// Inspect one PostgreSQL table/view, or every table and view in the declared schema
/// when `table` is omitted, for `iresiphi::inspect()`.
pub(super) fn inspect_contents(
    binding: &Binding,
    policy: &Policy,
    cancel: &AtomicBool,
) -> Result<Vec<InspectedPgTable>> {
    run(cancel, async {
        let mut client = connect(binding, policy, cancel).await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await
            .map_err(unavailable)?;
        let schema = ident_setting(
            opt_setting(binding, "schema")?
                .map(str::to_owned)
                .or_else(|| Some("public".to_owned())),
            "schema",
        )?;
        let relations: Vec<(String, String)> = match opt_setting(binding, "table")? {
            Some(table_name) => {
                let name = ident_setting(Some(table_name.to_owned()), "table")?;
                let found = tx
                    .query(
                        "SELECT c.relname::text, c.relkind::text
                         FROM pg_catalog.pg_namespace n
                         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
                         WHERE n.nspname::text = $1 AND c.relname::text = $2
                           AND c.relkind IN ('r', 'p', 'v', 'm')",
                        &[&schema, &name],
                    )
                    .await
                    .map_err(unavailable)?;
                if found.is_empty() {
                    return Err(err(
                        "INVALID_BINDING",
                        format!("PostgreSQL relation {schema}.{name} does not exist"),
                    ));
                }
                found
                    .into_iter()
                    .map(|r| {
                        Ok((
                            r.try_get::<_, String>(0).map_err(unavailable)?,
                            r.try_get::<_, String>(1).map_err(unavailable)?,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
            }
            None => {
                let found = tx
                    .query(
                        "SELECT c.relname::text, c.relkind::text
                         FROM pg_catalog.pg_namespace n
                         JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
                         WHERE n.nspname::text = $1 AND c.relkind IN ('r', 'p', 'v', 'm')
                         ORDER BY c.relname::text COLLATE pg_catalog.\"C\"",
                        &[&schema],
                    )
                    .await
                    .map_err(unavailable)?;
                found
                    .into_iter()
                    .map(|r| {
                        Ok((
                            r.try_get::<_, String>(0).map_err(unavailable)?,
                            r.try_get::<_, String>(1).map_err(unavailable)?,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
            }
        };

        let mut inspected = Vec::with_capacity(relations.len());
        let mut total_bytes = 0usize;
        for (rel_name, relkind) in relations {
            check_cancel(cancel)?;
            let attr_rows = tx
                .query(
                    "SELECT a.attname::text, a.atttypid
                     FROM pg_catalog.pg_namespace n
                     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid
                     JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
                     WHERE n.nspname::text = $1 AND c.relname::text = $2
                       AND a.attnum > 0 AND NOT a.attisdropped
                     ORDER BY a.attnum",
                    &[&schema, &rel_name],
                )
                .await
                .map_err(unavailable)?;
            let mut columns = Vec::with_capacity(attr_rows.len());
            for row in attr_rows {
                let col_name: String = row.try_get(0).map_err(unavailable)?;
                let oid: u32 = row.try_get(1).map_err(unavailable)?;
                columns.push((col_name, pg_stored(PgType::from_oid(oid))));
            }
            if columns.is_empty() {
                continue;
            }
            let selected = columns
                .iter()
                .map(|(col, _)| format!("src.{}::pg_catalog.text", quote(col)))
                .collect::<Vec<_>>()
                .join(", ");
            let from_sql = if relkind == "r" {
                format!("ONLY {}.{}", quote(&schema), quote(&rel_name))
            } else {
                format!("{}.{}", quote(&schema), quote(&rel_name))
            };
            let cap = policy
                .limits
                .lookup_rows
                .saturating_add(1)
                .min(i64::MAX as usize) as i64;
            let sql = format!("SELECT {selected} FROM {from_sql} AS src LIMIT $1");
            let records = tx
                .query_raw(sql.as_str(), [&cap as &(dyn ToSql + Sync)])
                .await
                .map_err(unavailable)?;
            pin_mut!(records);
            let mut rows = Vec::new();
            while let Some(record) = records.try_next().await.map_err(unavailable)? {
                check_cancel(cancel)?;
                limit(rows.len() < policy.limits.lookup_rows, "source row count")?;
                let mut cells = Vec::with_capacity(columns.len());
                for idx in 0..columns.len() {
                    let val: Option<String> = record.try_get(idx).map_err(unavailable)?;
                    if let Some(text) = &val {
                        limit(text.len() <= policy.limits.field_bytes, "field bytes")?;
                        total_bytes = total_bytes.saturating_add(text.len()).saturating_add(1);
                        limit(
                            total_bytes <= policy.limits.input_bytes,
                            "aggregate input bytes",
                        )?;
                    }
                    cells.push(val);
                }
                rows.push(cells);
            }
            inspected.push(InspectedPgTable {
                name: rel_name,
                columns,
                rows,
            });
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(inspected)
    })
}

/// Bind a [`SqlValue`] parameter for PostgreSQL parameterized queries.
enum PgParam {
    Int(i64),
    Text(String),
    Bool(bool),
}

impl PgParam {
    fn from_sql(value: &SqlValue) -> Self {
        match value {
            SqlValue::Integer(n) => Self::Int(*n),
            SqlValue::Text(s) => Self::Text(s.clone()),
            SqlValue::Boolean(b) => Self::Bool(*b),
            SqlValue::Date(d) => Self::Text(d.clone()),
        }
    }

    fn as_to_sql(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Int(n) => n,
            Self::Text(s) => s,
            Self::Bool(b) => b,
        }
    }
}

/// Rewrite `?` placeholders in a pushed SQL predicate to `$offset`, `$offset+1`, ...
fn bind_placeholders(sql: &str, start_index: usize) -> String {
    let mut out = String::with_capacity(sql.len() + 16);
    let mut index = start_index;
    let mut quote = None;
    for ch in sql.chars() {
        if quote == Some(ch) {
            quote = None;
            out.push(ch);
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
            out.push(ch);
        } else if ch == '?' && quote.is_none() {
            out.push('$');
            out.push_str(&index.to_string());
            index += 1;
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn read(
    source: &Source,
    binding: &Binding,
    reference: &SourceReference,
    policy: &Policy,
    used: &mut Used,
    cancel: &AtomicBool,
    pushed: Option<&Pushed>,
    rows: &mut ColumnCollector<'_>,
) -> Result<PgRead> {
    run(cancel, async {
        let mut client = connect(binding, policy, cancel).await?;
        let tx = client
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .await
            .map_err(unavailable)?;
        let formats = Formats::from_binding(source, binding)?;
        let table = table(&tx, source, binding, &formats).await?;

        let total_rows = if pushed.is_some() {
            let count_row = tx
                .query_one(
                    &format!("SELECT COUNT(*)::bigint FROM {} AS src", table.from_sql),
                    &[],
                )
                .await
                .map_err(unavailable)?;
            let count: i64 = count_row.try_get(0).map_err(unavailable)?;
            usize::try_from(count).unwrap_or(0)
        } else {
            0
        };

        let names = projected_names(source);
        let mut failures = ValueFailures::default();
        let mut digest = Sha256::new();
        let mut bytes = 0usize;
        {
            // Check the projected size on the server before returning any field of a row.
            let values = table
                .columns
                .iter()
                .map(|column| format!("{}::pg_catalog.text", column.sql))
                .collect::<Vec<_>>();
            let lengths = values
                .iter()
                .map(|value| {
                    format!(
                        "COALESCE(pg_catalog.octet_length(pg_catalog.convert_to({value}, 'UTF8')), 0)::bigint"
                    )
                })
                .collect::<Vec<_>>();
            let selected = values
                .iter()
                .map(|value| format!("CASE WHEN bounds.oversized THEN NULL ELSE {value} END"))
                .collect::<Vec<_>>()
                .join(", ");
            let total = lengths.join(" + ");
            let fields = lengths.join(", ");
            let where_clause = match pushed {
                Some(p) => format!(" WHERE {}", bind_placeholders(&p.sql, 4)),
                None => String::new(),
            };
            let query = format!(
                "SELECT bounds.oversized, {selected} FROM {} AS src
                 CROSS JOIN LATERAL (SELECT GREATEST({fields}) > $1 OR ({total}) > $3 AS oversized) bounds
                 {where_clause}
                 ORDER BY {} LIMIT $2",
                table.from_sql, table.order
            );
            let max_field = policy.limits.field_bytes.min(i64::MAX as usize) as i64;
            let max_row = policy
                .limits
                .file_bytes
                .min(policy.limits.input_bytes.saturating_sub(used.input))
                .min(policy.limits.batch_bytes)
                .min(i64::MAX as usize) as i64;
            let cap = policy
                .limits
                .lookup_rows
                .saturating_add(1)
                .min(i64::MAX as usize) as i64;
            let extra: Vec<PgParam> = pushed
                .map(|p| p.parameters.iter().map(PgParam::from_sql).collect())
                .unwrap_or_default();
            let mut params: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(3 + extra.len());
            params.push(&max_field);
            params.push(&cap);
            params.push(&max_row);
            for item in &extra {
                params.push(item.as_to_sql());
            }
            let records = tx
                .query_raw(query.as_str(), params)
                .await
                .map_err(unavailable)?;
            pin_mut!(records);
            let mut number = 0usize;
            while let Some(record) = records.try_next().await.map_err(unavailable)? {
                check_cancel(cancel)?;
                number += 1;
                limit(number <= policy.limits.lookup_rows, "source row count")?;
                let mut row = blank_row(&names, reference);
                row.reference.location = format!("record:{number}");
                let mut failure = None;
                let oversized: bool = record.try_get(0).map_err(unavailable)?;
                limit(!oversized, "PostgreSQL projected field or row bytes")?;
                for (index, column) in table.columns.iter().enumerate() {
                    let text: Option<&str> = record.try_get(index + 1).map_err(unavailable)?;
                    bytes = bytes
                        .saturating_add(text.map_or(0, str::len))
                        .saturating_add(1);
                    limit(bytes <= policy.limits.file_bytes, "PostgreSQL source bytes")?;
                    limit(
                        used.input.saturating_add(bytes) <= policy.limits.input_bytes,
                        "aggregate input bytes",
                    )?;
                    match value_from_text(
                        text,
                        column.field,
                        column.declared,
                        formats.of(column.field),
                    ) {
                        Ok(value) => {
                            row.fields.insert_borrowed(column.field, value);
                        }
                        Err(error) => {
                            failure.get_or_insert(error);
                        }
                    }
                    row.raw.insert_borrowed(column.field, text.into());
                }
                if let Some(error) = failure {
                    failures.record(error, &row.reference)?;
                } else {
                    let raw = serde_json::to_vec(&row.raw).map_err(super::io_error)?;
                    digest.update((raw.len() as u64).to_be_bytes());
                    digest.update(raw);
                    rows.push(row)?;
                }
            }
        }
        failures.finish(policy)?;
        tx.commit().await.map_err(unavailable)?;
        let fingerprint = crate::validation::hex(&digest.finalize());
        rows.set_fingerprint(&fingerprint);
        used.input += bytes;
        let scanned_count = rows.count();
        let placement = pushed.map(|p| {
            serde_json::json!({
                "operation": p.stage,
                "scan": ScanAt::Source,
                "total_rows": total_rows,
                "scanned_rows": scanned_count,
                "adapter": "postgres",
            })
        });
        Ok(PgRead {
            fingerprint,
            bytes_read: bytes,
            total_rows: if pushed.is_some() {
                total_rows
            } else {
                scanned_count
            },
            placement,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgpass_matches_exact_wildcard_and_escaped_fields() {
        let content = "\
# comment
db.example.com:5432:analytics:reader:p\\:ss\\\\word
*:5432:*:fallback:wildpass
";
        assert_eq!(
            parse_pgpass_match(content, "db.example.com", 5432, "analytics", "reader").as_deref(),
            Some("p:ss\\word")
        );
        assert_eq!(
            parse_pgpass_match(content, "other.host", 5432, "anydb", "fallback").as_deref(),
            Some("wildpass")
        );
        assert_eq!(
            parse_pgpass_match(content, "other.host", 5433, "anydb", "fallback"),
            None
        );
    }

    #[test]
    fn pg_service_parses_requested_section_only() {
        let content = "\
[prod]
host = prod.db.internal
port = 5432
dbname = ledger
user = readonly
sslmode = verify-full

[staging]
host = stage.db.internal
";
        let prod = parse_pg_service(content, "prod").unwrap();
        assert_eq!(
            prod.get("host").map(String::as_str),
            Some("prod.db.internal")
        );
        assert_eq!(prod.get("dbname").map(String::as_str), Some("ledger"));
        assert_eq!(prod.get("sslmode").map(String::as_str), Some("verify-full"));
        assert!(parse_pg_service(content, "missing").is_none());
    }

    #[test]
    fn placeholder_rewriting_respects_quotes() {
        assert_eq!(
            bind_placeholders(
                "(src.\"a?'\" = ? AND src.\"b\" = 'a?b' AND src.\"c\" < ?)",
                4
            ),
            "(src.\"a?'\" = $4 AND src.\"b\" = 'a?b' AND src.\"c\" < $5)"
        );
    }
}
