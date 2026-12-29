//! Draw a recipe as a page: how files become outputs, and which field matches which.
//!
//! What the page shows is worked out here, from the recipe. The page's own script only
//! places it, so a drawing is the same from every language.
use crate::adapters::declared_format_in_words;
use crate::model::*;
use crate::validation::{
    check_files_have_sources, children, expand, formula, key_path, key_reads, level_of, levels,
    measure_formula, relationship_reads, validate,
};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet};
use std::iter;

const PAGE: &str = include_str!("drawing.html");
const DATA: &str = "\"drawing data\"";

/// A finished run, whose counts a drawing can show.
#[derive(Clone, Copy)]
pub struct Counts<'a> {
    pub manifest: &'a Json,
    pub diagnostics: &'a [Error],
}

/// `recipe` as one HTML page that loads nothing else. With `bindings`, sources that read
/// the same file are drawn as that file. With `run`, each step shows its row counts. No
/// file is opened, and only the names of the bound files are shown, not their folders.
pub fn draw(recipe: &Recipe, bindings: Option<&Bindings>, run: Option<Counts>) -> Result<String> {
    if let Some(error) = validate(recipe).error() {
        return Err(error);
    }
    if let Some(bindings) = bindings {
        check_files_have_sources(recipe, bindings)?;
    }
    let hash = recipe.hash()?;
    if run.is_some_and(|run| run.manifest["recipe_hash"] != hash.as_str()) {
        return Err(Error::new(
            "INVALID_ARGUMENT",
            Phase::Explain,
            "the run is of another recipe, so its counts do not belong on this drawing",
        )
        .with_remediation("Draw the recipe that was run, or leave out the run."));
    }
    // Recipes with one hash may list their declarations in different orders. The page
    // follows the canonical order, so that one hash gives one page, except that an
    // output comes after the outputs it reads, as a recipe must declare them.
    let recipe = Recipe::from_json(&reads_first(recipe.canonical_json()?)?)?;
    let expanded = expand(&recipe);
    let drawing = Drawing::new(&expanded, &recipe, bindings, run);
    let data = json!({
        "name": recipe.name,
        "hash": hash,
        "graph": drawing.graph(),
        "fields": drawing.fields(),
    });
    // Inside a script element only `<` could end the data early.
    let data = data.to_string().replace('<', "\\u003c");
    Ok(PAGE.replacen(DATA, &data, 1))
}

/// `canonical` with each output moved after the outputs it reads, and otherwise in
/// the order it had.
fn reads_first(canonical: String) -> Result<String> {
    let invalid =
        |e: serde_json::Error| Error::new("INVALID_RECIPE", Phase::Explain, e.to_string());
    let mut value: serde_json::Value = serde_json::from_str(&canonical).map_err(invalid)?;
    let Some(serde_json::Value::Array(outputs)) = value.get_mut("outputs") else {
        return Ok(canonical);
    };
    let ids: std::collections::BTreeSet<String> = outputs
        .iter()
        .filter_map(|o| o["id"].as_str().map(str::to_owned))
        .collect();
    let reads = |o: &serde_json::Value| -> Vec<String> {
        let stack = o["stack"].as_array().into_iter().flatten();
        std::iter::once(&o["anchor"])
            .chain(stack)
            .filter_map(|id| id.as_str())
            .filter(|id| ids.contains(*id))
            .map(str::to_owned)
            .collect()
    };
    let mut pending = std::mem::take(outputs);
    let mut placed = std::collections::BTreeSet::new();
    while !pending.is_empty() {
        // A validated recipe has no cycle, so one is always ready.
        let ready = pending
            .iter()
            .position(|o| reads(o).iter().all(|id| placed.contains(id)))
            .unwrap_or(0);
        let output = pending.remove(ready);
        placed.insert(output["id"].as_str().unwrap_or_default().to_owned());
        outputs.push(output);
    }
    serde_json::to_string(&value).map_err(invalid)
}

/// One file, or one source when the files are not known.
struct Leaf<'a> {
    id: String,
    file: Option<String>,
    sources: Vec<&'a Source>,
    /// How the file is written, where its bindings say so.
    formats: Vec<(&'static str, String)>,
    /// Every level its sources read, outermost first, with how deep each is.
    levels: BTreeMap<String, usize>,
}
impl Leaf<'_> {
    /// How deep `level` is, counted from 1. None for a file with only one level.
    fn depth(&self, level: &str) -> Option<usize> {
        (self.levels.len() > 1).then(|| self.levels[level])
    }
}

