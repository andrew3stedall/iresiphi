//! Files that are read in pieces of any size, to see that it makes no difference.
use super::*;
use crate::adapters::files::CloudInputs;
use serde_json::Value as Json;

/// The files of a run whose sources all read the first ones of them.
pub(super) struct Files {
    _dir: tempfile::TempDir,
    pub(super) recipe: Recipe,
    pub(super) bindings: Bindings,
    pub(super) policy: Policy,
}

impl Files {
    pub(super) fn new(
        (adapter, settings): (Adapter, Json),
        sources: &[Json],
        files: &[&[u8]],
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = files.iter().enumerate().map(|(at, bytes)| {
            let path = root.join(at.to_string());
            std::fs::write(&path, bytes).unwrap();
            SourceFile::from(path)
        });
        let binding = Binding {
            path: SourceFiles::try_from(paths.collect::<Vec<_>>()).unwrap(),
            adapter,
            settings: serde_json::from_value(settings).unwrap(),
        };
        let bindings = sources.iter().map(|source| {
            let id = source["id"].as_str().unwrap();
            (id.to_owned(), binding.clone())
        });
        let recipe = serde_json::json!({
            "format_version": "0.1", "name": "cut", "outputs": [], "sources": sources,
        });
        Self {
            _dir: dir,
            recipe: serde_json::from_value(recipe).unwrap(),
            bindings: bindings.collect(),
            policy: Policy {
                allowed_read_roots: vec![root],
                ..Policy::default()
            },
        }
    }

    /// Let source `id` read only the files that are at these places.
    pub(super) fn only(&mut self, id: &str, files: &[usize]) {
        let binding = self.bindings.get_mut(id).unwrap();
        let all: Vec<_> = binding.path.iter().cloned().collect();
        let own = files.iter().map(|at| all[*at].clone());
        binding.path = SourceFiles::try_from(own.collect::<Vec<_>>()).unwrap();
    }

    /// The records of every source and their places, or what is wrong, with the files cut into
    /// parts of so many bytes.
    pub(super) fn read(
        &self,
        part: usize,
        threads: usize,
    ) -> std::result::Result<Vec<String>, String> {
        let (recipe, bindings, policy) = (&self.recipe, &self.bindings, &self.policy);
        let plan = crate::placement::plan(recipe, bindings, policy).unwrap();
        let run = SourceReader {
            cloud: &CloudInputs::default(),
            recipe,
            bindings,
            policy,
            plan: &plan,
            snapshots: &BTreeMap::new(),
            cancel: &AtomicBool::new(false),
        };
        let sizes = Sizes {
            thread: 1,
            whole: 0,
            together: 1,
            part,
            sample: 1,
        };
        let hashing = Hashing::new(threads - 1);
        let kept = read_all(&run, read(&run, threads, sizes, &hashing));
        let kept = kept.map_err(|error| {
            let subject = error.subject.as_deref().unwrap_or_default();
            let of = subject
                .strip_prefix("source:")
                .filter(|_| recipe.sources.len() > 1);
            let of = of.map(|id| format!(" in {id}")).unwrap_or_default();
            format!("{}{of}: {}", error.code, error.message)
        })?;
        let mut all = Vec::new();
        for source in &recipe.sources {
            all.extend(kept.rows[&source.id].iter().map(|row| {
                let fields = source.projection.fields.keys();
                let values = fields.map(|name| {
                    let value = row.value(name).to_value();
                    crate::adapters::values::plain_value(&value).to_string()
                });
                format!(
                    "{} {}",
                    row.location(),
                    values.collect::<Vec<_>>().join(" ")
                )
            }));
        }
        Ok(all)
    }

    /// Expect the same of the files cut in every way.
    pub(super) fn gives(&self, expected: std::result::Result<&[&str], &str>) {
        let expected = expected
            .map(|rows| rows.iter().map(ToString::to_string).collect::<Vec<_>>())
            .map_err(ToOwned::to_owned);
        assert_eq!(self.read(1 << 20, 1), expected, "whole");
        for part in 1..60 {
            for threads in [2, 5] {
                assert_eq!(self.read(part, threads), expected, "in parts of {part}");
            }
        }
    }
}
