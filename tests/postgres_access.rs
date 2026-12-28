//! What a PostgreSQL binding may reach is settled before a secret is read or a request is sent.
//! Each case runs in a process of its own, because the environment is part of it.
#![cfg(unix)]
use iresiphi::{CancellationToken, ExecutionContext, Recipe, access::resolve};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const CASE: &str = "IRESIPHI_TEST_CASE";

fn recipe() -> Recipe {
    let document = json!({
        "format_version": "0.1", "name": "access",
        "sources": [{"id": "lines", "identity": ["id"], "grain": ["id"], "projection":
            {"fields": {"id": {"path": "id", "data_type": {"kind": "string"}}}}}],
        "outputs": [{"id": "out", "anchor": "lines", "columns":
            [{"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}}]}],
    });
    Recipe::from_json(&document.to_string()).unwrap()
}

/// Not a test by itself: the run of one case, which prints the first error.
#[test]
fn child() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let case: Value = serde_json::from_str(&case).unwrap();
    let bindings = json!({"lines": case["binding"]});
    let policy = Some(case["policy"].clone()).filter(|policy| !policy.is_null());
    let access = resolve(bindings, policy, None).unwrap();
    let (context, cancel) = (ExecutionContext::default(), CancellationToken::new());
    let report = context.run(&recipe(), &access.bindings, &access.policy, &cancel);
    let error = &report.diagnostics[0];
    println!("said {}: {}", error.code, error.message);
}

/// The first error of a run with this binding, policy and environment and no other.
fn run(path: &str, settings: Value, policy: Value, environment: &[(&str, &str)]) -> String {
    let mut all = json!({"database": "d", "user": "u", "table": "t"});
    let given = settings.as_object().unwrap().clone();
    all.as_object_mut().unwrap().extend(given);
    let binding = json!({"path": path, "adapter": "postgres", "settings": all});
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--nocapture"])
        .env_clear()
        .env(
            CASE,
            json!({"binding": binding, "policy": policy}).to_string(),
        )
        .envs(environment.iter().copied())
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(!text.contains("private-marker"), "{text}");
    let said = text
        .lines()
        .find_map(|line| Some(line.split_once("said ")?.1));
    said.unwrap_or_else(|| panic!("{text}{}", String::from_utf8_lossy(&output.stderr)))
        .to_owned()
}

/// A token service that sends every request on to itself, and how many it got.
fn service() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let (count, place) = (Arc::new(AtomicUsize::new(0)), url.clone());
    let seen = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            let _ = stream.read(&mut [0; 4096]);
            let _ = write!(
                stream,
                "HTTP/1.1 307 Moved\r\nLocation: {place}\r\nContent-Length: 0\r\n\r\n"
            );
        }
    });
    (url, count)
}