struct Drawing<'a> {
    /// The recipe with each population, and each output that another reads, as a source.
    recipe: &'a Recipe,
    leaves: Vec<Leaf<'a>>,
    run: Option<Counts<'a>>,
}

/// Where a field is drawn: its card, and its level and path within the file.
type Place = (String, String, String);

impl<'a> Drawing<'a> {
    fn new(
        recipe: &'a Recipe,
        declared: &Recipe,
        bindings: Option<&Bindings>,
        run: Option<Counts<'a>>,
    ) -> Self {
        let mut leaves: Vec<Leaf> = vec![];
        for source in &declared.sources {
            let source = recipe.source(&source.id).expect("expanding keeps sources");
            let bound = bindings.and_then(|b| b.get(&source.id));
            let id = bound.map_or_else(|| format!("source:{}", source.id), same_records);
            let formats = bound.and_then(|b| declared_format_in_words(source, b).ok());
            let formats = formats.unwrap_or_default();
            match leaves.iter_mut().find(|leaf| leaf.id == id) {
                Some(leaf) => {
                    leaf.sources.push(source);
                    for format in formats {
                        if !leaf.formats.contains(&format) {
                            leaf.formats.push(format);
                        }
                    }
                }
                None => leaves.push(Leaf {
                    id,
                    file: bound.map(file_name),
                    sources: vec![source],
                    formats,
                    levels: BTreeMap::new(),
                }),
            }
        }
        for (index, leaf) in leaves.iter_mut().enumerate() {
            // A folder is not shown, so the page does not carry it either.
            leaf.id = format!("leaf:{index}");
            let read: BTreeSet<_> = leaf
                .sources
                .iter()
                .flat_map(|s| levels(&s.projection))
                .collect();
            // A level sorts after the ones that hold it, because it starts with them.
            for level in read {
                let outer = leaf.levels.iter().filter(|(l, _)| holds(l, &level));
                let depth = outer.map(|(_, depth)| depth + 1).max().unwrap_or(1);
                leaf.levels.insert(level, depth);
            }
        }
        Self {
            recipe,
            leaves,
            run,
        }
    }

