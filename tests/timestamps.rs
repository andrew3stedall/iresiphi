//! First-class timestamps, explicit time-zone conversions, date/timestamp part
//! extraction, truncation, arithmetic, validity/range joins, and adapter coverage.
use arrow_array::{RecordBatch, StringArray, TimestampMicrosecondArray};
use arrow_ipc::writer::FileWriter;
use arrow_schema::{DataType, Field as ArrowField, Schema, TimeUnit};
use iresiphi::{
    ExecutionContext, Recipe, RunStatus,
    eval::eval,
    model::{Adapter, Binding, Bindings, Expr, Limits, Policy, Result, Value},
    sink::{BundleFormat, read_bundle},
};
use parquet::arrow::ArrowWriter;
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    fs::File,
    sync::{Arc, atomic::AtomicBool},
};

fn lit(kind: &str, value: &str) -> Json {
    json!({"op":"literal","value":{"kind":kind,"value":value}})
}
fn ts(text: &str) -> Json {
    lit("timestamp", text)
}
fn day(text: &str) -> Json {
    lit("date", text)
}
fn whole(n: i64) -> Json {
    lit("int64", &n.to_string())
}
fn null_lit() -> Json {
    json!({"op":"literal","value":{"kind":"null"}})
}
fn col(path: &str, kind: &str) -> Json {
    json!({"path": path, "data_type": {"kind": kind}})
}
fn event_field(field: &str) -> Json {
    json!({"op": "field", "source": "events", "field": field})
}
fn events_recipe(name: &str, fields: Json, output: Json) -> Json {
    json!({
        "format_version": "0.1",
        "name": name,
        "sources": [{"id": "events", "identity": ["id"], "grain": ["id"], "projection": {"fields": fields}}],
        "outputs": [output],
    })
}
fn dummy_recipe() -> Recipe {
    serde_json::from_value(events_recipe(
        "ts_eval",
        json!({
            "id": col("id", "string"),
            "at": {"path": "at", "data_type": {"kind": "timestamp"}, "nullable": true},
            "day": {"path": "day", "data_type": {"kind": "date"}, "nullable": true},
        }),
        json!({"id": "out", "anchor": "events", "columns": [{"name": "id", "expr": event_field("id")}]}),
    ))
    .unwrap()
}

fn eval_json(expr: &Json) -> Result<Value> {
    let e: Expr = serde_json::from_value(expr.clone()).unwrap();
    eval(&e, &dummy_recipe(), &mut |_, _, _| panic!("no source"))
}

fn assert_eval_text(cases: &[(Json, &str)]) {
    for (expr, expected) in cases {
        assert_eq!(
            as_text(&eval_json(expr).unwrap()),
            Some(*expected),
            "{expr}"
        );
    }
}

fn assert_eval_err(cases: &[(Json, &str)]) {
    for (expr, code) in cases {
        assert_eq!(eval_json(expr).unwrap_err().code, *code, "{expr}");
    }
}

fn as_text(v: &Value) -> Option<&str> {
    match v {
        Value::Timestamp { value }
        | Value::Date { value }
        | Value::Int64 { value }
        | Value::String { value } => Some(value),
        Value::Boolean { value: true } => Some("true"),
        Value::Boolean { value: false } => Some("false"),
        Value::Null => None,
        other => panic!("unexpected value {other:?}"),
    }
}

fn policy_for(dir: &std::path::Path) -> Policy {
    Policy {
        allowed_read_roots: vec![dir.into()],
        allowed_output_roots: vec![dir.into()],
        limits: Limits::default(),
        diagnostic_values: true,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Default::default(),
        spill_directory: None,
        ..Policy::default()
    }
}

