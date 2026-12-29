//! Calculate an expression for many lines at once. An operation without a loop of its own
//! is left to `crate::eval`, for one line after another, so both give the same.
use crate::columns::calculate::{
    Arithmetic, Calculated, Comparison, arithmetic, both, choose, compare, divide, either, is_null,
    is_true, logic, not, quantize, to_decimal,
};
use crate::columns::{At, Building, Cell, Nulls, Vector};
use crate::model::*;
use std::collections::BTreeMap;
use std::sync::Arc;

/// What an expression comes to for some lines.
#[derive(Debug, Clone)]
pub(in crate::engine) struct Found {
    pub(in crate::engine) values: Vector,
    /// The lines it fails for, whose values mean nothing. None when there are none.
    pub(in crate::engine) failed: Nulls,
}

impl Found {
    pub(super) fn sure(values: Vector) -> Self {
        Self {
            values,
            failed: None,
        }
    }

    /// The values, when it fails for none of the lines but those that `left_out` marks.
    pub(super) fn unless(self, left_out: &Nulls) -> Option<Vector> {
        let mut failed = self.failed.iter().flatten().enumerate();
        let is_left_out = |line: usize| left_out.as_ref().is_some_and(|marks| marks[line]);
        let sure = failed.all(|(line, failed)| !failed || is_left_out(line));
        sure.then_some(self.values)
    }
}

/// Gives the values of the field of a source that is read through a path.
pub(super) type ReadField<'e> = &'e dyn Fn(&str, &str, &[String]) -> Option<Vector>;

/// Lines to calculate expressions for. What gives `None` has values of types that no column
/// holds together.
pub(super) struct Expressions<'e, 'a> {
    pub(super) rows: usize,
    pub(super) features: &'e BTreeMap<&'a str, &'a Expr>,
    pub(super) field: ReadField<'e>,
    /// Gives the totals over details that a node of an expression stands for.
    pub(super) total: &'e dyn Fn(&'a Expr) -> Option<Found>,
}

