//! Gather every fault of a recipe that does not follow from another one.
//!
//! A check that fails marks what it failed on as broken. What relies on something broken
//! is left unchecked: a wrong type in a feature would otherwise be reported again for
//! each column that uses the feature.
use super::{
    Check, CheckStatus, STAGES,
    check_document::FORMAT_VERSION,
    declarations::{self, key_path},
    expressions::{boolean, children, expression_type},
};
use crate::model::*;
use std::collections::BTreeSet;

/// How many further places a fault names before it only counts them.
const PLACES: usize = 5;

/// What the rest of a recipe cannot rely on.
#[derive(Debug, Default)]
pub(crate) struct Broken {
    /// Sources, populations, relationships, features and outputs.
    pub(crate) ids: BTreeSet<String>,
    /// Fields, as their source and name.
    pub(crate) fields: BTreeSet<(String, String)>,
    /// Columns and allocations of an output's lines, as the output and their name.
    pub(crate) columns: BTreeSet<(String, String)>,
    /// Measures and computed columns of an output's groups.
    pub(crate) groups: BTreeSet<(String, String)>,
    /// Set when the recipe is not what its document says, because a part that could not
    /// be read was replaced or left out.
    pub(crate) repaired: bool,
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.into(), b.into())
}

/// Where an expression runs, which decides what a reference to the output's own columns
/// reads.
#[derive(Clone, Copy)]
pub(super) enum Place<'a> {
    /// Outside an output, or in a column, which reads none of them.
    Alone,
    Line(&'a Output),
    Group(&'a Output),
}

struct Found {
    /// The check that found it, as its place in [`STAGES`].
    stage: usize,
    fault: Error,
    /// What a repeat of this fault would be a repeat of: a name that is not declared, or
    /// a feature that does not fit where it is used. None for a fault of its own.
    cause: Option<String>,
    /// The other places it was found.
    also: Vec<String>,
}

pub(super) struct Faults<'a> {
    recipe: &'a Recipe,
    broken: Broken,
    /// The check that is running, as its place in [`STAGES`].
    stage: usize,
    found: Vec<Found>,
    /// The checks that left something out.
    incomplete: BTreeSet<usize>,
}

impl<'a> Faults<'a> {
    /// Run every check on `recipe`, which [`expand`](super::expand) has prepared.
    pub(super) fn of(recipe: &'a Recipe, broken: Broken) -> Self {
        let mut faults = Faults {
            recipe,
            broken,
            stage: 0,
            found: Vec::new(),
            incomplete: BTreeSet::new(),
        };
        for (stage, (_, _, check)) in STAGES.iter().enumerate() {
            faults.stage = stage;
            check(recipe, &mut faults);
            // Another version can give every word after it another meaning.
            if recipe.format_version != FORMAT_VERSION {
                faults.incomplete.extend(1..STAGES.len());
                break;
            }
        }
        // Nothing is left out without a fault to blame, or it would pass unchecked.
        debug_assert!(
            faults.broken.repaired || faults.incomplete.is_empty() || !faults.found.is_empty()
        );
        faults
    }

    /// Record a failure as a fault of `subject`. True when there was none.
    pub(super) fn check<T>(&mut self, subject: &str, result: Result<T>) -> bool {
        self.value(subject, result).is_some()
    }
    /// The same, keeping the value of a success.
    pub(super) fn value<T>(&mut self, subject: &str, result: Result<T>) -> Option<T> {
        let fault = match result {
            Ok(value) => return Some(value),
            Err(fault) => fault,
        };
        self.fail(subject, fault);
        None
    }
    pub(super) fn fail(&mut self, subject: &str, fault: Error) {
        let cause = (fault.code == "MISSING_REFERENCE").then(|| fault.message.clone());
        self.record(subject, fault, cause);
    }
    fn record(&mut self, subject: &str, mut fault: Error, cause: Option<String>) {
        if fault.subject.is_none() {
            fault.subject = Some(subject.into());
        }
        let place = fault.subject.clone().unwrap_or_default();
        let repeat = self.found.iter_mut().find(|known| {
            known.fault.code == fault.code
                && known.fault.message == fault.message
                && (known.fault.subject == fault.subject
                    || (cause.is_some() && known.cause == cause))
        });
        let Some(known) = repeat else {
            self.found.push(Found {
                stage: self.stage,
                fault: fault.with_check(STAGES[self.stage].0),
                cause,
                also: Vec::new(),
            });
            return;
        };
        if known.fault.subject.as_ref() != Some(&place) && !known.also.contains(&place) {
            known.also.push(place);
        }
        if known.stage != self.stage {
            self.leaves_out();
        }
    }

    /// Nothing that relies on the declaration `id` is checked from here on.
    pub(super) fn breaks(&mut self, id: &str) {
        self.broken.ids.insert(id.into());
    }
    pub(super) fn breaks_field(&mut self, source: &str, name: &str) {
        self.broken.fields.insert(pair(source, name));
    }
    pub(super) fn breaks_column(&mut self, out: &Output, name: &str) {
        self.broken.columns.insert(pair(&out.id, name));
    }
    pub(super) fn breaks_group(&mut self, out: &Output, name: &str) {
        self.broken.groups.insert(pair(&out.id, name));
    }