#[test]
fn canonical_timestamp_literals_preserve_equal_hash() {
    let make = |literal: &str| {
        Recipe::from_json(
            &events_recipe(
                "canonical_ts",
                json!({"id": col("id", "string"), "at": col("at", "timestamp")}),
                json!({"id": "out", "anchor": "events", "columns": [{
                    "name": "after",
                    "expr": {"op": "less", "left": ts(literal), "right": event_field("at")}
                }]}),
            )
            .to_string(),
        )
        .unwrap()
    };
    let a = make("2026-03-15T10:30:45.5Z");
    let b = make("2026-03-15T10:30:45.500000+00:00");
    let c = make("2026-03-15T15:30:45.500+05:00");
    assert_eq!(a.canonical_json().unwrap(), b.canonical_json().unwrap());
    assert_eq!(a.hash().unwrap(), c.hash().unwrap());

    // Naive timestamp literal is rejected.
    let err = Recipe::from_json(
        &events_recipe(
            "naive_ts",
            json!({"id": col("id", "string")}),
            json!({"id": "out", "anchor": "events", "columns": [{"name": "t", "expr": ts("2026-03-15T10:30:45")}]}),
        )
        .to_string(),
    )
    .unwrap_err();
    assert_eq!(err.code, "INVALID_TIMESTAMP");
}

#[test]
fn conversions_dst_boundaries_and_leap_days() {
    let leap = ts("2024-02-29T23:30:00Z");
    assert_eval_text(&[
        // Leap day UTC instant lands on March 1 in Sydney (+11:00) and Feb 29 in New York (-05:00).
        (
            json!({"op":"to_date","expr":leap,"timezone":"Australia/Sydney"}),
            "2024-03-01",
        ),
        (
            json!({"op":"to_date","expr":leap,"timezone":"America/New_York"}),
            "2024-02-29",
        ),
        (
            json!({"op":"to_date","expr":leap,"timezone":"+10:30"}),
            "2024-03-01",
        ),
        // DST spring-forward in America/New_York (2026-03-08): 00:00 EST = 05:00Z, next day 00:00 EDT = 04:00Z (23h day).
        (
            json!({"op":"to_timestamp","expr":day("2026-03-08"),"timezone":"America/New_York"}),
            "2026-03-08T05:00:00Z",
        ),
        (
            json!({"op":"to_timestamp","expr":day("2026-03-09"),"timezone":"America/New_York"}),
            "2026-03-09T04:00:00Z",
        ),
        (
            json!({
                "op": "seconds_between",
                "start": {"op":"to_timestamp","expr":day("2026-03-08"),"timezone":"America/New_York"},
                "end": {"op":"to_timestamp","expr":day("2026-03-09"),"timezone":"America/New_York"}
            }),
            "82800", // 23 * 3600
        ),
        // Truncate to hour during fall-back preserves exact offset (EDT -04:00 vs EST -05:00).
        (
            json!({"op":"truncate","expr":ts("2026-11-01T05:30:00Z"),"unit":"hour","timezone":"America/New_York"}),
            "2026-11-01T05:00:00Z",
        ),
        (
            json!({"op":"truncate","expr":ts("2026-11-01T06:30:00Z"),"unit":"hour","timezone":"America/New_York"}),
            "2026-11-01T06:00:00Z",
        ),
    ]);

    // Nulls propagate cleanly.
    for expr in [
        json!({"op":"to_date","expr":null_lit(),"timezone":"UTC"}),
        json!({"op":"to_timestamp","expr":null_lit(),"timezone":"UTC"}),
        json!({"op":"add_seconds","expr":ts("2026-01-01T00:00:00Z"),"seconds":null_lit()}),
    ] {
        assert_eq!(eval_json(&expr).unwrap(), Value::Null, "{expr}");
    }

    assert_eval_err(&[
        // Nonexistent local time during spring-forward gap fails.
        (
            json!({"op":"to_timestamp","expr":lit("string","2026-03-08T02:30:00"),"timezone":"America/New_York"}),
            "INVALID_TIMESTAMP",
        ),
        // Ambiguous local time during fall-back overlap (2026-11-01 01:30 America/New_York) fails.
        (
            json!({"op":"to_timestamp","expr":lit("string","2026-11-01T01:30:00"),"timezone":"America/New_York"}),
            "INVALID_TIMESTAMP",
        ),
        // Invalid timezone fails validation.
        (
            json!({"op":"to_date","expr":ts("2026-01-01T00:00:00Z"),"timezone":"Mars/Olympus"}),
            "INVALID_TIMEZONE",
        ),
        // Direct cast between date and timestamp without timezone is rejected.
        (
            json!({"op":"cast","expr":ts("2026-01-01T00:00:00Z"),"data_type":{"kind":"date"}}),
            "INVALID_CAST",
        ),
    ]);
}