impl<'a> Expressions<'_, 'a> {
    pub(super) fn evaluate(&self, expr: &'a Expr) -> Option<Found> {
        use Expr::*;
        match expr {
            Field {
                source,
                field,
                path,
            } => Some(Found::sure((self.field)(source, field, path)?)),
            Literal { value } => {
                let value = crate::validation::canonical_value(value).ok()?;
                Some(Found::sure(Vector::one(Cell::of(&value)?)?))
            }
            Feature { id } => self.evaluate(self.features.get(id.as_str())?),
            Aggregate { .. } => (self.total)(expr),
            Coalesce { values } => self.coalesce(expr, values),
            Case {
                condition,
                then,
                otherwise,
            } => self.case(expr, condition, then, otherwise),
            Add { left, right } => self.arithmetic(expr, Arithmetic::Add, left, right),
            Subtract { left, right } => self.arithmetic(expr, Arithmetic::Subtract, left, right),
            Multiply { left, right } => self.arithmetic(expr, Arithmetic::Multiply, left, right),
            Equal { left, right } => self.compare(expr, Comparison::Equal, left, right),
            Less { left, right } => self.compare(expr, Comparison::Less, left, right),
            LessEqual { left, right } => self.compare(expr, Comparison::LessEqual, left, right),
            And { left, right } => self.of_two(expr, left, right, |a, b, n| logic(false, a, b, n)),
            Or { left, right } => self.of_two(expr, left, right, |a, b, n| logic(true, a, b, n)),
            Not { expr: of } => self.of_one(expr, of, not),
            IsNull { expr: of } => self.of_one(expr, of, is_null),
            Divide {
                left,
                right,
                scale,
                rounding,
                on_zero,
            } => self.of_two(expr, left, right, |a, b, rows| {
                divide(a, b, rows, (*scale, *rounding), *on_zero == OnZero::Null)
            }),
            Quantize {
                expr: of,
                scale,
                rounding,
            } => self.of_one(expr, of, |values, rows| {
                quantize(values, rows, *scale, *rounding)
            }),
            Cast {
                expr: of,
                data_type: Type::Decimal,
            } => self.of_one(expr, of, to_decimal),
            _ => self.by_line(expr),
        }
    }

    fn arithmetic(
        &self,
        expr: &'a Expr,
        how: Arithmetic,
        left: &'a Expr,
        right: &'a Expr,
    ) -> Option<Found> {
        self.of_two(expr, left, right, |a, b, rows| arithmetic(how, a, b, rows))
    }

    fn compare(
        &self,
        expr: &'a Expr,
        how: Comparison,
        left: &'a Expr,
        right: &'a Expr,
    ) -> Option<Found> {
        self.of_two(expr, left, right, |a, b, rows| compare(how, a, b, rows))
    }

    /// `expr`, which `calculate` gives of the values of its one operand.
    fn of_one(
        &self,
        expr: &'a Expr,
        operand: &'a Expr,
        calculate: impl Fn(&Vector, usize) -> Option<Calculated>,
    ) -> Option<Found> {
        let Found { values, failed } = self.evaluate(operand)?;
        let one = values.is_one();
        match calculate(&values, if one { 1 } else { self.rows }) {
            Some(calculated) => Some(self.found(calculated, one, failed)),
            None => self.by_line(expr),
        }
    }

    /// `expr`, which `calculate` gives of the values of its two operands.
    fn of_two(
        &self,
        expr: &'a Expr,
        left: &'a Expr,
        right: &'a Expr,
        calculate: impl Fn(&Vector, &Vector, usize) -> Option<Calculated>,
    ) -> Option<Found> {
        let (left, right) = (self.evaluate(left)?, self.evaluate(right)?);
        let one = left.values.is_one() && right.values.is_one();
        let rows = if one { 1 } else { self.rows };
        match calculate(&left.values, &right.values, rows) {
            Some(calculated) => {
                let failed = either(left.failed, right.failed);
                Some(self.found(calculated, one, failed))
            }
            None => self.by_line(expr),
        }
    }

    /// What was calculated for every line, or once for all when `one`. The operands had
    /// `failed` already.
    fn found(&self, mut calculated: Calculated, one: bool, failed: Nulls) -> Found {
        let own = calculated.failed.take();
        let own = if one {
            own.map(|_| vec![true; self.rows])
        } else {
            own
        };
        let mut values = Vector::of(calculated.column());
        if one {
            values.at = At::One(0);
        }
        Found {
            values,
            failed: either(failed, own),
        }
    }

    /// The first of `values` that is not missing. A later one counts, and can fail, only
    /// where those before it are missing.
    fn coalesce(&self, expr: &'a Expr, values: &'a [Expr]) -> Option<Found> {
        let Some((first, rest)) = values.split_first() else {
            return self.by_line(expr);
        };
        let mut found = self.evaluate(first)?;
        for next in rest {
            let Some(missing) = found.values.nulls(self.rows) else {
                break;
            };
            let next = self.evaluate(next)?;
            let failed = next.failed.and_then(|failed| both(&missing, &failed));
            let present: Vec<bool> = missing.iter().map(|missing| !missing).collect();
            found = Found {
                values: choose(&present, &found.values, &next.values)?,
                failed: either(found.failed, failed),
            };
        }
        Some(found)
    }

    /// `then` where the condition is true, and `otherwise` elsewhere. Each can fail only
    /// where it is taken.
    fn case(
        &self,
        expr: &'a Expr,
        condition: &'a Expr,
        then: &'a Expr,
        otherwise: &'a Expr,
    ) -> Option<Found> {
        let condition = self.evaluate(condition)?;
        let Some(take) = is_true(&condition.values, self.rows) else {
            return self.by_line(expr);
        };
        let (then, otherwise) = (self.evaluate(then)?, self.evaluate(otherwise)?);
        let leave: Vec<bool> = take.iter().map(|take| !take).collect();
        let failed = either(
            then.failed.and_then(|failed| both(&take, &failed)),
            otherwise.failed.and_then(|failed| both(&leave, &failed)),
        );
        Some(Found {
            values: choose(&take, &then.values, &otherwise.values)?,
            failed: either(condition.failed, failed),
        })
    }

    /// Calculate `expr` for one line after another.
    fn by_line(&self, expr: &'a Expr) -> Option<Found> {
        let mut read = Read::default();
        self.read(expr, &mut read)?;
        let fields = read.fields.iter().map(|(_, values)| values);
        let one = fields
            .chain(read.totals.iter().map(|(_, found)| &found.values))
            .all(Vector::is_one)
            && read.totals.iter().all(|(_, found)| found.failed.is_none());
        let mut building = Building::default();
        let mut failed: Nulls = None;
        for row in 0..if one { 1 } else { self.rows } {
            let value = crate::eval::eval_bound(
                expr,
                &|id| self.features.get(id).copied(),
                &mut |source: &str, field: &str, path: &[String]| {
                    let found = read
                        .fields
                        .iter()
                        .find(|(of, _)| *of == (source, field, path));
                    let (_, values) = found.expect("the fields of the expression were read");
                    Ok(values.cell(row).to_value())
                },
                &mut |total| {
                    let found = read.totals.iter().find(|(of, _)| std::ptr::eq(*of, total));
                    let (_, found) = found.expect("the totals of the expression were read");
                    if found.failed.as_ref().is_some_and(|failed| failed[row]) {
                        return Err(Error::new("INTERNAL_ERROR", Phase::Aggregate, "failed"));
                    }
                    Ok(found.values.cell(row).to_value())
                },
            );
            match value {
                Ok(value) => building.push(Cell::of(&value)?)?,
                Err(_) => {
                    building.push(Cell::Null)?;
                    failed.get_or_insert_with(|| vec![false; self.rows])[row] = true;
                }
            }
        }
        let mut values = Vector::of(Arc::new(building.finish()));
        if one {
            values.at = At::One(0);
            failed = failed.map(|_| vec![true; self.rows]);
        }
        Some(Found { values, failed })
    }

    /// Read every field and total that `expr` can use.
    fn read<'r>(&self, expr: &'a Expr, to: &'r mut Read<'a>) -> Option<&'r mut Read<'a>> {
        match expr {
            Expr::Field {
                source,
                field,
                path,
            } => {
                let name = (source.as_str(), field.as_str(), path.as_slice());
                if !to.fields.iter().any(|(read, _)| *read == name) {
                    let values = (self.field)(source, field, path)?;
                    to.fields.push((name, values));
                }
            }
            Expr::Feature { id } => {
                self.read(self.features.get(id.as_str())?, to)?;
            }
            Expr::Aggregate { .. } => to.totals.push((expr, (self.total)(expr)?)),
            _ => {
                for operand in crate::validation::children(expr) {
                    self.read(operand, to)?;
                }
            }
        }
        Some(to)
    }
}