    /// Whether the declaration `id` is broken, in which case this check leaves out what
    /// relies on it.
    pub(super) fn relies_on(&mut self, id: &str) -> bool {
        self.left_out(self.broken.ids.contains(id))
    }
    /// The same for a field, also one that a population has from its recipients or an
    /// output from its columns.
    pub(super) fn relies_on_field(&mut self, source: &str, name: &str) -> bool {
        self.left_out(self.field_is_broken(source, name))
    }
    /// The same for a column or allocation of an output's lines.
    pub(super) fn relies_on_column(&mut self, out: &Output, name: &str) -> bool {
        self.left_out(self.broken.columns.contains(&pair(&out.id, name)))
    }
    /// The same for a measure or computed column.
    pub(super) fn relies_on_group(&mut self, out: &Output, name: &str) -> bool {
        self.left_out(self.broken.groups.contains(&pair(&out.id, name)))
    }
    /// The same for the name of a field of `source` that may follow other lookups.
    pub(super) fn relies_on_key(&mut self, source: &str, name: &str) -> bool {
        let recipe = self.recipe;
        let (path, terminal) = key_path(recipe, source, name);
        let broken = path.iter().any(|id| self.broken.ids.contains(*id));
        let end = path
            .last()
            .and_then(|id| recipe.relationship(id))
            .map_or(source, |rel| &rel.to);
        self.left_out(broken || self.field_is_broken(end, terminal))
    }
    /// The same for a recipe with parts that could not be read.
    pub(super) fn relies_on_document(&mut self) -> bool {
        self.left_out(self.broken.repaired)
    }
    /// The same for what has a fault that says it is declared wrongly, such as a
    /// relationship with an unknown key field.
    pub(super) fn relies_on_sound(&mut self, subject: &str) -> bool {
        let faulty = |known: &Found| known.fault.subject.as_deref() == Some(subject);
        self.left_out(self.found.iter().any(faulty))
    }
    fn left_out(&mut self, broken: bool) -> bool {
        if broken {
            self.leaves_out();
        }
        broken
    }
    fn leaves_out(&mut self) {
        self.incomplete.insert(self.stage);
    }

    fn field_is_broken(&self, source: &str, name: &str) -> bool {
        let broken = &self.broken;
        let named = pair(source, name);
        if broken.ids.contains(source) || broken.fields.contains(&named) {
            return true;
        }
        if let Some(out) = self.recipe.output(source) {
            return if out.aggregates.is_empty() {
                broken.columns.contains(&named)
            } else {
                self.group_is_broken(out, name)
            };
        }
        self.recipe.population(source).is_some_and(|p| {
            broken.ids.contains(&p.recipients) || broken.fields.contains(&pair(&p.recipients, name))
        })
    }

    /// Whether a group key, measure or computed column is broken.
    fn group_is_broken(&self, out: &Output, name: &str) -> bool {
        let named = pair(&out.id, name);
        self.broken.groups.contains(&named)
            || (out.group_by.iter().any(|key| key == name)
                && (self.broken.columns.contains(&named)
                    || !out.columns.iter().any(|c| c.name == name)))
    }

    /// Whether `id` is broken, or is not declared in the last check, which runs when
    /// every name has been looked up.
    fn id_is_broken<T>(&self, id: &str, declared: Option<T>) -> bool {
        self.broken.ids.contains(id) || (self.stage + 1 == STAGES.len() && declared.is_none())
    }

    /// Whether `e` reads something broken. `seen` holds the features already followed.
    fn reads_broken(&self, e: &Expr, place: Place, seen: &mut BTreeSet<&'a str>) -> bool {
        let recipe = self.recipe;
        match e {
            Expr::Field {
                source,
                field,
                path,
            } => match place {
                Place::Line(out) if out.id == *source => {
                    self.broken.columns.contains(&pair(source, field))
                }
                Place::Group(out) if out.id == *source => self.group_is_broken(out, field),
                _ => {
                    let declared = declarations::field(recipe, source, field);
                    self.id_is_broken(source, declared.ok())
                        || self.field_is_broken(source, field)
                        || path
                            .iter()
                            .any(|id| self.id_is_broken(id, recipe.relationship(id)))
                }
            },
            Expr::Feature { id } => {
                let feature = recipe.feature(id);
                self.id_is_broken(id, feature)
                    || feature.is_some_and(|f| {
                        seen.insert(&f.id) && self.reads_broken(&f.expr, Place::Alone, seen)
                    })
            }
            Expr::Aggregate {
                relationship,
                field,
                expr,
                filter,
                ..
            } => {
                let rel = recipe.relationship(relationship);
                // Its parts read the detail records, and not the output's own columns.
                self.id_is_broken(relationship, rel)
                    || rel.is_some_and(|rel| match field {
                        Some(field) => self.field_is_broken(&rel.to, field),
                        None => self.broken.ids.contains(&rel.to),
                    })
                    || expr
                        .iter()
                        .chain(filter)
                        .any(|e| self.reads_broken(e, Place::Alone, seen))
            }
            _ => children(e)
                .into_iter()
                .any(|e| self.reads_broken(e, place, seen)),
        }
    }