    fn leaf(&self, source: &str) -> Option<&Leaf<'a>> {
        self.leaves
            .iter()
            .find(|leaf| leaf.sources.iter().any(|s| s.id == source))
    }

    /// The box that the records of `anchor` come from.
    fn rows_of(&self, anchor: &str) -> String {
        match self.leaf(anchor) {
            Some(leaf) => leaf.id.clone(),
            None if self.recipe.population(anchor).is_some() => format!("population:{anchor}"),
            None => format!("output:{anchor}"),
        }
    }

    fn source_rows(&self, source: &str) -> Option<u64> {
        self.run?.manifest["source_rows"][source].as_u64()
    }

    // --- From files to outputs ---

    fn graph(&self) -> Json {
        let mut graph = Graph::default();
        for leaf in &self.leaves {
            graph.node(self.leaf_node(leaf));
        }
        for population in &self.recipe.populations {
            self.add_population(&mut graph, population);
        }
        for output in &self.recipe.outputs {
            self.add_output(&mut graph, output);
        }
        // A run matches these too, reports what it does not find, and can fail on one.
        for rel in &self.recipe.relationships {
            self.add_match(&mut graph, rel);
        }
        for node in &mut graph.nodes {
            let leads = graph.links.iter().any(|link| link["from"] == node["id"]);
            if !leads && node["kind"] != "output" {
                node["unused"] = json!("No output uses this");
            }
        }
        json!({"nodes": graph.nodes, "links": graph.links})
    }

    fn leaf_node(&self, leaf: &Leaf) -> Json {
        let rows = |s: &Source| self.source_rows(&s.id).map(|n| row_count(n));
        let each = |s: &Source| format!("One row per {}", s.identity.join(" + "));
        let left_out = |s: &Source| self.run?.manifest["sources"][&s.id]["left_out"].as_u64();
        // Sources that read the same file leave out the same rows.
        let left_out = leaf.sources.first().and_then(|s| left_out(s));
        let formats = leaf.formats.iter().map(|(name, text)| match left_out {
            Some(rows) if *name == "Left out" => json!([name, format!("{text}: {rows}")]),
            _ => json!([name, text]),
        });
        if let [source] = leaf.sources[..] {
            let more: Vec<_> = iter::once(json!(["Rows", each(source)]))
                .chain(formats)
                .collect();
            return json!({
                "id": leaf.id, "kind": "file", "title": source.id,
                "label": leaf.file.as_deref().unwrap_or("Source"),
                "lines": [rows(source).unwrap_or_else(|| each(source))],
                "more": more,
            });
        }
        let lines: Vec<_> = leaf
            .sources
            .iter()
            .map(|s| {
                let last = levels(&s.projection).pop().unwrap_or_default();
                let level = leaf.depth(&last).map(|depth| format!("level {depth}"));
                let parts: Vec<_> = level.into_iter().chain(rows(s)).collect();
                match parts.is_empty() {
                    true => s.id.clone(),
                    false => format!("{}: {}", s.id, parts.join(", ")),
                }
            })
            .collect();
        let more: Vec<_> = leaf
            .sources
            .iter()
            .map(|s| json!([s.id, each(s)]))
            .chain(formats)
            .collect();
        json!({"id": leaf.id, "kind": "file", "label": "File", "title": leaf.file,
            "lines": lines, "more": more})
    }

    fn add_population(&self, graph: &mut Graph, p: &Population) {
        let id = format!("population:{}", p.id);
        let grain = self.recipe.source(&p.id).map(|s| s.grain.join(" + "));
        let (label, periods, singular) = population_calendar(p.period.calendar);
        let mut more = vec![json!([
            "Rows",
            format!("Every record of {} with every {singular}", p.recipients)
        ])];
        if p.period.calendar != Calendar::Month {
            more.push(json!(["Calendar", p.period.calendar.key_description()]));
        }
        match (&p.period.values, &p.period.from) {
            (Some(months), _) => more.push(json!([label, months.join(", ")])),
            (_, Some(from)) => {
                more.push(json!([label, format!("{}.{}", from.source, from.field)]));
                graph.link(&self.rows_of(&from.source), &id, false);
            }
            _ => {}
        }
        if let Some(filter) = &p.filter {
            more.push(json!(["Only where", formula(filter)]));
        }
        graph.node(json!({
            "id": id, "kind": "step", "label": "Combine", "title": p.id,
            "lines": [format!("{} × {periods}", p.recipients),
                format!("One row per {}", grain.unwrap_or_default())],
            "more": more,
        }));
        graph.link(&self.rows_of(&p.recipients), &id, true);
    }

    fn add_output(&self, graph: &mut Graph, out: &Output) {
        let id = format!("output:{}", out.id);
        let counts = self.run.map(|run| &run.manifest["counts"][&out.id]);
        let counted = |name: &str| counts.and_then(|c| c[name].as_u64());
        let mut rows = self.rows_of(&out.anchor);
        let mut then = |graph: &mut Graph, to: &str| {
            graph.link(&rows, to, true);
            rows = to.to_owned();
        };
        if let Some(eligible) = &out.eligibility {
            let filter = format!("eligible:{}", out.id);
            let mut lines = vec![formula(eligible)];
            if let (Some(all), Some(kept)) = (counted("source_rows"), counted("eligible_rows")) {
                lines.push(format!("{} → {}", row_count(all), count(kept)));
            }
            graph.node(
                json!({"id": filter, "kind": "change", "label": "Keep rows where",
                "title": "", "lines": lines, "more": []}),
            );
            then(graph, &filter);
            self.add_reads(graph, out, &filter, &[eligible]);
        }
        let grouped = !out.aggregates.is_empty();
        let mut reads: Vec<&Expr> = out.columns.iter().map(|c| &c.expr).collect();
        if grouped {
            let group = format!("group:{}", out.id);
            let measures = out.aggregates.iter();
            let more: Vec<_> = measures
                .map(|a| json!([a.name, measure_formula(a)]))
                .collect();
            let lines: Vec<_> = out.aggregates.iter().map(measure_formula).collect();
            graph.node(json!({"id": group, "kind": "change", "label": "Group by",
                "title": out.group_by.join(" + "), "lines": lines, "more": more}));
            then(graph, &group);
            for a in &out.aggregates {
                reads.push(&a.expr);
                reads.extend(&a.filter);
            }
        } else {
            reads.extend(&out.filter);
        }
        for tier in &out.graduated {
            let tier_id = format!("graduated:{}:{}", out.id, tier.name);
            graph.node(json!({"id": tier_id, "kind":"change", "label":"Graduated charge",
                "title":tier.name,"lines":[format!("{} through {}", tier.quantity, tier.relationship)],"more":[]}));
            if let Some(relationship) = self.recipe.relationship(&tier.relationship) {
                let matched = self.add_match(graph, relationship);
                graph.link(&matched, &tier_id, false);
            }
            then(graph, &tier_id);
        }
        if !out.windows.is_empty() {
            let window_id = format!("window:{}", out.id);
            let windows: Vec<_> = out
                .windows
                .iter()
                .map(|window| {
                    format!(
                        "{} = {} ordered by {}",
                        window.name,
                        window.function,
                        window
                            .order_by
                            .iter()
                            .map(|order| order.field.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })
                .collect();
            graph.node(json!({"id": window_id, "kind":"change", "label":"Window",
                "title":out.id,"lines":windows,"more":[]}));
            then(graph, &window_id);
        }
        let into = match grouped {
            true => format!("group:{}", out.id),
            false => id.clone(),
        };
        self.add_reads(graph, out, &into, &reads);
        if out.detail {
            let parents =
                self.recipe.relationships.iter().filter(|rel| {
                    rel.to == out.anchor && rel.cardinality == Cardinality::OneToMany
                });
            for rel in parents {
                let matched = self.add_match(graph, rel);
                graph.link(&self.rows_of(&rel.from), &matched, false);
                graph.link(&matched, &into, false);
            }
        }
        for allocation in &out.allocations {
            self.add_allocation(graph, out, allocation, &id);
        }
        // A stack's other parts feed it as its anchor does.
        for part in &out.stack {
            graph.link(&self.rows_of(part), &id, true);
        }
        then(graph, &id);

        let grain = match (grouped, self.recipe.source(&out.anchor)) {
            (false, Some(anchor)) => anchor.grain.join(" + "),
            _ => out.group_by.join(" + "),
        };
        let mut lines = vec![format!("One row per {grain}")];
        if let Some(rows) = counted("output_rows") {
            let resolved = match counted("unresolved_rows") {
                Some(0) => ", all resolved".into(),
                Some(n) => format!(", {} unresolved", count(n)),
                None => String::new(),
            };
            lines.push(format!("{}{resolved}", row_count(rows)));
        }
        let keys = |name: &String| !grouped || out.group_by.contains(name);
        let columns = out.columns.iter().filter(|c| keys(&c.name));
        let mut more: Vec<_> = columns
            .chain(&out.computed)
            .map(|c| json!([c.name, formula(&c.expr)]))
            .collect();
        if let Some(filter) = &out.filter {
            let kept = formula(filter);
            lines.push(format!("Only where {kept}"));
            more.push(json!(["Only where", kept]));
        }
        graph.node(
            json!({"id": id, "kind": "output", "label": "Output", "title": out.id,
            "lines": lines, "more": more}),
        );
    }

    /// Link what `exprs` look up or total over detail records to the box `into`.
    fn add_reads(&self, graph: &mut Graph, out: &Output, into: &str, exprs: &[&Expr]) {
        let mut reads = Reads::default();
        for e in exprs {
            self.collect(e, &mut reads);
        }
        for path in &reads.paths {
            if let Some(last) = self.add_path(graph, path) {
                graph.link(&last, into, false);
            }
        }
        for (relationship, totals) in &reads.totals {
            let Some(rel) = self.recipe.relationship(relationship) else {
                continue;
            };
            let id = format!("total:{into}:{relationship}");
            let each = self
                .recipe
                .source(&out.anchor)
                .map(|s| s.identity.join(" + "));
            graph.node(json!({"id": id, "kind": "change", "label": "Aggregate",
                "title": format!("{} per {}", rel.to, each.unwrap_or_default()),
                "lines": totals, "more": []}));
            let matched = self.add_match(graph, rel);
            graph.link(&matched, &id, false);
            graph.link(&id, into, false);
        }
    }

    fn collect(&self, e: &Expr, reads: &mut Reads) {
        match e {
            Expr::Field { path, .. } if !path.is_empty() => {
                reads.paths.insert(path.clone());
            }
            Expr::Feature { id } => {
                if let (true, Some(f)) = (reads.seen.insert(id.clone()), self.recipe.feature(id)) {
                    self.collect(&f.expr, reads);
                }
            }
            Expr::Aggregate { relationship, .. } => {
                let totals = reads.totals.entry(relationship.clone()).or_default();
                let total = formula(e);
                if !totals.contains(&total) {
                    totals.push(total);
                }
            }
            _ => children(e).into_iter().for_each(|e| self.collect(e, reads)),
        }
    }

    /// The boxes for the matches along `path`, each linked to the next. Gives the last.
    fn add_path<S: AsRef<str>>(&self, graph: &mut Graph, path: &[S]) -> Option<String> {
        let mut last: Option<String> = None;
        for id in path {
            let matched = self.add_match(graph, self.recipe.relationship(id.as_ref())?);
            if let Some(last) = &last {
                graph.link(last, &matched, false);
            }
            last = Some(matched);
        }
        last
    }

    fn add_match(&self, graph: &mut Graph, rel: &Relationship) -> String {
        let id = format!("match:{}", rel.id);
        if graph.has(&id) {
            return id;
        }
        let found = |code: &str| {
            let subject = format!("relationship:{}", rel.id);
            let mut all = self.run.map_or(&[][..], |run| run.diagnostics).iter();
            let found = all.find(|d| d.code == code && d.subject.as_deref() == Some(&subject));
            found.and_then(|d| d.affected_count)
        };
        let warnings: Vec<_> = [
            ("LOOKUP_UNMATCHED", "unmatched"),
            ("LOOKUP_AMBIGUOUS", "ambiguous"),
            ("LOOKUP_DUPLICATE_CANDIDATES", "with several that agree"),
        ]
        .into_iter()
        .filter_map(|(code, what)| Some(format!("{} {what}", count(found(code)? as u64))))
        .collect();
        let more = match rel.cardinality {
            Cardinality::OneToMany => json!([
                ["From", rel.from],
                ["To", rel.to],
                ["Expects", "Any number of matches for each row"]
            ]),
            _ => json!([
                ["From", rel.from],
                ["To", rel.to],
                [
                    "Expects",
                    match rel.cardinality {
                        Cardinality::OneToOne => "One match for each row, used by no other row",
                        _ => "One match for each row",
                    }
                ],
                [
                    "No match",
                    "Its values are null, and a row that shows them is marked unmatched"
                ],
                [
                    "Too many matches",
                    match rel.strict {
                        true => "The run fails",
                        false =>
                            "Resolves only if they agree on every field read. Otherwise as above, marked ambiguous",
                    }
                ],
            ]),
        };
        let pairs: Vec<_> = self.pairs(rel).into_iter().map(|pair| pair.text).collect();
        graph.node(json!({
            "id": id, "kind": "match", "label": "", "title": rel.id,
            "lines": pairs,
            "warn": (!warnings.is_empty()).then(|| warnings.join(", ")),
            "more": more,
        }));
        graph.link(&self.rows_of(&rel.to), &id, false);
        for (via, _) in relationship_reads(self.recipe, rel) {
            if let Some(last) = self.add_path(graph, &via) {
                graph.link(&last, &id, false);
            }
        }
        id
    }

    fn add_allocation(&self, graph: &mut Graph, out: &Output, a: &Allocation, into: &str) {
        let id = format!("allocation:{}:{}", out.id, a.name);
        let quantity = format!("{}.{}", a.quantity.source, a.quantity.field);
        let mut more = vec![
            json!(["Splits", quantity]),
            json!(["By", formula(&a.weight)]),
            json!(["Within each", a.partition.join(" + ")]),
            json!(["Decimal places", a.scale.to_string()]),
        ];
        if let Some(filter) = &a.recipient_filter {
            more.push(json!(["Only to", formula(filter)]));
        }
        graph.node(
            json!({"id": id, "kind": "change", "label": "Split", "title": a.name,
            "lines": [quantity, format!("by {}", formula(&a.weight))], "more": more}),
        );
        if let Some(rel) = self.recipe.relationship(&a.via) {
            let matched = self.add_match(graph, rel);
            graph.link(&matched, &id, false);
        }
        graph.link(&id, into, false);
    }

    // --- Field to field ---

    /// The pairs of fields that `rel` compares, dates and ranges included.
    fn pairs(&self, rel: &Relationship) -> Vec<Pair> {
        let pair = |from: &str, to: &str, note: String, text: String| Pair {
            from: from.into(),
            to: to.into(),
            note,
            text,
        };
        let mut pairs = vec![];
        for (from, to) in rel.from_keys.iter().zip(&rel.to_keys) {
            let mut text = format!("{} = {}", from.name, to.name);
            // A calculated key compares every field it is made from.
            for read in self.reads(&rel.from, from) {
                for found in self.reads(&rel.to, to) {
                    let note = match (&from.calculation, &to.calculation) {
                        (None, None) => String::new(),
                        (_, None) => format!("= {}", from.name),
                        (_, Some(_)) => format!("{} = {}", to.name, from.name),
                    };
                    pairs.push(pair(&read, &found, note, std::mem::take(&mut text)));
                }
            }
        }
        if let Some(v) = &rel.validity {
            let mut text = format!("{} ≤ {} < {}", v.valid_from, v.date, v.valid_to);
            for read in self.reads(&rel.from, &v.date) {
                pairs.push(pair(
                    &read,
                    &v.valid_from,
                    format!("≤ {}", v.date),
                    std::mem::take(&mut text),
                ));
                pairs.push(pair(
                    &read,
                    &v.valid_to,
                    format!("> {}", v.date),
                    String::new(),
                ));
            }
        }
        for k in &rel.range_keys {
            let (low, high) = match k.bounds {
                RangeBounds::HalfOpen => ("≤", "<"),
                RangeBounds::Inclusive => ("≤", "≤"),
                RangeBounds::UpperInclusive => ("<", "≤"),
                RangeBounds::Exclusive => ("<", "<"),
            };
            let above = if high == "<" { ">" } else { "≥" };
            let mut text = format!("{} {low} {} {high} {}", k.lower, k.value, k.upper);
            for read in self.reads(&rel.from, &k.value) {
                pairs.push(pair(
                    &read,
                    &k.lower,
                    format!("{low} {}", k.value),
                    std::mem::take(&mut text),
                ));
                pairs.push(pair(
                    &read,
                    &k.upper,
                    format!("{above} {}", k.value),
                    String::new(),
                ));
            }
        }
        if let Some(p) = &rel.period {
            let calendar = if p.calendar == Calendar::Month {
                "month"
            } else {
                p.calendar.key_description()
            };
            let text = format!("{} = {calendar} of {}", p.key, p.date);
            pairs.push(pair(&p.key, &p.date, format!("in {}", p.key), text));
        }
        pairs
    }

    /// The fields that `key` reads, as the recipe names a field that is a key.
    fn reads(&self, source: &str, key: &Key) -> Vec<String> {
        if key.calculation.is_none() {
            return vec![key.name.clone()];
        }
        let reads = key_reads(self.recipe, source, key).into_iter();
        let names = reads.map(|(via, field)| via.into_iter().chain([field]).collect::<Vec<_>>());
        names.map(|names| names.join(".")).collect()
    }

    fn place(&self, source: &str, field: &str) -> Place {
        let projection = self.recipe.source(source).map(|s| &s.projection);
        match (self.leaf(source), projection) {
            (Some(leaf), Some(p)) => (
                leaf.id.clone(),
                level_of(p, field),
                p.fields.get(field).map_or(field.into(), |f| f.path.clone()),
            ),
            _ => (self.rows_of(source), String::new(), field.into()),
        }
    }

    /// The source and field that a key of `rel` reads, and the last lookup on the way.
    fn key<'k>(&self, rel: &Relationship, key: &'k str) -> (String, &'k str, Option<&'k str>) {
        let (via, field) = key_path(self.recipe, &rel.from, key);
        let last = via.last().copied();
        let source = last.and_then(|id| self.recipe.relationship(id));
        (source.map_or(&rel.from, |r| &r.to).clone(), field, last)
    }

    /// The levels of a nested file that `rel` needs, as depths. A key found by another
    /// lookup needs what that lookup does.
    fn needs(&self, rel: &Relationship) -> BTreeSet<usize> {
        let mut needs = BTreeSet::new();
        for pair in self.pairs(rel) {
            needs.extend(self.pair_needs(rel, &pair));
        }
        needs
    }

    fn pair_needs(&self, rel: &Relationship, pair: &Pair) -> BTreeSet<usize> {
        let depth = |source: &str, field: &str| {
            let (_, level, _) = self.place(source, field);
            self.leaf(source)?.depth(&level)
        };
        let (source, field, via) = self.key(rel, &pair.from);
        if let Some(via) = via.and_then(|id| self.recipe.relationship(id)) {
            return self.needs(via);
        }
        let nested = depth(&source, field).or_else(|| depth(&rel.to, &pair.to));
        nested.into_iter().collect()
    }

    fn fields(&self) -> Json {
        let mut ids: BTreeMap<Place, String> = BTreeMap::new();
        let mut joins = vec![];
        let mut joined: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        let mut within: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut starts = BTreeSet::new();
        for rel in &self.recipe.relationships {
            let (from, to) = (self.rows_of(&rel.from), self.rows_of(&rel.to));
            starts.insert(from.clone());
            if from == to {
                within.entry(from).or_default().push(self.within(rel));
                continue;
            }
            let needs = self.needs(rel);
            joined
                .entry(to)
                .or_default()
                .push(json!({"join": rel.id, "levels": needs}));
            for pair in self.pairs(rel) {
                let (source, field, via) = self.key(rel, &pair.from);
                let mut id = |place: Place| {
                    let next = format!("f{}", ids.len());
                    ids.entry(place).or_insert(next).clone()
                };
                joins.push(json!({
                    "join": rel.id,
                    "via": via,
                    "from": id(self.place(&source, field)),
                    "to": id(self.place(&rel.to, &pair.to)),
                    "note": pair.note,
                    "level": self.pair_needs(rel, &pair).last(),
                }));
            }
        }
        let populations = self.recipe.populations.iter().filter_map(|p| {
            let source = self.recipe.source(&p.id)?;
            let fields = source.projection.fields.keys();
            let place = |f: &String| (format!("population:{}", p.id), String::new(), f.clone());
            let fields: Vec<_> = fields
                .map(|f| json!({"id": ids.get(&place(f)), "name": f}))
                .collect();
            let (_, periods, _) = population_calendar(p.period.calendar);
            Some(json!({"id": format!("population:{}", p.id), "title": p.id,
                "label": format!("{} × {periods}", p.recipients), "nested": false,
                "levels": [{"depth": 1, "title": "", "fields": fields}]}))
        });
        let leaves = self.leaves.iter().map(|leaf| self.card(leaf, &ids));
        let cards: Vec<_> = populations
            .chain(leaves)
            .map(|mut card| {
                let id = card["id"].as_str().unwrap_or_default().to_owned();
                card["start"] = json!(starts.contains(&id));
                card["joined"] = json!(joined.remove(&id).unwrap_or_default());
                card["within"] = json!(within.remove(&id).unwrap_or_default());
                card
            })
            .collect();
        json!({"cards": cards, "joins": joins})
    }

    /// Two levels of one file matched to each other, in words.
    fn within(&self, rel: &Relationship) -> String {
        let depth = |source: &str| {
            let last = levels(&self.recipe.source(source)?.projection).pop()?;
            self.leaf(source)?.depth(&last)
        };
        let side = |source: &str| match depth(source) {
            Some(depth) => format!("{source} (level {depth})"),
            None => source.to_owned(),
        };
        let keys = rel.from_keys.iter().zip(&rel.to_keys);
        let keys = keys.map(|(from, to)| match from.name == to.name {
            true => from.name.clone(),
            false => format!("{} = {}", from.name, to.name),
        });
        let equal =
            rel.from_keys.iter().zip(&rel.to_keys).map(|(from, to)| {
                self.reads(&rel.from, from).len() * self.reads(&rel.to, to).len()
            });
        let others = self.pairs(rel).into_iter().skip(equal.sum());
        let others = others.map(|pair| pair.text).filter(|text| !text.is_empty());
        let pairs: Vec<_> = keys.chain(others).collect();
        let verb = match rel.cardinality {
            Cardinality::OneToMany => "gathers",
            _ => "looks up",
        };
        format!(
            "{}: {} {verb} {} by {}",
            rel.id,
            side(&rel.from),
            side(&rel.to),
            pairs.join(", ")
        )
    }

    fn card(&self, leaf: &Leaf, ids: &BTreeMap<Place, String>) -> Json {
        // One value of the file may be a field of several sources, under several names.
        let mut read: BTreeMap<(String, &str), BTreeSet<&str>> = BTreeMap::new();
        for source in &leaf.sources {
            for (name, field) in &source.projection.fields {
                let place = (level_of(&source.projection, name), field.path.as_str());
                read.entry(place).or_default().insert(name);
            }
        }
        let levels: Vec<_> = leaf
            .levels
            .iter()
            .map(|(level, depth)| {
                let here = read.iter().filter(|((at, _), _)| at == level);
                let fields: Vec<_> = here
                    .map(|((at, path), names)| {
                        let names: Vec<_> = names.iter().copied().collect();
                        let end = path.rsplit('/').next().unwrap_or(path);
                        let place = (leaf.id.clone(), at.clone(), path.to_string());
                        json!({"id": ids.get(&place), "name": names.join(", "),
                            "raw": (names != [end]).then_some(path)})
                    })
                    .collect();
                let rows = leaf.sources.iter().find_map(|s| {
                    let last = crate::validation::levels(&s.projection).pop()?;
                    (last == *level).then(|| self.source_rows(&s.id)).flatten()
                });
                json!({"depth": depth, "title": level_title(level), "fields": fields,
                    "rows": rows.map(|n| row_count(n))})
            })
            .collect();
        let ids: Vec<_> = leaf.sources.iter().map(|s| s.id.as_str()).collect();
        json!({
            "id": leaf.id,
            "title": leaf.file.clone().unwrap_or_else(|| ids.join(", ")),
            "label": leaf.file.as_ref().map(|_| ids.join(", ")),
            "nested": leaf.levels.len() > 1,
            "levels": levels,
        })
    }
}

