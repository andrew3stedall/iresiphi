//! Draw a saved recipe as one HTML page.
//!
//! ```text
//! cargo run --example draw -- RECIPE [BINDINGS] > recipe.html
//! ```
use iresiphi::{Bindings, Recipe, draw};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let recipe = args.first().ok_or("usage: draw RECIPE [BINDINGS]")?;
    let recipe = Recipe::from_json(&std::fs::read_to_string(recipe)?)?;
    let bindings: Option<Bindings> = match args.get(1) {
        Some(path) => Some(serde_json::from_str(&std::fs::read_to_string(path)?)?),
        None => None,
    };
    print!("{}", draw(&recipe, bindings.as_ref(), None)?);
    Ok(())
}
