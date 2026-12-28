//! Work out, from the recipe alone, which declarations each output depends on: what a
//! fault in one of them could affect.
use super::{
    declarations::{key_path, relationship_reads},
    expressions::{children, fields_read},
};
use crate::model::*;
use crate::names::names;
use std::collections::BTreeSet;

/// A declaration that an output may depend on, by its ID.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Declaration {
    Source(String),
    Relationship(String),
    Population(String),
    Feature(String),
    Output(String),
}

names! {
    /// The kind of a [`Declaration`], as subjects write it.
    enum Kind {
        Source = "source",
        Relationship = "relationship",
        Population = "population",
        Feature = "feature",
        Output = "output",
    }
}

impl Declaration {
    /// What has the rows of `id`. An expanded recipe lists a population, and an output
    /// that another output reads, among its sources too, so a source comes last.
    fn rows(r: &Recipe, id: &str) -> Self {
        let kind = if r.population(id).is_some() {
            Self::Population
        } else if r.output(id).is_some() {
            Self::Output
        } else {
            Self::Source
        };
        kind(id.to_owned())
    }

    /// The declaration that the subject of a diagnostic names, if it names one. A
    /// subject may go on to a part of it, after a slash.
    fn named(subject: &str) -> Option<Self> {
        let declaration = subject.split('/').next().unwrap_or(subject);
        let (kind, id) = declaration.split_once(':')?;
        let new = match Kind::named(kind)? {
            Kind::Source => Self::Source,
            Kind::Relationship => Self::Relationship,
            Kind::Population => Self::Population,
            Kind::Feature => Self::Feature,
            Kind::Output => Self::Output,
        };
        Some(new(id.to_owned()))
    }
}

impl std::fmt::Display for Declaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (kind, id) = match self {
            Self::Source(id) => (Kind::Source, id),
            Self::Relationship(id) => (Kind::Relationship, id),
            Self::Population(id) => (Kind::Population, id),
            Self::Feature(id) => (Kind::Feature, id),
            Self::Output(id) => (Kind::Output, id),
        };
        write!(f, "{kind}:{id}")
    }
}

/// What each output depends on, in the order the outputs are declared.
pub(crate) struct Dependencies(Vec<(String, BTreeSet<Declaration>)>);

pub(crate) fn output_dependencies(recipe: &Recipe) -> Dependencies {
    let outputs = recipe.outputs.iter();
    let depends_on = |out: &Output| {
        let mut seen = BTreeSet::new();
        let mut pending = output_reads(recipe, out);
        // A recipe with a fault may lead back to where it started.
        while let Some(read) = pending.pop() {
            if !seen.contains(&read) {
                pending.extend(reads(recipe, &read));
                seen.insert(read);
            }
        }
        // An expression names its own output to read the columns of that output.
        seen.remove(&Declaration::Output(out.id.clone()));
        (out.id.clone(), seen)
    };
    Dependencies(outputs.map(depends_on).collect())
}