/// What an output reads other than the fields of its own rows.
#[derive(Default)]
struct Reads {
    paths: BTreeSet<Vec<String>>,
    /// The formulas of the totals over each detail relationship.
    totals: BTreeMap<String, Vec<String>>,
    /// The features already followed.
    seen: BTreeSet<String>,
}

/// Two fields that a relationship compares: the key as the recipe has it, and the field
/// of the target.
struct Pair {
    from: String,
    to: String,
    /// Written beside the target field when the comparison is not plain equality.
    note: String,
    /// The whole comparison. Empty when the pair before it has said it.
    text: String,
}

#[derive(Default)]
struct Graph {
    nodes: Vec<Json>,
    links: Vec<Json>,
}
impl Graph {
    fn has(&self, id: &str) -> bool {
        self.nodes.iter().any(|node| node["id"] == id)
    }
    fn node(&mut self, node: Json) {
        self.nodes.push(node);
    }
    /// Link two boxes once. `rows` marks the link that decides which rows there are.
    fn link(&mut self, from: &str, to: &str, rows: bool) {
        let same = |link: &&mut Json| link["from"] == from && link["to"] == to;
        match self.links.iter_mut().find(same) {
            Some(link) if rows => link["rows"] = json!(true),
            Some(_) => {}
            None => self
                .links
                .push(json!({"from": from, "to": to, "rows": rows})),
        }
    }
}