    /// Check `e`, and where that fails record the faults of its innermost parts that fail
    /// by themselves, so that two mistakes in one expression are both reported. True when
    /// `e` was checked and has no fault.
    pub(super) fn expression(
        &mut self,
        subject: &str,
        e: &Expr,
        place: Place,
        check: &dyn Fn(&Expr) -> Result<()>,
    ) -> bool {
        if self.reads_broken(e, place, &mut BTreeSet::new()) {
            self.leaves_out();
            self.parts(subject, e, place, check);
            return false;
        }
        let Err(fault) = check(e) else { return true };
        if !self.parts(subject, e, place, check) {
            return false;
        }
        match e {
            Expr::Feature { id } if self.recipe.feature(id).is_some() => {
                // A feature's own fault is found where features are checked.
                if expression_type(e, self.recipe).is_err() {
                    self.leaves_out();
                } else {
                    self.record(subject, fault, Some(id.clone()));
                }
            }
            _ => self.fail(subject, fault),
        }
        false
    }
    /// The same for an expression that must be Boolean, which `type_of` types.
    pub(super) fn predicate(
        &mut self,
        subject: &str,
        e: &Expr,
        place: Place,
        type_of: &dyn Fn(&Expr) -> Result<Option<Type>>,
    ) -> bool {
        self.expression(subject, e, place, &|e| type_of(e).map(drop))
            && self.check(subject, type_of(e).and_then(boolean))
    }
    /// Check the parts of `e`. True when none has a fault.
    fn parts(
        &mut self,
        subject: &str,
        e: &Expr,
        place: Place,
        check: &dyn Fn(&Expr) -> Result<()>,
    ) -> bool {
        // The parts of an aggregate read other records than the aggregate does.
        if matches!(e, Expr::Aggregate { .. }) {
            return true;
        }
        let mut sound = true;
        for part in children(e) {
            sound &= self.expression(subject, part, place, check);
        }
        sound
    }

    /// The result of each check, with its faults under the first of them.
    pub(super) fn into_checks(self) -> Vec<Check> {
        let mut stages: Vec<Vec<Error>> = STAGES.iter().map(|_| Vec::new()).collect();
        for found in self.found {
            let mut fault = found.fault;
            if !found.also.is_empty() {
                let shown = &found.also[..found.also.len().min(PLACES)];
                fault.message += &format!("; also at {}", shown.join(", "));
                if found.also.len() > PLACES {
                    fault.message += &format!(" and {} more", found.also.len() - PLACES);
                }
            }
            stages[found.stage].push(fault.completed());
        }
        let incomplete = self.incomplete;
        stages
            .into_iter()
            .zip(STAGES)
            .enumerate()
            .map(|(stage, (faults, (id, coverage, _)))| {
                let diagnostic = Error::first_of(faults);
                let (status, coverage) = match (&diagnostic, incomplete.contains(&stage)) {
                    (Some(_), _) => (CheckStatus::Failed, coverage),
                    (None, true) => (
                        CheckStatus::NotRun,
                        "incomplete; leaves out what relies on a declaration that has a fault",
                    ),
                    (None, false) => (CheckStatus::Passed, coverage),
                };
                Check {
                    id: id.into(),
                    status,
                    coverage: coverage.into(),
                    diagnostic,
                }
            })
            .collect()
    }
}

/// One member of each cycle that following `next` from `nodes` returns to: the one that
/// is met again first.
pub(super) fn cycles<'a>(
    nodes: impl Iterator<Item = &'a str>,
    next: &dyn Fn(&'a str) -> Vec<&'a str>,
) -> Vec<&'a str> {
    struct Walk<'a> {
        active: BTreeSet<&'a str>,
        done: BTreeSet<&'a str>,
        met: Vec<&'a str>,
    }
    fn visit<'a>(id: &'a str, walk: &mut Walk<'a>, next: &dyn Fn(&'a str) -> Vec<&'a str>) {
        if walk.done.contains(id) {
            return;
        }
        if !walk.active.insert(id) {
            if !walk.met.contains(&id) {
                walk.met.push(id);
            }
            return;
        }
        for id in next(id) {
            visit(id, walk, next);
        }
        walk.active.remove(id);
        walk.done.insert(id);
    }
    let mut walk = Walk {
        active: BTreeSet::new(),
        done: BTreeSet::new(),
        met: Vec::new(),
    };
    for id in nodes {
        visit(id, &mut walk, next);
    }
    walk.met
}