#[test]
fn date_and_timestamp_parts_truncation_and_arithmetic() {
    let d = day("2024-02-29"); // Thursday (ISO weekday 4), week 9, Q1
    let instant = ts("2026-07-05T22:15:30.25Z"); // Sunday in UTC; Monday 08:15:30 in Australia/Sydney (+10:00)
    assert_eval_text(&[
        (json!({"op":"year","expr":d}), "2024"),
        (json!({"op":"quarter","expr":d}), "1"),
        (json!({"op":"month","expr":d}), "2"),
        (json!({"op":"week","expr":d}), "9"),
        (json!({"op":"day","expr":d}), "29"),
        (json!({"op":"day_of_week","expr":d}), "4"),
        (
            json!({"op":"truncate","expr":d,"unit":"year"}),
            "2024-01-01",
        ),
        (
            json!({"op":"truncate","expr":d,"unit":"quarter"}),
            "2024-01-01",
        ),
        (
            json!({"op":"truncate","expr":d,"unit":"month"}),
            "2024-02-01",
        ),
        (
            json!({"op":"truncate","expr":d,"unit":"week"}),
            "2024-02-26",
        ),
        (json!({"op":"truncate","expr":d,"unit":"day"}), "2024-02-29"),
        // Timestamp parts in UTC vs declared timezone.
        (json!({"op":"quarter","expr":instant}), "3"),
        (json!({"op":"hour","expr":instant}), "22"),
        (json!({"op":"day_of_week","expr":instant}), "7"),
        (
            json!({"op":"hour","expr":instant,"timezone":"Australia/Sydney"}),
            "8",
        ),
        (
            json!({"op":"day_of_week","expr":instant,"timezone":"Australia/Sydney"}),
            "1",
        ),
        (
            json!({"op":"day","expr":instant,"timezone":"Australia/Sydney"}),
            "6",
        ),
        (
            json!({"op":"truncate","expr":instant,"unit":"day"}),
            "2026-07-05T00:00:00Z",
        ),
        (
            json!({"op":"truncate","expr":instant,"unit":"minute"}),
            "2026-07-05T22:15:00Z",
        ),
        (
            json!({"op":"truncate","expr":instant,"unit":"second"}),
            "2026-07-05T22:15:30Z",
        ),
        // Arithmetic: add_seconds & seconds_between.
        (
            json!({"op":"add_seconds","expr":ts("2024-02-28T23:59:30Z"),"seconds":whole(60)}),
            "2024-02-29T00:00:30Z",
        ),
        (
            json!({"op":"seconds_between","start":ts("2026-01-01T00:01:00Z"),"end":ts("2026-01-01T00:00:15Z")}),
            "-45",
        ),
        // Timestamp-aware valid_on expression.
        (
            json!({"op":"valid_on","date":ts("2026-03-15T10:30:00.5Z"),"valid_from":ts("2026-03-15T10:30:00Z"),"valid_to":ts("2026-03-15T11:00:00Z")}),
            "true",
        ),
        (
            json!({"op":"valid_on","date":ts("2026-03-15T11:00:00Z"),"valid_from":ts("2026-03-15T10:30:00Z"),"valid_to":ts("2026-03-15T11:00:00Z")}),
            "false",
        ),
    ]);

    // Hour and sub-day truncate are rejected on calendar dates.
    assert_eval_err(&[
        (json!({"op":"hour","expr":d}), "TYPE_MISMATCH"),
        (
            json!({"op":"truncate","expr":d,"unit":"hour"}),
            "TYPE_MISMATCH",
        ),
    ]);
}

