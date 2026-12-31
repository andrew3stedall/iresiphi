# Use the Rust crate

The `iresiphi` crate holds the core validator, planner, adapters and execution engine shared by Python and Node.js. It is not published to crates.io in 0.1.1; use it from a local checkout or git dependency.

## Requirements

- Rust 1.94.0 (pinned in `rust-toolchain.toml`)
- A C compiler (used to build bundled native dependencies such as SQLite)
- Linux x86_64 is the tested platform; Windows x86_64 ([windows.md](windows.md)), Linux ARM64, and macOS Apple Silicon source builds are experimental pending native qualification

## Add the dependency

In your `Cargo.toml`, point at a local checkout:

```toml
[dependencies]
iresiphi = { path = "/path/to/iresiphi" }
```

To enable the optional Snowflake table adapter ([snowflake.md](snowflake.md)), turn on the `snowflake` feature:

```toml
[dependencies]
iresiphi = { path = "/path/to/iresiphi", features = ["snowflake"] }
```

The `pdf` feature reads the words, lines and blocks of PDF files ([pdf.md](pdf.md)). Both can be on at once.

The library crate does not install a global allocator so your binary keeps control of its own. For large runs that allocate many small values across threads, the repository examples and Python/Node bindings use `mimalloc`.

## Load, validate and run a recipe

Recipes are typically authored in [Python](authoring.md) or [TypeScript](node.md), saved as `.iresiphi` JSON files, and loaded in Rust with `Recipe::from_json`. You can also build `iresiphi::model::Recipe` structs directly in Rust.

Binding paths, policy roots and the bundle directory must be absolute. A relative path fails with `POLICY_DENIED`, so call `std::path::absolute` or `canonicalize` on paths that come from a command line.

```rust
use iresiphi::{
    Binding, Bindings, ExecutionContext, Policy, Recipe, RunStatus,
    model::Adapter,
    validation::{DataChecks, explain_bound, validate, validate_bound},
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::atomic::AtomicBool,
};

fn run_saved_recipe(recipe_path: &Path, data_dir: &Path, bundle_dir: &Path)
    -> Result<(), Box<dyn std::error::Error>>
{
    let recipe = Recipe::from_json(&std::fs::read_to_string(recipe_path)?)?;
    let static_report = validate(&recipe);
    if !static_report.valid {
        return Err(format!("invalid recipe: {:?}", static_report.checks).into());
    }

    let mut bindings = Bindings::new();
    bindings.insert(
        "lines".into(),
        Binding {
            path: data_dir.join("lines.csv").into(),
            adapter: Adapter::Csv,
            settings: BTreeMap::new(),
        },
    );

    let policy = Policy {
        allowed_read_roots: vec![data_dir.to_path_buf()],
        allowed_output_roots: vec![bundle_dir.parent().unwrap_or(data_dir).to_path_buf()],
        ..Policy::default()
    };

    let bound = validate_bound(&recipe, &bindings, &policy, DataChecks::None);
    if !bound.valid {
        return Err(format!("bound validation failed: {:?}", bound.checks).into());
    }
    let _plan = explain_bound(&recipe, &bindings, &policy);

    let cancel = AtomicBool::new(false);
    let context = ExecutionContext::default();

    // Run to an atomic bundle directory (does not retain output rows in memory):
    let report = context.run_bundle(&recipe, &bindings, &policy, bundle_dir, &cancel);
    if matches!(report.status, RunStatus::Failed | RunStatus::Cancelled) {
        return Err(format!("{}: {:?}", report.status, report.diagnostics).into());
    }

    println!("run {} status {} hash {}", report.run_id, report.status, recipe.hash()?);
    Ok(())
}
```

### In-memory runs, pipelines and bundle reading

- **In-memory run.** Call `context.run(&recipe, &bindings, &policy, &cancel)` to keep output tables and evidence on the returned `RunReport` (`report.tables`, `report.evidence`).
- **JSON in memory.** `iresiphi::model::Document::new(bytes).into()` is the `path` of a JSON binding that reads those bytes instead of a file. A `Vec<SourceFile>` mixes documents and paths, with `try_into`. Documents need no read root.
- **Bundle formats.** Call `context.run_bundle_with_format(&recipe, &bindings, &policy, bundle_dir, format, &cancel)` (with `iresiphi::sink::BundleFormat::Csv`, `Parquet`, or `Arrow`) to write a columnar bundle instead of the default CSV bundle.
- **Deferred pipeline.** `iresiphi::Pipeline::new(recipe, bindings, policy)` stores the inputs without opening files until you call `.explain()`, `.collect(&context, &cancel)`, `.run_bundle(&context, destination, &cancel)`, or `.run_bundle_with_format(&context, destination, format, &cancel)`.
- **Inspect an unknown file.** Call `iresiphi::inspect(&binding, &keys, &policy)` to see tables, column types, formats and key uniqueness before writing a recipe.
- **Draw a recipe.** `iresiphi::draw(&recipe, Some(&bindings), Some(counts))` returns a self-contained HTML diagram of the recipe. Pass `None` for the bindings or counts you do not have.
- **Read a bundle.** `iresiphi::sink::read_bundle(bundle_dir)` loads all bundle tables into memory; `iresiphi::sink::visit_bundle_rows` streams one row at a time with the same schema and escaping checks.
- **Clean up abandoned staging.** `iresiphi::sink::cleanup_staging(output_root, &policy)` removes unlocked staging directories left after a crash.

## Runnable examples

From the repository root, run the checked-in examples:

```sh
# 1. Customer/month population and target allocation
cargo run --example customer_month -- /tmp/iresiphi-customer-month

# 2. Two-supplier invoice review: save, validate, explain, run and rebind
python3 scripts/generate_fixture.py /tmp/iresiphi-demo
cargo run --example run -- \
  /tmp/iresiphi-demo/recipe.iresiphi \
  /tmp/iresiphi-demo/bindings.json \
  /tmp/iresiphi-demo/policy.json \
  /tmp/iresiphi-demo/walkthrough-rs

# 3. Render an HTML diagram of a saved recipe
cargo run --example draw -- examples/customer_month.iresiphi > /tmp/recipe.html
```

Run `cargo doc --no-deps --open` to browse generated API documentation for every public type and module, and read the [code map](code-map.md) before modifying the crate.
