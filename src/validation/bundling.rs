//! Copy a catalog's declarations into a recipe, each with a hash that shows a later
//! change.
use super::{error, faults::Faults, identity::content_hash, loading::machine_paths};
use crate::model::*;
use serde_json::{Value as Json, json};

/// The declaration with `id`, as the document writes it.
fn declaration(r: &Recipe, id: &str) -> Option<Json> {
    r.source(id)
        .and_then(|s| serde_json::to_value(s).ok())
        .or_else(|| r.feature(id).and_then(|f| serde_json::to_value(f).ok()))
        .or_else(|| {
            r.relationship(id)
                .and_then(|x| serde_json::to_value(x).ok())
        })
}

/// Every bundled definition still matches its hash and the declaration it is of.
pub(super) fn check_bundles(r: &Recipe, faults: &mut Faults) {
    // What was replaced in the recipe no longer matches its bundled copy.
    if r.bundled_definitions.is_empty() || faults.relies_on_document() {
        return;
    }
    for (id, definition) in &r.bundled_definitions {
        let place = format!("bundled_definitions/{id}");
        if definition.content_hash != content_hash(&definition.content) {
            faults.fail(&place, error("CONTENT_HASH_MISMATCH", id));
        } else if !faults.relies_on(id) && declaration(r, id).as_ref() != Some(&definition.content)
        {
            faults.fail(&place, error("BUNDLED_DEFINITION_MISMATCH", id));
        }
        if let Some(provenance) = &definition.provenance {
            for fault in machine_paths(&json!(provenance), &place) {
                faults.fail(&place, fault);
            }
        }
    }
}

impl Recipe {
    /// Bundle one of this recipe's own declarations with its content hash.
    pub fn bundle_definition(&mut self, id: &str, provenance: Option<String>) -> Result<()> {
        let content = declaration(self, id).ok_or_else(|| error("MISSING_REFERENCE", id))?;
        self.bundled_definitions.insert(
            id.to_string(),
            BundledDefinition {
                content_hash: content_hash(&content),
                content,
                provenance,
            },
        );
        Ok(())
    }

    /// Copy a catalog declaration into this recipe and bundle it, so the saved
    /// document is self-contained. A name already used by different content
    /// requires an explicit `alias`; identical content is idempotent.
    pub fn bundle_from(&mut self, catalog: &Catalog, id: &str, alias: Option<&str>) -> Result<()> {
        let name = alias.unwrap_or(id);
        if name.is_empty() {
            return Err(error("DUPLICATE_ID", "alias must be nonempty"));
        }
        enum Item {
            Source(Source),
            Relationship(Relationship),
            Feature(Feature),
        }
        let item = if let Some(s) = catalog.sources.iter().find(|s| s.id == id) {
            let mut s = s.clone();
            s.id = name.into();
            Item::Source(s)
        } else if let Some(x) = catalog.relationships.iter().find(|x| x.id == id) {
            let mut x = x.clone();
            x.id = name.into();
            Item::Relationship(x)
        } else if let Some(f) = catalog.features.iter().find(|f| f.id == id) {
            let mut f = f.clone();
            f.id = name.into();
            Item::Feature(f)
        } else {
            return Err(error(
                "MISSING_REFERENCE",
                format!("catalog {} has no declaration {id}", catalog.name),
            ));
        };
        let content = match &item {
            Item::Source(x) => serde_json::to_value(x),
            Item::Relationship(x) => serde_json::to_value(x),
            Item::Feature(x) => serde_json::to_value(x),
        }
        .map_err(|e| error("INVALID_RECIPE", e.to_string()))?;
        let taken = declaration(self, name).is_some() || self.outputs.iter().any(|o| o.id == name);
        if taken {
            if declaration(self, name).as_ref() == Some(&content) {
                return Ok(());
            }
            return Err(error(
                "NAME_CONFLICT",
                format!(
                    "{name} is already declared with different content; bundle it under an explicit alias"
                ),
            ));
        }
        let provenance = format!(
            "catalog {}{} declaration {id}",
            catalog.name,
            catalog
                .revision
                .as_ref()
                .map(|r| format!(" revision {r}"))
                .unwrap_or_default()
        );
        if let Some(fault) =
            Error::first_of(machine_paths(&json!(provenance), "catalog provenance"))
        {
            return Err(fault);
        }
        match item {
            Item::Source(x) => self.sources.push(x),
            Item::Relationship(x) => self.relationships.push(x),
            Item::Feature(x) => self.features.push(x),
        }
        self.bundled_definitions.insert(
            name.to_string(),
            BundledDefinition {
                content_hash: content_hash(&content),
                content,
                provenance: Some(provenance),
            },
        );
        Ok(())
    }
}
