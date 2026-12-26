//! Measure one inspection of a file without a recipe, for `scripts/bench/readers.py`.
//!
//! ```text
//! cargo run --release --example inspect -- BINDING POLICY [KEY_COLUMN ...]
//! ```
//!
//! Prints one JSON object: the wall time of the inspection, the process high-water mark after
//! it, and what was found or the error.
use iresiphi::{Binding, Policy};
use serde_json::json;
use std::time::Instant;

/// The allocator of the Python and Node packages. A program chooses its own.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        return Err("usage: inspect BINDING POLICY [KEY_COLUMN ...]".into());
    }
    let binding: Binding = serde_json::from_str(&std::fs::read_to_string(&args[1])?)?;
    let policy: Policy = serde_json::from_str(&std::fs::read_to_string(&args[2])?)?;
    let running = Instant::now();
    let found = iresiphi::inspect(&binding, &args[3..], &policy);
    let wall_us = running.elapsed().as_micros() as u64;
    let status = std::fs::read_to_string("/proc/self/status")?;
    let peak = status.lines().find_map(|line| {
        let kib = line.strip_prefix("VmHWM:")?.trim().strip_suffix("kB")?;
        kib.trim().parse::<u64>().ok().map(|k| k * 1024)
    });
    let (found, error) = match found {
        Ok(found) => (Some(found), None),
        Err(error) => (None, Some(error)),
    };
    println!(
        "{}",
        json!({"wall_us": wall_us, "peak_rss_bytes": peak, "found": found, "error": error})
    );
    Ok(())
}