/// What sources must share to read the same records. Every level of a JSON file is in
/// the one document. A sheet or a table is apart from the others in its file.
fn same_records(binding: &Binding) -> String {
    let files: Vec<_> = binding
        .path
        .iter()
        .map(|file| file.name().display())
        .collect();
    match binding.adapter.reads_json() {
        true => format!("{files:?}"),
        false => format!("{files:?} {}", json!(binding.settings)),
    }
}

/// The name of a file without its folder, with the range, sheet or table read from it. Of
/// several files it is the first, with how many there are besides.
fn file_name(binding: &Binding) -> String {
    let name = binding
        .path
        .iter()
        .next()
        .map_or_else(String::new, SourceFile::short_name);
    let more = match binding.path.count() - 1 {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let part = ["range", "sheet", "table"].into_iter().find_map(|key| {
        let part = binding.settings.get(key)?;
        // A sheet can be given by its position.
        let at = || part.as_u64().map(|at| format!("{key} {at}"));
        part.as_str().map(str::to_owned).or_else(at)
    });
    let part = part.map_or(String::new(), |part| format!(" ({part})"));
    format!("{name}{more}{part}")
}

/// Whether the elements of the level `outer` hold those of `inner`.
fn holds(outer: &str, inner: &str) -> bool {
    inner
        .strip_prefix(outer)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn level_title(level: &str) -> String {
    match level.strip_suffix("/*") {
        None => "document".into(),
        Some("") => "top level".into(),
        Some(array) => format!("{}[]", array.rsplit('/').next().unwrap_or(array)),
    }
}

fn row_count(n: u64) -> String {
    format!("{} {}", count(n), if n == 1 { "row" } else { "rows" })
}

/// `n` with a comma between each three digits.
fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

fn population_calendar(calendar: Calendar) -> (&'static str, &'static str, &'static str) {
    match calendar {
        Calendar::Month => ("Months", "months", "month"),
        Calendar::Day => ("Days", "days", "day"),
        Calendar::Week { .. } => ("Weeks", "weeks", "week"),
        Calendar::Quarter => ("Quarters", "quarters", "quarter"),
        Calendar::Custom => ("Periods", "periods", "period"),
    }
}
