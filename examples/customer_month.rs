//! The customer/month example: sales aggregated onto an explicit customer ×
//! month population, regional targets broadcast as context, and the same
//! targets allocated by each customer's share.
//!
//! ```text
//! cargo run --example customer_month -- WORK_DIR [TRANSACTIONS_CSV | --binding FILE [RECIPE]]
//! ```
//!
//! WORK_DIR must not exist yet. The program writes the three CSV inputs there,
//! using TRANSACTIONS_CSV for transactions when supplied. With --binding it reads
//! transactions from FILE, can use a supplied RECIPE, and saves the read evidence to
//! `transaction-read.json` and the output rows to `customer-targets.json`.
//! By default it loads `examples/customer_month.iresiphi`, validates and runs it to memory, and
//! prints the rows, the totals and the conservation figures of each partition.
use iresiphi::{Binding, Bindings, ExecutionContext, Limits, Policy, Recipe, model::Value};
use std::{collections::BTreeMap, path::Path, sync::atomic::AtomicBool};

/// The allocator of the Python and Node packages. A program chooses its own.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const RECIPE: &str = include_str!("customer_month.iresiphi");
const INPUTS: [(&str, &str); 3] = [
    (
        "customers",
        "CustNo,SalesArea,Share\nA,North,1\nB,North,3\nC,South,1\n",
    ),
    (
        "transactions",
        "receipt_id,buyer_ref,booked_at,gross\nt1,A,2026-01-05,60\nt2,A,2026-01-20,40\nt3,B,2026-01-11,200\nt4,C,2026-01-17,50\nt5,B,2026-02-08,120\n",
    ),
    (
        "targets",
        "Territory,Period,Goal\nNorth,2026-01,900\nSouth,2026-01,300\nNorth,2026-02,800\nSouth,2026-02,400\n",
    ),
];

fn text(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::String { value }
        | Value::Decimal { value }
        | Value::Int64 { value }
        | Value::Date { value }
        | Value::Timestamp { value } => value.to_string(),
        Value::Boolean { value } => value.to_string(),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let work = args
        .next()
        .ok_or("usage: customer_month WORK_DIR [TRANSACTIONS_CSV | --binding FILE [RECIPE]]")?;
    let transactions = args.next();
    let binding: Option<Binding> = if transactions.as_deref() == Some("--binding".as_ref()) {
        let path = args.next().ok_or("--binding requires a JSON file")?;
        Some(serde_json::from_slice(&std::fs::read(path)?)?)
    } else {
        None
    };
    let recipe_file = if binding.is_some() { args.next() } else { None };
    if args.next().is_some() {
        return Err(
            "usage: customer_month WORK_DIR [TRANSACTIONS_CSV | --binding FILE [RECIPE]]".into(),
        );
    }
    let work = Path::new(&work);
    std::fs::create_dir(work)?;
    let work = work.canonicalize()?;
    let mut bindings = Bindings::new();
    for (id, content) in INPUTS {
        if let ("transactions", Some(binding)) = (id, &binding) {
            bindings.insert(id.into(), binding.clone());
            continue;
        }
        let path = work.join(format!("{id}.csv"));
        if let ("transactions", Some(source)) = (id, &transactions) {
            std::fs::copy(source, &path)?;
        } else {
            std::fs::write(&path, content)?;
        }
        bindings.insert(
            id.into(),
            Binding {
                path: path.into(),
                adapter: iresiphi::model::Adapter::Csv,
                settings: BTreeMap::new(),
            },
        );
    }
    let mut allowed_read_roots = vec![work.clone()];
    if let Some(binding) = &binding {
        let path = std::fs::canonicalize(binding.path.first())?;
        allowed_read_roots.push(
            path.parent()
                .ok_or("binding path has no parent")?
                .to_owned(),
        );
    }
    let policy = Policy {
        allowed_read_roots,
        allowed_output_roots: vec![work.clone()],
        limits: Limits::default(),
        diagnostic_values: false,
        placement: Default::default(),
        transfers: Default::default(),
        evidence: Default::default(),
        spill_directory: None,
        ..Policy::default()
    };
    let alternate = recipe_file.map(std::fs::read_to_string).transpose()?;
    let recipe = Recipe::from_json(alternate.as_deref().unwrap_or(RECIPE))?;
    let report = iresiphi::validate(&recipe);
    println!("validate: valid={} hash={}", report.valid, recipe.hash()?);
    let run = ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    println!("run: {}", run.status);
    if run.status == iresiphi::RunStatus::Failed {
        return Err(format!("customer/month run failed: {:?}", run.diagnostics).into());
    }
    if binding.is_some() {
        let evidence = serde_json::to_vec_pretty(&run.manifest["sources"]["transactions"])?;
        std::fs::write(work.join("transaction-read.json"), evidence)?;
        let rows = serde_json::to_vec_pretty(run.table("customer_targets")?)?;
        std::fs::write(work.join("customer-targets.json"), rows)?;
    }
    let mut rows = run
        .tables
        .get("customer_targets")
        .ok_or_else(|| format!("customer/month run ended with {}", run.status))?
        .clone();
    rows.sort_by_key(|r| (text(&r["month"]), text(&r["CustNo"])));
    println!("CustNo month    sales  transactions target_context allocated_target");
    for row in &rows {
        println!(
            "{:<6} {} {:>7} {:>13} {:>14} {:>16}",
            text(&row["CustNo"]),
            text(&row["month"]),
            text(&row["sales"]),
            text(&row["transactions"]),
            text(&row["target_context"]),
            text(&row["allocated_target"]),
        );
    }
    let totals = &run.manifest["totals"]["by_output"]["customer_targets"];
    println!("total sales: {}", totals["columns"]["sales"]["population"]);
    println!(
        "allocated_target: assigned {} of source total {}, residual {}",
        totals["columns"]["allocated_target"]["allocation"]["assigned_total"],
        totals["columns"]["allocated_target"]["allocation"]["source_total"],
        totals["columns"]["allocated_target"]["allocation"]["residual_total"],
    );
    println!(
        "excluded from totals: {}",
        totals["excluded"]
            .as_object()
            .map(|e| e.keys().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    );
    for partition in &run.allocation_evidence {
        println!(
            "partition {}/{}: quantity {} over {} recipients (weight sum {}), assigned {}, residual {}",
            partition["partition"]["Territory"].as_str().unwrap_or("?"),
            partition["partition"]["Period"].as_str().unwrap_or("?"),
            partition["quantity"],
            partition["recipient_count"],
            partition["weight_sum"],
            partition["assigned_sum"],
            partition["residual"],
        );
    }
    Ok(())
}