#[test]
fn adapters_validity_join_and_bundle_roundtrip() {
    let dir = tempfile::tempdir().unwrap();

    // Write events as Parquet with Timestamp(Microsecond, Some("UTC"))
    let pq_path = dir.path().join("events.parquet");
    let arrow_path = dir.path().join("events.arrow");
    let schema = Arc::new(Schema::new(vec![
        ArrowField::new("id", DataType::Utf8, false),
        ArrowField::new("sku", DataType::Utf8, false),
        ArrowField::new(
            "occurred_at",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            false,
        ),
    ]));
    // 2026-03-08T04:30:00Z (1772944200s) and 2026-03-08T06:30:00.500000Z (1772951400.5s)
    let t1 = chrono::DateTime::parse_from_rfc3339("2026-03-08T04:30:00Z")
        .unwrap()
        .timestamp_micros();
    let t2 = chrono::DateTime::parse_from_rfc3339("2026-03-08T06:30:00.500000Z")
        .unwrap()
        .timestamp_micros();
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec!["e1", "e2"])),
            Arc::new(StringArray::from(vec!["A", "A"])),
            Arc::new(TimestampMicrosecondArray::from(vec![t1, t2]).with_timezone("UTC")),
        ],
    )
    .unwrap();
    {
        let mut writer =
            ArrowWriter::try_new(File::create(&pq_path).unwrap(), schema.clone(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
    }
    {
        let mut writer = FileWriter::try_new(File::create(&arrow_path).unwrap(), &schema).unwrap();
        writer.write(&batch).unwrap();
        writer.finish().unwrap();
    }

    // Write rates as SQLite table with timestamp validity intervals (including fractional seconds & open end).
    let sqlite_path = dir.path().join("rates.sqlite");
    {
        let conn = rusqlite::Connection::open(&sqlite_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE rates (id TEXT, sku TEXT, valid_from TEXT, valid_to TEXT, price TEXT);
             INSERT INTO rates VALUES ('r1', 'A', '2026-03-08T00:00:00Z', '2026-03-08T06:00:00Z', '10.00');
             INSERT INTO rates VALUES ('r2', 'A', '2026-03-08T06:00:00Z', NULL, '12.50');",
        )
        .unwrap();
    }

    let recipe = Recipe::from_json(
        &json!({
            "format_version": "0.1",
            "name": "ts_join",
            "sources": [
                {
                    "id": "events",
                    "identity": ["id"],
                    "grain": ["id"],
                    "projection": {"fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}},
                        "occurred_at": {"path": "occurred_at", "data_type": {"kind": "timestamp"}}
                    }}
                },
                {
                    "id": "rates",
                    "identity": ["id"],
                    "grain": ["id"],
                    "projection": {"fields": {
                        "id": {"path": "id", "data_type": {"kind": "string"}},
                        "sku": {"path": "sku", "data_type": {"kind": "string"}},
                        "valid_from": {"path": "valid_from", "data_type": {"kind": "timestamp"}},
                        "valid_to": {"path": "valid_to", "data_type": {"kind": "timestamp"}, "nullable": true},
                        "price": {"path": "price", "data_type": {"kind": "decimal"}}
                    }}
                }
            ],
            "relationships": [{
                "id": "rate",
                "from": "events",
                "to": "rates",
                "from_keys": ["sku"],
                "to_keys": ["sku"],
                "cardinality": "many_to_one",
                "validity": {"date": "occurred_at", "valid_from": "valid_from", "valid_to": "valid_to"}
            }],
            "outputs": [{
                "id": "priced",
                "anchor": "events",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "events", "field": "id"}},
                    {"name": "occurred_at", "expr": {"op": "field", "source": "events", "field": "occurred_at"}},
                    {"name": "ny_date", "expr": {"op": "to_date", "expr": {"op": "field", "source": "events", "field": "occurred_at"}, "timezone": "America/New_York"}},
                    {"name": "price", "expr": {"op": "field", "source": "rates", "field": "price", "path": ["rate"]}}
                ]
            }]
        })
        .to_string(),
    )
    .unwrap();

    for (adapter, path) in [(Adapter::Parquet, &pq_path), (Adapter::Arrow, &arrow_path)] {
        let mut bindings = Bindings::new();
        bindings.insert(
            "events".into(),
            Binding {
                path: path.into(),
                adapter,
                settings: BTreeMap::new(),
            },
        );
        bindings.insert(
            "rates".into(),
            Binding {
                path: (&sqlite_path).into(),
                adapter: Adapter::Sqlite,
                settings: BTreeMap::from([("table".into(), json!("rates"))]),
            },
        );
        let mut expected = None;
        for (format, extension) in [
            (BundleFormat::Csv, "csv"),
            (BundleFormat::Parquet, "parquet"),
            (BundleFormat::Arrow, "arrow"),
        ] {
            let dest = dir.path().join(format!("bundle_{adapter}_{extension}"));
            let mut policy = policy_for(dir.path());
            policy.evidence = iresiphi::model::Evidence::FullCompact;
            let report = ExecutionContext::default().run_bundle_with_format(
                &recipe,
                &bindings,
                &policy,
                &dest,
                format,
                &AtomicBool::new(false),
            );
            assert_eq!(
                report.status,
                RunStatus::Succeeded,
                "{:?}",
                report.diagnostics
            );
            assert_eq!(report.manifest["delivery"]["encoding"], extension);
            let schema: Json =
                serde_json::from_slice(&std::fs::read(dest.join("schema.json")).unwrap()).unwrap();
            let layout = if format == BundleFormat::Csv {
                "csv"
            } else {
                "columnar"
            };
            let files = schema[layout]["files"].as_object().unwrap();
            assert!(
                files
                    .values()
                    .all(|file| file.as_str().unwrap().ends_with(extension))
            );
            let actual = read_bundle(&dest).unwrap();
            if let Some(expected) = &expected {
                assert_eq!(&actual, expected);
            } else {
                expected = Some(actual);
            }
        }
        let tables = expected.unwrap();
        let rows = &tables["priced"];
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0]["occurred_at"],
            Value::Timestamp {
                value: "2026-03-08T04:30:00Z".into()
            }
        );
        assert_eq!(
            rows[0]["ny_date"],
            Value::Date {
                value: "2026-03-07".into()
            }
        );
        assert_eq!(
            rows[0]["price"],
            Value::Decimal {
                value: "10.00".into()
            }
        );
        assert_eq!(
            rows[1]["occurred_at"],
            Value::Timestamp {
                value: "2026-03-08T06:30:00.5Z".into()
            }
        );
        assert_eq!(
            rows[1]["ny_date"],
            Value::Date {
                value: "2026-03-08".into()
            }
        );
        assert_eq!(
            rows[1]["price"],
            Value::Decimal {
                value: "12.50".into()
            }
        );
    }
}