/// What an expression reads.
#[derive(Default)]
struct Read<'a> {
    fields: Vec<((&'a str, &'a str, &'a [String]), Vector)>,
    totals: Vec<(&'a Expr, Found)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Numbers that look random and are the same in every run.
    struct Random(u64);

    impl Random {
        fn below(&mut self, most: usize) -> usize {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(11);
            ((self.0 >> 33) % most as u64) as usize
        }

        fn one_of<'t>(&mut self, all: &[&'t str]) -> &'t str {
            all[self.below(all.len())]
        }
    }

    const KINDS: [&str; 5] = ["int64", "decimal", "string", "date", "boolean"];

    fn value(random: &mut Random, kind: &str) -> serde_json::Value {
        if random.below(8) == 0 {
            return json!({"kind": "null"});
        }
        let text = match kind {
            "boolean" => return json!({"kind": kind, "value": random.below(2) == 0}),
            "int64" => random.one_of(&[
                "0",
                "1",
                "-3",
                "7",
                "12",
                "4611686018427387904",
                "-9223372036854775808",
            ]),
            "decimal" => random.one_of(&[
                "0",
                "0.00",
                "1.5",
                "1.50",
                "-2.345",
                "12.5",
                "0.05",
                "99999999999999999999999999999999999999",
                "1234567890123456789.12",
            ]),
            "string" => random.one_of(&["", "a", "b", "ab ", "minutes", "ü", "12", "1.5"]),
            _ => random.one_of(&["2024-02-29", "2024-03-01", "1999-12-31"]),
        };
        json!({"kind": kind, "value": text})
    }

    /// An expression of `kind` whose fields are named for their kind.
    fn expression(random: &mut Random, kind: &str, depth: usize) -> serde_json::Value {
        if depth == 0 || random.below(6) == 0 {
            if random.below(3) == 0 {
                return json!({"op": "literal", "value": value(random, kind)});
            }
            let field = format!("{kind}{}", random.below(3));
            return json!({"op": "field", "source": "s", "field": field, "path": []});
        }
        let choice = random.below(8);
        let mut of = |kind: &str| expression(random, kind, depth - 1);
        match (choice, kind) {
            (0, _) => json!({"op": "case", "condition": of("boolean"), "then": of(kind),
                "otherwise": of(kind)}),
            (1, _) => json!({"op": "coalesce", "values": [of(kind), of(kind), of(kind)]}),
            (2 | 3, "int64" | "decimal") => {
                json!({"op": "add", "left": of(kind), "right": of(kind)})
            }
            (4, "int64" | "decimal") => {
                json!({"op": "subtract", "left": of(kind), "right": of(kind)})
            }
            (5, "int64" | "decimal") => {
                json!({"op": "multiply", "left": of(kind), "right": of(kind)})
            }
            (_, "int64") => {
                json!({"op": "cast", "data_type": {"kind": "int64"}, "expr": of("string")})
            }
            (6, "decimal") => {
                let (left, right) = match random.below(2) {
                    0 => ("int64", "int64"),
                    _ => ("decimal", "decimal"),
                };
                let mut of = |kind: &str| expression(random, kind, depth - 1);
                let (left, right) = (of(left), of(right));
                json!({"op": "divide", "left": left, "right": right,
                    "scale": random.below(5), "rounding": random.one_of(&["half_even", "ceiling", "half_away_from_zero"]),
                    "on_zero": random.one_of(&["null", "error"])})
            }
            (_, "decimal") => match random.below(2) {
                0 => {
                    let expr = expression(random, "int64", depth - 1);
                    json!({"op": "cast", "data_type": {"kind": "decimal"}, "expr": expr})
                }
                _ => {
                    let expr = expression(random, "decimal", depth - 1);
                    json!({"op": "quantize", "expr": expr, "scale": random.below(4),
                        "rounding": random.one_of(&["half_even", "toward_zero", "away_from_zero",
                            "half_away_from_zero"])})
                }
            },
            (2..=4, "string") => json!({"op": "join_text", "values": [of("string"), of("string")],
                "separator": "-"}),
            (_, "string") => json!({"op": "upper", "expr": of("string")}),
            (_, "date") => json!({"op": "add_days", "expr": of("date"), "days": of("int64")}),
            (2, _) => json!({"op": "and", "left": of("boolean"), "right": of("boolean")}),
            (3, _) => json!({"op": "or", "left": of("boolean"), "right": of("boolean")}),
            (4, _) => json!({"op": "not", "expr": of("boolean")}),
            (5, _) => {
                let kind = random.one_of(&KINDS);
                json!({"op": "is_null", "expr": expression(random, kind, depth - 1)})
            }
            _ => {
                let kind = random.one_of(&KINDS);
                let op = random.one_of(&["equal", "less", "less_equal"]);
                let left = expression(random, kind, depth - 1);
                json!({"op": op, "left": left, "right": expression(random, kind, depth - 1)})
            }
        }
    }

    #[test]
    fn many_lines_at_once_give_what_one_line_after_another_gives() {
        let mut random = Random(17);
        let features = BTreeMap::new();
        let (mut whole, mut failures) = (0, 0);
        for round in 0..6000 {
            let rows = random.below(9) + 1;
            let mut fields: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for kind in KINDS {
                for nth in 0..3 {
                    let values = (0..rows).map(|_| value(&mut random, kind));
                    let values = values.map(|v| serde_json::from_value(v).unwrap());
                    fields.insert(format!("{kind}{nth}"), values.collect());
                }
            }
            let vectors: BTreeMap<&str, Vector> = fields
                .iter()
                .map(|(name, values)| {
                    let mut building = Building::default();
                    for value in values {
                        building.push(Cell::of(value).unwrap()).unwrap();
                    }
                    let vector = Vector::of(Arc::new(building.finish()));
                    // Some are read through a lookup.
                    let vector = match name.ends_with('2') {
                        true => vector.pick(&Arc::new((0..rows as u32).rev().collect())),
                        false => vector,
                    };
                    (name.as_str(), vector)
                })
                .collect();
            let kind = random.one_of(&KINDS);
            let written = expression(&mut random, kind, 4);
            let expr: Expr = serde_json::from_value(written.clone()).unwrap();
            let lines = Expressions {
                rows,
                features: &features,
                field: &|_, field, _| vectors.get(field).cloned(),
                total: &|_| None,
            };
            let Some(found) = lines.evaluate(&expr) else {
                continue;
            };
            whole += 1;
            for row in 0..rows {
                let expected = crate::eval::eval_bound(
                    &expr,
                    &|_| None,
                    &mut |_: &str, field: &str, _: &[String]| {
                        let at = if field.ends_with('2') {
                            rows - 1 - row
                        } else {
                            row
                        };
                        Ok(fields[field][at].clone())
                    },
                    &mut |_| unreachable!("there are no totals"),
                );
                let failed = found.failed.as_ref().is_some_and(|failed| failed[row]);
                match expected {
                    Ok(value) => {
                        assert!(!failed, "round {round}: {value:?} of {written}");
                        assert_eq!(found.values.cell(row).to_value(), value, "{written}");
                    }
                    Err(error) => {
                        failures += 1;
                        assert!(failed, "round {round}: {error:?} of {written}");
                    }
                }
            }
        }
        assert!(whole > 5900 && failures > 1000, "{whole} {failures}");
    }

    #[test]
    fn halves_are_rounded_alike_at_once_and_line_by_line() {
        let half = |digits: usize| format!("{}.5", "9".repeat(digits));
        // Half or a quarter of these is often an exact half at some scale. The numbers take
        // 64 bits, 128 bits and more.
        let mut texts: Vec<String> = ["0.125", "0.121", "0.135", "2.5", "0.05", "7", "0"]
            .map(String::from)
            .into();
        texts.extend([half(17), half(18), half(37), "9".repeat(38)]);
        let negative: Vec<String> = texts.iter().map(|text| format!("-{text}")).collect();
        texts.extend(negative);
        let decimal = |text: &str| -> Value {
            serde_json::from_value(json!({"kind": "decimal", "value": text})).unwrap()
        };
        let modes = [
            "half_even",
            "toward_zero",
            "ceiling",
            "away_from_zero",
            "half_away_from_zero",
        ];
        let features = BTreeMap::new();
        let field = json!({"op": "field", "source": "s", "field": "f", "path": []});
        let mut failures = 0;
        // A column of small numbers takes another way than one with a wide number in it.
        for texts in texts.iter().map(std::slice::from_ref).chain([&texts[..]]) {
            let values: Vec<Value> = texts.iter().map(|text| decimal(text)).collect();
            let mut building = Building::default();
            for value in &values {
                building.push(Cell::of(value).unwrap()).unwrap();
            }
            let vector = Vector::of(Arc::new(building.finish()));
            for (mode, scale) in modes
                .iter()
                .flat_map(|mode| [0, 1, 2, 18].map(|s| (mode, s)))
            {
                let by = |divisor: &str| {
                    json!({"op": "divide", "left": field, "scale": scale, "rounding": mode,
                        "right": {"op": "literal", "value": {"kind": "decimal", "value": divisor}},
                        "on_zero": "error"})
                };
                let rounded =
                    json!({"op": "quantize", "expr": field, "scale": scale, "rounding": mode});
                for written in [rounded, by("2"), by("-2"), by("4"), by("0.3")] {
                    let expr: Expr = serde_json::from_value(written.clone()).unwrap();
                    let lines = Expressions {
                        rows: values.len(),
                        features: &features,
                        field: &|_, _, _| Some(vector.clone()),
                        total: &|_| None,
                    };
                    let found = lines.evaluate(&expr).unwrap();
                    for (row, text) in texts.iter().enumerate() {
                        let expected = crate::eval::eval_bound(
                            &expr,
                            &|_| None,
                            &mut |_: &str, _: &str, _: &[String]| Ok(values[row].clone()),
                            &mut |_| unreachable!("there are no totals"),
                        );
                        let failed = found.failed.as_ref().is_some_and(|failed| failed[row]);
                        assert_eq!(failed, expected.is_err(), "{text} in {written}");
                        failures += usize::from(failed);
                        if let Ok(expected) = expected {
                            let value = found.values.cell(row).to_value();
                            assert_eq!(value, expected, "{text} in {written}");
                        }
                    }
                }
            }
        }
        assert!(failures > 0, "none was too wide");
    }
}