#[test]
fn endpoints_are_not_settings_of_a_binding() {
    let (url, count) = service();
    for key in ["authority_host", "imds_endpoint"] {
        for value in ["", "https://login.example", &url] {
            let settings = json!({"auth_mode": "azure_entra", "tenant_id": "tenant",
                "client_id": "client", "client_secret_env": "OTHER", key: value});
            for target in ["postgres://db.example/d", "/not-allowed"] {
                let policy = json!({"allowed_database_targets": ["db.example"]});
                let other = [("OTHER", "private-marker")];
                let said = run(target, settings.clone(), policy, &other);
                assert!(said.starts_with("INVALID_BINDING"), "{said}");
            }
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn no_token_is_asked_for_a_target_that_is_not_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let service_file = dir.path().join("services");
    fs::write(
        &service_file,
        "[far]\nhost=/not-allowed\n[db]\nhost=db.example\n",
    )
    .unwrap();
    let roots = json!({"allowed_read_roots": [dir.path()], "allowed_output_roots": []});
    let (url, count) = service();
    let environment = [
        ("IDENTITY_ENDPOINT", url.as_str()),
        ("IDENTITY_HEADER", "private-marker"),
    ];
    let entra = json!({"auth_mode": "azure_entra"});
    for target in ["postgres://db.example/d", "/not-allowed"] {
        let said = run(target, entra.clone(), roots.clone(), &environment);
        assert!(said.starts_with("POLICY_DENIED"), "{target}: {said}");
    }
    for service in ["far", "db"] {
        let settings =
            json!({"auth_mode": "azure_entra", "service": service, "service_file": service_file});
        let said = run("", settings, roots.clone(), &environment);
        assert!(said.starts_with("POLICY_DENIED"), "{service}: {said}");
    }
    // Nor is a secret looked up, which would be another error.
    let settings = json!({"password_env": "NOT_SET"});
    let said = run("postgres://db.example/d", settings, roots, &environment);
    assert!(said.starts_with("POLICY_DENIED"), "{said}");
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_token_request_is_not_sent_on() {
    let (url, count) = service();
    let policy = json!({"allowed_database_targets": ["db.example"]});
    let environment = [
        ("IDENTITY_ENDPOINT", url.as_str()),
        ("IDENTITY_HEADER", "private-marker"),
        // The identity service of the machine is reached without a proxy.
        ("http_proxy", "http://127.0.0.1:9"),
    ];
    let entra = json!({"auth_mode": "azure_entra"});
    let said = run("postgres://db.example/d", entra, policy, &environment);
    assert!(said.contains("HTTP 307"), "{said}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn the_identity_service_of_a_host_is_asked_however_it_is_given() {
    let (url, count) = service();
    let policy = json!({"allowed_database_targets": ["db.example"]});
    let ask = |settings: Value, environment: &[(&str, &str)]| {
        let mut all = json!({"auth_mode": "azure_entra"});
        let given = settings.as_object().unwrap().clone();
        all.as_object_mut().unwrap().extend(given);
        run("postgres://db.example/d", all, policy.clone(), environment)
    };
    let (none, header) = (json!({}), ("IDENTITY_HEADER", "private-marker"));
    let by_name = url.replace("127.0.0.1", "localhost");
    let said = ask(none.clone(), &[("IDENTITY_ENDPOINT", &by_name), header]);
    assert!(
        said.contains("Azure Managed Identity returned HTTP 307"),
        "{said}"
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // Without a header the endpoint is of another kind, and the next service is asked.
    let environment = [
        ("IDENTITY_ENDPOINT", by_name.as_str()),
        ("AZURE_IMDS_ENDPOINT", &url),
    ];
    let said = ask(none.clone(), &environment);
    assert!(said.contains("Azure IMDS returned HTTP 307"), "{said}");
    // An address of the link is one of the machine, whether or not something answers there.
    let limits = [("IDENTITY_ENDPOINT", "http://169.254.0.1:9/token"), header];
    let mut quick = policy.clone();
    quick["limits"] = json!({"connect_timeout_secs": 1});
    let entra = json!({"auth_mode": "azure_entra"});
    let said = run("postgres://db.example/d", entra, quick, &limits);
    assert!(said.starts_with("SOURCE_ACCESS"), "{said}");
    // What is not used is not looked at.
    let unused = [
        ("TOKEN", "private-marker"),
        ("IDENTITY_ENDPOINT", "not an address"),
        ("AZURE_AUTHORITY_HOST", "not an address"),
        ("AZURE_TENANT_ID", ".."),
    ];
    let said = ask(json!({"token_env": "TOKEN"}), &unused);
    assert!(said.starts_with("SOURCE_ACCESS"), "{said}");
}

#[test]
fn a_federated_token_may_be_a_link_to_a_file_below_a_root() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().canonicalize().unwrap();
    let (mount, other) = (dir.join("mount"), dir.join("other"));
    for folder in [&mount.join("..2026"), &other] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("token"), "private-marker").unwrap();
    }
    // As Kubernetes lays out a volume, so that it can replace all files of it at once.
    std::os::unix::fs::symlink("..2026", mount.join("..data")).unwrap();
    std::os::unix::fs::symlink("..data/token", mount.join("token")).unwrap();
    std::os::unix::fs::symlink(other.join("token"), mount.join("far")).unwrap();
    let ask = |file: &Path, root: &Path| {
        let policy = json!({"allowed_read_roots": [root], "allowed_output_roots": [],
            "allowed_database_targets": ["db.example"]});
        let environment = [
            ("AZURE_TENANT_ID", "tenant"),
            ("AZURE_CLIENT_ID", "client"),
            // Nothing listens there, so nothing is sent.
            ("AZURE_AUTHORITY_HOST", "https://127.0.0.1:9"),
            ("AZURE_FEDERATED_TOKEN_FILE", file.to_str().unwrap()),
        ];
        let entra = json!({"auth_mode": "azure_entra"});
        run("postgres://db.example/d", entra, policy, &environment)
    };
    let said = ask(&mount.join("token"), &mount);
    assert!(
        said.contains("workload identity token request failed"),
        "{said}"
    );
    for (file, root) in [("far", &mount), ("token", &other)] {
        let said = ask(&mount.join(file), root);
        assert!(said.starts_with("POLICY_DENIED"), "{file}: {said}");
    }
    let said = ask(&mount.join("missing"), &mount);
    assert!(said.starts_with("SOURCE_ACCESS"), "{said}");
}

#[test]
fn an_endpoint_that_is_not_one_is_refused() {
    let policy = json!({"allowed_database_targets": ["db.example"]});
    for (name, value) in [
        ("AZURE_AUTHORITY_HOST", "http://login.example"),
        ("AZURE_AUTHORITY_HOST", "http://127.0.0.1"),
        (
            "AZURE_AUTHORITY_HOST",
            "https://login.example/private-marker",
        ),
        (
            "AZURE_AUTHORITY_HOST",
            "https://private-marker@login.example",
        ),
        (
            "AZURE_AUTHORITY_HOST",
            "https://login.example?private-marker",
        ),
        (
            "AZURE_AUTHORITY_HOST",
            "https://login.example#private-marker",
        ),
        ("AZURE_AUTHORITY_HOST", "private-marker"),
        ("AZURE_IMDS_ENDPOINT", "http://identity.example"),
        ("AZURE_IMDS_ENDPOINT", "http://169.253.169.254"),
        ("AZURE_IMDS_ENDPOINT", "http://localhost.example"),
        ("IDENTITY_ENDPOINT", "http://identity.example/token"),
        ("AZURE_TENANT_ID", "tenant/../private-marker"),
        ("AZURE_TENANT_ID", ".."),
    ] {
        let entra = json!({"auth_mode": "azure_entra"});
        // Each way to get a token is tried when what the one before needs is not there.
        let mut environment = vec![(name, value)];
        match name {
            "IDENTITY_ENDPOINT" => environment.push(("IDENTITY_HEADER", "private-marker")),
            "AZURE_IMDS_ENDPOINT" => (),
            _ => environment.extend([
                ("AZURE_CLIENT_ID", "client"),
                ("AZURE_CLIENT_SECRET", "private-marker"),
            ]),
        }
        if name == "AZURE_AUTHORITY_HOST" {
            environment.push(("AZURE_TENANT_ID", "tenant"));
        }
        let said = run(
            "postgres://db.example/d",
            entra,
            policy.clone(),
            &environment,
        );
        assert!(
            said.starts_with("INVALID_BINDING"),
            "{name} {value}: {said}"
        );
    }
}

/// What a run says that got as far as the socket or server, which is not there.
fn past_the_files(said: &str) -> bool {
    said.starts_with("SOURCE_ACCESS") && !said.contains("file")
}

#[test]
fn read_roots_apply_to_files_that_the_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let (inside, outside) = (dir.path().join("in"), dir.path().join("out"));
    for folder in [&inside, &outside] {
        fs::create_dir(folder).unwrap();
        fs::write(
            folder.join("services"),
            "[db]\nhost=127.0.0.1\nport=9\nsslmode=disable\n",
        )
        .unwrap();
        fs::write(folder.join(".pgpass"), "*:*:*:*:private-marker\n").unwrap();
    }
    std::os::unix::fs::symlink(outside.join("services"), inside.join("link")).unwrap();
    let targets = ["127.0.0.1:9"];
    let policy = json!({"allowed_read_roots": [inside], "allowed_output_roots": [], "allowed_database_targets": targets});
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    let service = |file: &Path, policy: &Value| {
        let environment = [("PGSERVICEFILE", text(file))];
        let environment = environment
            .each_ref()
            .map(|(name, value)| (*name, value.as_str()));
        run("", json!({"service": "db"}), policy.clone(), &environment)
    };
    let said = service(&inside.join("services"), &policy);
    assert!(past_the_files(&said), "{said}");
    for file in [outside.join("services"), inside.join("link")] {
        let said = service(&file, &policy);
        assert!(!past_the_files(&said), "{file:?}: {said}");
    }
    for denied in [
        json!({"allowed_read_roots": [], "allowed_output_roots": [], "allowed_database_targets": targets}),
        json!({"allowed_database_targets": targets}),
    ] {
        let said = service(&inside.join("services"), &denied);
        assert!(said.starts_with("POLICY_DENIED"), "{denied}: {said}");
    }

    let plain = json!({"sslmode": "disable"});
    let password = |name: &str, value: &Path| {
        let value = text(value);
        let environment = [(name, value.as_str())];
        run(
            "postgres://127.0.0.1:9/d",
            plain.clone(),
            policy.clone(),
            &environment,
        )
    };
    // A file that is asked for has to be allowed. The one at home is only used when it is.
    let said = password("PGPASSFILE", &outside.join(".pgpass"));
    assert!(said.starts_with("POLICY_DENIED"), "{said}");
    for (name, value) in [
        ("PGPASSFILE", inside.join(".pgpass")),
        ("HOME", inside.clone()),
        ("HOME", outside.clone()),
        ("HOME", dir.path().to_owned()),
    ] {
        let said = password(name, &value);
        assert!(past_the_files(&said), "{name} {value:?}: {said}");
    }
}