#[test]
fn csv_json_ndjson_with_timezone_and_timestamp_format() {
    let dir = tempfile::tempdir().unwrap();
    let csv_path = dir.path().join("events.csv");
    std::fs::write(
        &csv_path,
        "id,at\n1,08/03/2026 01:30:00\n2,08/03/2026 03:30:00\n",
    )
    .unwrap();
    let ndjson_path = dir.path().join("events.ndjson");
    std::fs::write(
        &ndjson_path,
        "{\"id\":\"1\",\"at\":\"2026-03-08T06:30:00Z\"}\n{\"id\":\"2\",\"at\":\"2026-03-08T07:30:00+00:00\"}\n",
    )
    .unwrap();

    let recipe = Recipe::from_json(
        &events_recipe(
            "ts_formats",
            json!({"id": col("id", "string"), "at": col("at", "timestamp")}),
            json!({"id": "out", "anchor": "events", "columns": [
                {"name": "id", "expr": event_field("id")},
                {"name": "at", "expr": event_field("at")},
            ]}),
        )
        .to_string(),
    )
    .unwrap();

    // CSV with timestamp_format + timezone converts local NY times across DST spring-forward:
    // 01:30 EST (-05:00) -> 06:30Z, 03:30 EDT (-04:00) -> 07:30Z!
    let mut csv_bindings = Bindings::new();
    csv_bindings.insert(
        "events".into(),
        Binding {
            path: (&csv_path).into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::from([
                ("timestamp_format".into(), json!("DD/MM/YYYY HH:mm:ss")),
                ("timezone".into(), json!("America/New_York")),
            ]),
        },
    );
    let csv_report = ExecutionContext::default().run(
        &recipe,
        &csv_bindings,
        &policy_for(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(
        csv_report.status,
        RunStatus::Succeeded,
        "{:?}",
        csv_report.diagnostics
    );

    // NDJSON with explicit offsets produces the exact same UTC timestamps!
    let mut ndjson_bindings = Bindings::new();
    ndjson_bindings.insert(
        "events".into(),
        Binding {
            path: (&ndjson_path).into(),
            adapter: Adapter::Ndjson,
            settings: BTreeMap::new(),
        },
    );
    let ndjson_report = ExecutionContext::default().run(
        &recipe,
        &ndjson_bindings,
        &policy_for(dir.path()),
        &AtomicBool::new(false),
    );
    assert_eq!(
        ndjson_report.status,
        RunStatus::Succeeded,
        "{:?}",
        ndjson_report.diagnostics
    );
    assert_eq!(csv_report.tables["out"], ndjson_report.tables["out"]);
    assert_eq!(
        csv_report.tables["out"][0]["at"],
        Value::Timestamp {
            value: "2026-03-08T06:30:00Z".into()
        }
    );
    assert_eq!(
        csv_report.tables["out"][1]["at"],
        Value::Timestamp {
            value: "2026-03-08T07:30:00Z".into()
        }
    );
}

#[test]
fn a_filter_keeps_a_left_out_text_from_failing_as_a_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.csv");
    let run = |lines: &str, filter: Option<Json>| {
        std::fs::write(&path, format!("id,at,use\n{lines}")).unwrap();
        let mut latest = json!({"name":"latest","function":"max","expr":
            {"op":"to_timestamp","expr":event_field("at"),"timezone":"America/New_York"}});
        if let Some(filter) = filter {
            latest["filter"] = filter;
        }
        let recipe = events_recipe(
            "latest",
            json!({"id": col("id", "string"), "at": col("at", "string"), "use": col("use", "string")}),
            json!({"id": "out", "anchor": "events", "columns": [], "group_by": [], "aggregates": [latest]}),
        );
        let binding = Binding {
            path: (&path).into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        };
        ExecutionContext::default().run(
            &Recipe::from_json(&recipe.to_string()).unwrap(),
            &Bindings::from([("events".into(), binding)]),
            &policy_for(dir.path()),
            &AtomicBool::new(false),
        )
    };
    let good = "1,2026-03-07T12:00:00,y\n";
    let bad_text = "2,soon,n\n";
    // Clocks went from 02:00 to 03:00 that night.
    let in_the_gap = "3,2026-03-08T02:30:00,n\n";
    let used = json!({"op":"equal","left":event_field("use"),"right":lit("string", "y")});
    let report = run(&format!("{good}{bad_text}{in_the_gap}"), Some(used));
    assert_eq!(
        report.status,
        RunStatus::Succeeded,
        "{:?}",
        report.diagnostics
    );
    assert_eq!(
        as_text(&report.tables["out"][0]["latest"]),
        Some("2026-03-07T17:00:00Z")
    );

    for line in [bad_text, in_the_gap] {
        let report = run(&format!("{good}{line}"), None);
        assert_eq!(report.status, RunStatus::Failed);
        let error = &report.diagnostics[0];
        assert_eq!(error.code, "INVALID_TIMESTAMP");
        assert!(
            error.message.ends_with("(events record 3)"),
            "{}",
            error.message
        );
        assert_eq!(error.samples.len(), 1);
    }
}