impl Dependencies {
    /// The outputs that a problem with `subject` could affect.
    pub(crate) fn affected(&self, subject: &str) -> Vec<String> {
        let Some(named) = Declaration::named(subject) else {
            return Vec::new();
        };
        let outputs = self.0.iter();
        outputs
            .filter(|(id, depends_on)| {
                depends_on.contains(&named)
                    || matches!(&named, Declaration::Output(output) if output == id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// What `output` depends on, as subjects in the order of their text.
    pub(crate) fn subjects(&self, output: &str) -> BTreeSet<String> {
        let found = self.0.iter().find(|(id, _)| id == output);
        let depends_on = found.into_iter().flat_map(|(_, depends_on)| depends_on);
        depends_on.map(Declaration::to_string).collect()
    }
}

/// What `declaration` itself reads. Following those in turn gives all it depends on.
fn reads(r: &Recipe, declaration: &Declaration) -> Vec<Declaration> {
    match declaration {
        Declaration::Source(_) => Vec::new(),
        Declaration::Relationship(id) => r
            .relationship(id)
            .map_or_else(Vec::new, |rel| relationship_dependencies(r, rel)),
        // Its filter reads only fields of its recipients.
        Declaration::Population(id) => r.population(id).map_or_else(Vec::new, |p| {
            let periods = p.period.from.iter().map(|from| &from.source);
            let sources = std::iter::once(&p.recipients).chain(periods);
            sources.map(|id| Declaration::Source(id.clone())).collect()
        }),
        Declaration::Feature(id) => r
            .feature(id)
            .map_or_else(Vec::new, |f| expression_reads(r, &f.expr)),
        Declaration::Output(id) => r
            .output(id)
            .map_or_else(Vec::new, |out| output_reads(r, out)),
    }
}

/// Whether graduated charges, and nothing else that an output needs, read the records that the
/// relationship `id` leads to, through it or another. They are then a schedule of rates, which
/// any number of lines share.
pub(crate) fn only_graduated(r: &Recipe, id: &str) -> bool {
    let tiers = || r.outputs.iter().flat_map(|out| &out.graduated);
    if !tiers().any(|tier| tier.relationship == id) {
        return false;
    }
    // A population has the records of its recipients.
    let records = |id: &str| {
        let rel = r.relationship(id)?;
        let of = r.population(&rel.to).map(|p| &p.recipients);
        Some(of.unwrap_or(&rel.to))
    };
    let schedule = records(id);
    let keys = tiers().filter_map(|tier| r.relationship(&tier.relationship));
    let keys = keys.flat_map(|rel| relationship_dependencies(r, rel));
    let outputs = r.outputs.iter().flat_map(|out| reads_beside_tiers(r, out));
    let mut pending: Vec<_> = outputs.chain(keys).collect();
    let mut seen = BTreeSet::new();
    while let Some(read) = pending.pop() {
        match &read {
            Declaration::Relationship(other) if records(other) == schedule => return false,
            // Every output is looked at by itself.
            Declaration::Output(_) => continue,
            _ => {}
        }
        if !seen.contains(&read) {
            pending.extend(reads(r, &read));
            seen.insert(read);
        }
    }
    true
}

fn output_reads(r: &Recipe, out: &Output) -> Vec<Declaration> {
    let tiers = out.graduated.iter();
    let tiers = tiers.map(|tier| Declaration::Relationship(tier.relationship.clone()));
    reads_beside_tiers(r, out)
        .into_iter()
        .chain(tiers)
        .collect()
}

/// What `out` reads other than the schedules of its graduated charges.
fn reads_beside_tiers(r: &Recipe, out: &Output) -> Vec<Declaration> {
    let rows = std::iter::once(&out.anchor).chain(&out.stack);
    let mut found: Vec<_> = rows.map(|id| Declaration::rows(r, id)).collect();

    let columns = out.columns.iter().chain(&out.computed).map(|c| &c.expr);
    let predicates = out.eligibility.iter().chain(&out.filter);
    let measures = out.aggregates.iter();
    let measures = measures.flat_map(|a| std::iter::once(&a.expr).chain(&a.filter));
    let shares = out.allocations.iter();
    let shares = shares.flat_map(|a| std::iter::once(&a.weight).chain(&a.recipient_filter));
    let expressions = columns.chain(predicates).chain(measures).chain(shares);
    found.extend(expressions.flat_map(|e| expression_reads(r, e)));

    let via = out.allocations.iter().map(|a| &a.via);
    let named = via.chain(&out.complete);
    found.extend(named.map(|id| Declaration::Relationship(id.clone())));
    let quantities = out.allocations.iter().map(|a| &a.quantity.source);
    found.extend(quantities.map(|id| Declaration::rows(r, id)));

    // A detail output finds the parents of its rows through every one of these.
    if out.detail {
        let parents = r
            .relationships
            .iter()
            .filter(|rel| rel.to == out.anchor && rel.cardinality == Cardinality::OneToMany);
        found.extend(parents.map(|rel| Declaration::Relationship(rel.id.clone())));
    }
    found
}

fn relationship_dependencies(r: &Recipe, rel: &Relationship) -> Vec<Declaration> {
    let sides = [&rel.from, &rel.to];
    let mut found: Vec<_> = sides.map(|id| Declaration::rows(r, id)).into();
    let date = rel.validity.iter().map(|v| key_path(r, &rel.from, &v.date));
    let keys = relationship_reads(r, rel).into_iter().chain(date);
    let hops = keys.flat_map(|(path, _)| path);
    found.extend(hops.map(|id| Declaration::Relationship(id.to_owned())));
    found
}

/// The features, relationships and rows that `e` reads. What a feature reads is
/// among them.
fn expression_reads(r: &Recipe, e: &Expr) -> Vec<Declaration> {
    let mut found = Vec::new();
    for (source, path, _) in fields_read(e, r) {
        found.push(Declaration::rows(r, source));
        let hops = path.iter().cloned();
        found.extend(hops.map(Declaration::Relationship));
    }
    // A total names its relationship, and may read no field: a count of records.
    let mut pending = vec![e];
    while let Some(e) = pending.pop() {
        match e {
            Expr::Aggregate { relationship, .. } => {
                found.push(Declaration::Relationship(relationship.clone()));
            }
            Expr::Feature { id } => found.push(Declaration::Feature(id.clone())),
            _ => {}
        }
        pending.extend(children(e));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::expand;
    use serde_json::json;

    /// An expanded recipe has a source with the ID of the population `members`, and one
    /// with the ID of the output `each`, which `count` reads.
    #[test]
    fn a_population_keeps_its_kind_beside_a_source_of_the_same_id() {
        let name = json!({"op":"field","source":"members","field":"id"});
        let recipe: Recipe = serde_json::from_value(json!({
            "format_version":"0.1","name":"members","required_capabilities":["population"],
            "sources":[{"id":"people","identity":["id"],"grain":["id"],"projection":{
                "fields":{"id":{"path":"id","data_type":{"kind":"string"}}}}}],
            "populations":[{"id":"members","recipients":"people",
                "period":{"field":"month","calendar":"month","values":["2026-01"]}}],
            "outputs":[
                {"id":"each","anchor":"members","columns":[{"name":"id","expr":name}]},
                {"id":"count","anchor":"each","group_by":["id"],
                    "columns":[{"name":"id","expr":{"op":"field","source":"each","field":"id"}}],
                    "aggregates":[{"name":"n","function":"count_records",
                        "expr":{"op":"field","source":"each","field":"id"}}]},
            ],
        }))
        .unwrap();
        let expanded = expand(&recipe);
        for id in ["members", "each"] {
            assert!(expanded.source(id).is_some(), "{id} is a source too");
        }
        for recipe in [&recipe, &expanded] {
            let dependencies = output_dependencies(recipe);
            let subjects = |id| Vec::from_iter(dependencies.subjects(id));
            assert_eq!(subjects("each"), ["population:members", "source:people"]);
            assert_eq!(
                subjects("count"),
                ["output:each", "population:members", "source:people"]
            );
            assert_eq!(
                dependencies.affected("population:members"),
                ["each", "count"]
            );
            assert_eq!(
                dependencies.affected("output:each/column:id"),
                ["each", "count"]
            );
            assert_eq!(dependencies.affected("output:count"), ["count"]);
            assert!(dependencies.affected("source:members").is_empty());
            assert!(dependencies.affected("budget").is_empty());
        }
    }
}
