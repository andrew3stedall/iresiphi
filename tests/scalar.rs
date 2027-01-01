//! Exact scalar language, exercised only through public seams (`eval`,
//! `validate`, `ExecutionContext::run`).
use iresiphi::{
    ExecutionContext,
    eval::eval,
    model::*,
    scalar::Rounding,
    validation::{Report, validate},
};
use std::{collections::BTreeMap, sync::atomic::AtomicBool};

#[test]
fn fixed_decimal_parse_keeps_coefficient_scale_and_error_precedence() {
    use iresiphi::scalar::Decimal;

    for (text, coefficient, scale) in [
        ("+0001.050".to_owned(), 1050, 3),
        (format!("-000{}", "9".repeat(38)), -(10_i128.pow(38) - 1), 0),
        (format!("-0.{}1", "0".repeat(37)), -1, 38),
        (format!("0.{}", "0".repeat(38)), 0, 38),
    ] {
        assert_eq!(
            Decimal::parse(&text).unwrap(),
            Decimal { coefficient, scale }
        );
    }
    for (text, reason) in [
        (format!("0.{}x", "0".repeat(39)), "malformed decimal"),
        (
            format!("1.{}", "0".repeat(39)),
            "decimal scale exceeds maximum of 38",
        ),
        (
            format!("1.{}", "0".repeat(38)),
            "decimal exceeds maximum precision of 38 digits",
        ),
    ] {
        assert_eq!(Decimal::parse(&text).unwrap_err().message, reason);
    }
}

fn recipe() -> Recipe {
    serde_json::from_str(r#"{"format_version":"0.1","name":"scalar","sources":[{"id":"lines","identity":["id"],"grain":["id"],"projection":{"fields":{"id":{"path":"/id","data_type":{"kind":"string"}}}}}],"outputs":[{"id":"review","anchor":"lines","columns":[{"name":"id","expr":{"op":"field","source":"lines","field":"id"}}]}]}"#).unwrap()
}
fn b(e: Expr) -> Box<Expr> {
    Box::new(e)
}
fn lit(value: Value) -> Expr {
    Expr::Literal { value }
}
fn dec(value: &str) -> Expr {
    lit(dv(value))
}
fn dv(value: &str) -> Value {
    Value::Decimal {
        value: value.into(),
    }
}
fn int(value: &str) -> Expr {
    lit(iv(value))
}
fn iv(value: &str) -> Value {
    Value::Int64 {
        value: value.into(),
    }
}
fn s(value: &str) -> Expr {
    lit(sv(value))
}
fn sv(value: &str) -> Value {
    Value::String {
        value: value.into(),
    }
}
fn date(value: &str) -> Expr {
    lit(Value::Date {
        value: value.into(),
    })
}
fn boolean(value: Option<bool>) -> Expr {
    lit(bool_value(value))
}
fn bool_value(value: Option<bool>) -> Value {
    value
        .map(|value| Value::Boolean { value })
        .unwrap_or(Value::Null)
}
fn null() -> Expr {
    lit(Value::Null)
}
fn add(l: Expr, r: Expr) -> Expr {
    Expr::Add {
        left: b(l),
        right: b(r),
    }
}
fn sub(l: Expr, r: Expr) -> Expr {
    Expr::Subtract {
        left: b(l),
        right: b(r),
    }
}
fn mul(l: Expr, r: Expr) -> Expr {
    Expr::Multiply {
        left: b(l),
        right: b(r),
    }
}
fn eq(l: Expr, r: Expr) -> Expr {
    Expr::Equal {
        left: b(l),
        right: b(r),
    }
}
fn lt(l: Expr, r: Expr) -> Expr {
    Expr::Less {
        left: b(l),
        right: b(r),
    }
}
fn le(l: Expr, r: Expr) -> Expr {
    Expr::LessEqual {
        left: b(l),
        right: b(r),
    }
}
fn quantize(e: Expr, scale: u8, rounding: Rounding) -> Expr {
    Expr::Quantize {
        expr: b(e),
        scale,
        rounding,
    }
}
fn cast(e: Expr, data_type: Type) -> Expr {
    Expr::Cast {
        expr: b(e),
        data_type,
    }
}
fn run(e: &Expr) -> Result<Value> {
    eval(e, &recipe(), &mut |_, _, _| panic!("no source access"))
}
fn ok(e: &Expr) -> Value {
    run(e).unwrap_or_else(|error| panic!("{error:?}"))
}
fn code(e: &Expr) -> String {
    run(e).expect_err("expression must fail").code
}
/// Place an expression in a feature and return the first static diagnostic code.
fn static_code(e: Expr) -> Option<String> {
    let mut r = recipe();
    r.features.push(Feature {
        id: "probe".into(),
        expr: e,
    });
    first_error(&validate(&r))
}
fn first_error(report: &Report) -> Option<String> {
    let code = report
        .checks
        .iter()
        .find_map(|c| c.diagnostic.as_ref().map(|d| d.code.clone()));
    assert_eq!(report.valid, code.is_none(), "{report:?}");
    code
}

#[test]
fn decision6_invoice_examples_multiply_exactly_then_quantize_half_even() {
    // 2.0000 * 50.000000 keeps full product scale (10).
    let product = mul(dec("2.0000"), dec("50.000000"));
    assert_eq!(ok(&product), dv("100.0000000000"));
    let expected = quantize(product, 2, Rounding::HalfEven);
    assert_eq!(ok(&expected), dv("100.00"));
    assert_eq!(ok(&sub(dec("110"), expected)), dv("10.00"));
    let expected = quantize(mul(dec("1"), dec("45")), 2, Rounding::HalfEven);
    assert_eq!(ok(&expected), dv("45.00"));
    assert_eq!(ok(&sub(dec("50"), expected)), dv("5.00"));
}

#[test]
fn half_even_ties_round_to_even_in_both_signs() {
    for (input, expected) in [
        ("1.005", "1.00"),
        ("1.015", "1.02"),
        ("-1.005", "-1.00"),
        ("-1.015", "-1.02"),
        ("1.0051", "1.01"),
        ("-1.0049", "-1.00"),
        ("2.500", "2.50"),
    ] {
        let e = quantize(dec(input), 2, Rounding::HalfEven);
        assert_eq!(ok(&e), dv(expected), "{input}");
    }
    for (input, expected) in [("2.5", "2"), ("3.5", "4"), ("-2.5", "-2"), ("-3.5", "-4")] {
        let e = quantize(dec(input), 0, Rounding::HalfEven);
        assert_eq!(ok(&e), dv(expected), "{input}");
    }
}

#[test]
fn toward_zero_truncates_in_both_signs() {
    for (input, expected) in [
        ("1.019", "1.01"),
        ("-1.019", "-1.01"),
        ("-1.999", "-1.99"),
        ("0.009", "0.00"),
        ("-0.009", "0.00"),
    ] {
        let e = quantize(dec(input), 2, Rounding::TowardZero);
        assert_eq!(ok(&e), dv(expected), "{input}");
    }
}

#[test]
fn ceiling_and_away_from_zero_quantize_in_both_signs() {
    for (input, scale, ceiling, away) in [
        ("2.0", 0, "2", "2"),
        ("2.1", 0, "3", "3"),
        ("0.1", 0, "1", "1"),
        ("0.0", 0, "0", "0"),
        ("-0.0", 0, "0", "0"),
        ("-0.1", 0, "0", "-1"),
        ("-2.0", 0, "-2", "-2"),
        ("-2.1", 0, "-2", "-3"),
        ("-2.9", 0, "-2", "-3"),
        ("1.001", 2, "1.01", "1.01"),
        ("1.000", 2, "1.00", "1.00"),
        ("0.001", 2, "0.01", "0.01"),
        ("0.000", 2, "0.00", "0.00"),
        ("-0.001", 2, "0.00", "-0.01"),
        ("-1.001", 2, "-1.00", "-1.01"),
        ("-1.999", 2, "-1.99", "-2.00"),
        // Scale widening and equal scale are exact.
        ("2.1", 2, "2.10", "2.10"),
        ("-2.1", 1, "-2.1", "-2.1"),
    ] {
        assert_eq!(
            ok(&quantize(dec(input), scale, Rounding::Ceiling)),
            dv(ceiling),
            "{input}"
        );
        assert_eq!(
            ok(&quantize(dec(input), scale, Rounding::AwayFromZero)),
            dv(away),
            "{input}"
        );
    }
    for mode in [Rounding::Ceiling, Rounding::AwayFromZero] {
        assert_eq!(ok(&quantize(null(), 2, mode)), Value::Null);
    }
}

#[test]
fn half_away_from_zero_moves_only_a_half_or_more() {
    let nines37 = "9".repeat(37);
    let ten37 = format!("1{}", "0".repeat(37));
    for (input, scale, expected) in [
        ("0.125", 2, "0.13"),
        ("0.121", 2, "0.12"),
        ("0.1249", 2, "0.12"),
        ("0.1251", 2, "0.13"),
        ("0.135", 2, "0.14"),
        ("0.5", 0, "1"),
        ("0.4", 0, "0"),
        ("2.1", 2, "2.10"),
        ("0.000", 2, "0.00"),
        (&format!("{nines37}.4"), 0, &nines37),
        (&format!("{nines37}.5"), 0, &ten37),
    ] {
        let rounded = |input: &str| ok(&quantize(dec(input), scale, Rounding::HalfAwayFromZero));
        assert_eq!(rounded(input), dv(expected), "{input}");
        // A credit rounds to the same size as the charge it reverses.
        let negative = match expected.trim_matches(['0', '.']).is_empty() {
            true => expected.into(),
            false => format!("-{expected}"),
        };
        assert_eq!(rounded(&format!("-{input}")), dv(&negative), "-{input}");
    }
    let mode = Rounding::HalfAwayFromZero;
    assert_eq!(ok(&quantize(null(), 2, mode)), Value::Null);
    let widest = "9".repeat(38);
    assert_eq!(
        code(&quantize(dec(&widest), 1, mode)),
        "ARITHMETIC_OVERFLOW"
    );
}

#[test]
fn upward_quantization_checks_38_digit_extremes() {
    // 38-digit extremes: 10^37 - 0.9 = 999...999.1.
    let nines37 = "9".repeat(37);
    let pos = format!("{nines37}.1");
    let neg = format!("-{nines37}.1");
    let ten37 = format!("1{}", "0".repeat(37));
    for mode in [Rounding::Ceiling, Rounding::AwayFromZero] {
        assert_eq!(ok(&quantize(dec(&pos), 0, mode)), dv(&ten37));
    }
    assert_eq!(
        ok(&quantize(dec(&neg), 0, Rounding::Ceiling)),
        dv(&format!("-{nines37}"))
    );
    assert_eq!(
        ok(&quantize(dec(&neg), 0, Rounding::AwayFromZero)),
        dv(&format!("-{ten37}"))
    );
    // Increasing scale of a full-precision value overflows rather than saturating.
    let max38 = "9".repeat(38);
    for mode in [Rounding::Ceiling, Rounding::AwayFromZero] {
        assert_eq!(code(&quantize(dec(&max38), 1, mode)), "ARITHMETIC_OVERFLOW");
    }
    // Smallest representable 38-scale decimal (10^-38) quantized to whole units.
    let tiny = format!("0.{}1", "0".repeat(37));
    let neg_tiny = format!("-{tiny}");
    for mode in [Rounding::Ceiling, Rounding::AwayFromZero] {
        assert_eq!(ok(&quantize(dec(&tiny), 0, mode)), dv("1"));
    }
    assert_eq!(ok(&quantize(dec(&neg_tiny), 0, Rounding::Ceiling)), dv("0"));
    assert_eq!(
        ok(&quantize(dec(&neg_tiny), 0, Rounding::AwayFromZero)),
        dv("-1")
    );
}

#[test]
fn quantization_at_38_digit_extremes_never_saturates_or_wraps() {
    let nines37 = "9".repeat(37);
    let tie = format!("{nines37}.5");
    let ten37 = format!("1{}", "0".repeat(37));
    for (input, expected) in [
        (tie.clone(), ten37.clone()),
        (format!("-{tie}"), format!("-{ten37}")),
    ] {
        let e = quantize(dec(&input), 0, Rounding::HalfEven);
        assert_eq!(ok(&e), dv(&expected));
    }
    let truncated = quantize(dec(&tie), 0, Rounding::TowardZero);
    assert_eq!(ok(&truncated), dv(&nines37));
    let max38 = "9".repeat(38);
    assert_eq!(
        ok(&quantize(dec(&max38), 0, Rounding::HalfEven)),
        dv(&max38)
    );
    // Increasing scale of a full-precision value overflows rather than saturating.
    assert_eq!(
        code(&quantize(dec(&max38), 1, Rounding::HalfEven)),
        "ARITHMETIC_OVERFLOW"
    );
    let smallest = format!("0.{}1", "0".repeat(36));
    assert_eq!(
        ok(&quantize(dec(&smallest), 38, Rounding::HalfEven)),
        dv(&format!("0.{}10", "0".repeat(36)))
    );
}

#[test]
fn decimal_add_subtract_multiply_keep_exact_scales_and_fail_past_38_digits() {
    // scale=max(2,4)=4
    assert_eq!(ok(&add(dec("999.99"), dec("999.9999"))), dv("1999.9899"));
    assert_eq!(ok(&sub(dec("-999.99"), dec("999.9999"))), dv("-1999.9899"));
    // Binary floating point would give 0.30000000000000004.
    assert_eq!(ok(&add(dec("0.1"), dec("0.2"))), dv("0.3"));
    let nines37 = "9".repeat(37);
    assert_eq!(
        ok(&add(dec(&nines37), dec(&nines37))),
        dv(&format!("1{}8", "9".repeat(36)))
    );
    let nines19 = "9".repeat(19);
    assert_eq!(
        ok(&mul(dec(&nines19), dec(&format!("-{nines19}")))),
        dv("-99999999999999999980000000000000000001")
    );
    assert_eq!(ok(&mul(dec("-1.5"), dec("0.25"))), dv("-0.375"));
    // Overflow past Decimal128's 38-digit or scale-38 ceiling fails with ARITHMETIC_OVERFLOW.
    let max38 = "9".repeat(38);
    let nines20 = "9".repeat(20);
    let tiny20 = format!("0.{}1", "0".repeat(19));
    for e in [
        add(dec(&max38), dec("1")),
        sub(dec(&format!("-{max38}")), dec("1")),
        mul(dec(&nines20), dec(&nines20)),
        mul(dec(&tiny20), dec(&tiny20)),
    ] {
        assert_eq!(code(&e), "ARITHMETIC_OVERFLOW");
    }
}

#[test]
fn quantize_scale_bounds_are_0_to_38() {
    assert_eq!(
        static_code(quantize(dec("1"), 39, Rounding::HalfEven)).as_deref(),
        Some("INVALID_TYPE")
    );
    let tiny = format!("0.{}", "9".repeat(38));
    assert_eq!(ok(&dec(&tiny)), dv(&tiny));
    assert_eq!(ok(&dec("7")), dv("7"));
    assert_eq!(static_code(cast(s("1"), Type::Decimal)), None);
    // Literals exceeding 38 digits or scale 38 fail statically with PRECISION_OVERFLOW.
    let over39 = "9".repeat(39);
    assert_eq!(
        static_code(dec(&over39)).as_deref(),
        Some("PRECISION_OVERFLOW")
    );
    let over_scale = format!("0.{}1", "0".repeat(38));
    assert_eq!(
        static_code(dec(&over_scale)).as_deref(),
        Some("PRECISION_OVERFLOW")
    );
}

#[test]
fn decimal_literals_reject_nan_infinity_exponents_and_overflow() {
    for text in [
        "NaN",
        "nan",
        "inf",
        "Infinity",
        "-Infinity",
        "1e3",
        "1E-2",
        " 1",
        "1 ",
        "",
        ".5",
        "1.",
        "1,000",
        "0x10",
    ] {
        assert_eq!(code(&dec(text)), "INVALID_VALUE", "{text:?}");
        assert_eq!(
            code(&cast(s(text), Type::Decimal)),
            "INVALID_CAST",
            "{text:?}"
        );
    }
    for text in [
        "NaN",
        "inf",
        "1.0",
        "9223372036854775808",
        "-9223372036854775809",
        "",
    ] {
        assert_eq!(code(&int(text)), "INVALID_VALUE", "{text:?}");
    }
    assert_eq!(code(&dec(&"9".repeat(39))), "PRECISION_OVERFLOW");
    assert_eq!(
        code(&dec(&format!("0.{}1", "0".repeat(38)))),
        "PRECISION_OVERFLOW"
    );
}

#[test]
fn literals_evaluate_to_canonical_tagged_text() {
    assert_eq!(ok(&dec("1.5")), dv("1.5"));
    assert_eq!(ok(&dec("1.50")), dv("1.50"));
    assert_eq!(ok(&dec("+007.50")), dv("7.50"));
    assert_eq!(ok(&dec("-0.00")), dv("0.00"));
    assert_eq!(ok(&int("+42")), iv("42"));
    assert_eq!(ok(&int("-0")), iv("0"));
}

#[test]
fn int64_arithmetic_is_checked_and_overflow_fails() {
    let max = i64::MAX.to_string();
    let min = i64::MIN.to_string();
    assert_eq!(ok(&mul(int("6"), int("-7"))), iv("-42"));
    assert_eq!(ok(&sub(int(&max), int(&max))), iv("0"));
    for e in [
        add(int(&max), int("1")),
        sub(int(&min), int("1")),
        mul(int(&max), int("2")),
        mul(int(&min), int("-1")),
    ] {
        assert_eq!(code(&e), "ARITHMETIC_OVERFLOW");
    }
    assert_eq!(
        code(&cast(dec(&"9".repeat(20)), Type::Int64)),
        "ARITHMETIC_OVERFLOW"
    );
}

#[test]
fn three_valued_logic_and_null_comparisons() {
    let values = [Some(true), Some(false), None];
    for l in values {
        for r in values {
            let and = match (l, r) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
            let or = match (l, r) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            };
            let e = Expr::And {
                left: b(boolean(l)),
                right: b(boolean(r)),
            };
            assert_eq!(ok(&e), bool_value(and), "{l:?} AND {r:?}");
            let e = Expr::Or {
                left: b(boolean(l)),
                right: b(boolean(r)),
            };
            assert_eq!(ok(&e), bool_value(or), "{l:?} OR {r:?}");
        }
        assert_eq!(
            ok(&Expr::Not {
                expr: b(boolean(l))
            }),
            bool_value(l.map(|x| !x))
        );
    }
    // `null = null` is unknown, as is any comparison with null.
    assert_eq!(ok(&eq(null(), null())), Value::Null);
    assert_eq!(ok(&eq(dec("1"), null())), Value::Null);
    assert_eq!(ok(&lt(null(), int("1"))), Value::Null);
    assert_eq!(ok(&le(date("2026-11-12"), null())), Value::Null);
    assert_eq!(
        ok(&Expr::IsNull { expr: b(null()) }),
        bool_value(Some(true))
    );
    assert_eq!(
        static_code(Expr::And {
            left: b(int("1")),
            right: b(boolean(Some(true)))
        })
        .as_deref(),
        Some("TYPE_MISMATCH")
    );
}

#[test]
fn empty_string_is_not_null() {
    assert_eq!(
        ok(&Expr::IsNull { expr: b(s("")) }),
        bool_value(Some(false))
    );
    assert_eq!(
        ok(&Expr::Coalesce {
            values: vec![s(""), s("fallback")]
        }),
        sv("")
    );
    assert_eq!(ok(&eq(s(""), s(""))), bool_value(Some(true)));
    assert_eq!(ok(&eq(s(""), null())), Value::Null);
    assert_eq!(ok(&cast(s(""), Type::String)), sv(""));
}

#[test]
fn coalesce_is_explicit_ordered_and_typed() {
    let e = Expr::Coalesce {
        values: vec![null(), dec("2.50"), dec("9")],
    };
    assert_eq!(ok(&e), dv("2.50"));
    assert_eq!(
        ok(&Expr::Coalesce {
            values: vec![null(), null()]
        }),
        Value::Null
    );
    assert_eq!(
        static_code(Expr::Coalesce {
            values: vec![s("1"), int("1")]
        })
        .as_deref(),
        Some("TYPE_MISMATCH")
    );
    assert_eq!(
        static_code(Expr::Coalesce { values: vec![] }).as_deref(),
        Some("INVALID_EXPRESSION")
    );
}

#[test]
fn case_treats_unknown_as_not_true_and_types_both_branches() {
    let case = |condition| Expr::Case {
        condition: b(condition),
        then: b(s("then")),
        otherwise: b(s("otherwise")),
    };
    assert_eq!(ok(&case(boolean(Some(true)))), sv("then"));
    assert_eq!(ok(&case(boolean(Some(false)))), sv("otherwise"));
    assert_eq!(ok(&case(boolean(None))), sv("otherwise"));
    assert_eq!(ok(&case(eq(null(), null()))), sv("otherwise"));
    // An unselected branch is still statically typed.
    let mixed = Expr::Case {
        condition: b(boolean(Some(true))),
        then: b(s("1")),
        otherwise: b(int("1")),
    };
    assert_eq!(code(&mixed), "TYPE_MISMATCH");
    assert_eq!(
        static_code(case(s("true"))).as_deref(),
        Some("TYPE_MISMATCH")
    );
}

#[test]
fn comparisons_require_one_domain_and_compare_decimals_by_value() {
    assert_eq!(ok(&eq(dec("1.0"), dec("1.00"))), bool_value(Some(true)));
    assert_eq!(ok(&lt(dec("-1.01"), dec("-1"))), bool_value(Some(true)));
    assert_eq!(ok(&le(int("5"), int("5"))), bool_value(Some(true)));
    assert_eq!(ok(&lt(s("a"), s("b"))), bool_value(Some(true)));
    assert_eq!(
        ok(&lt(date("2026-11-11"), date("2026-11-12"))),
        bool_value(Some(true))
    );
    assert_eq!(
        ok(&eq(date("2026-11-12"), date("2026-11-12"))),
        bool_value(Some(true))
    );
    assert_eq!(
        ok(&lt(date("2025-12-31"), date("2026-01-01"))),
        bool_value(Some(true))
    );
    for e in [
        eq(s("1"), int("1")),
        eq(s("1"), dec("1")),
        eq(int("1"), dec("1")),
        lt(date("2026-11-12"), s("2026-11-12")),
        eq(boolean(Some(true)), s("true")),
    ] {
        assert_eq!(static_code(e.clone()).as_deref(), Some("TYPE_MISMATCH"));
        assert_eq!(code(&e), "TYPE_MISMATCH");
    }
}

#[test]
fn no_implicit_string_to_number_conversion() {
    for e in [
        add(s("1"), int("1")),
        mul(s("2"), dec("1")),
        sub(int("1"), dec("1")),
        add(date("2026-11-12"), int("1")),
        add(boolean(Some(true)), int("1")),
        add(s("1"), s("1")),
    ] {
        assert_eq!(static_code(e).as_deref(), Some("TYPE_MISMATCH"));
    }
    // Explicit conversion is allowed and exact.
    assert_eq!(
        ok(&add(cast(s("1.25"), Type::Decimal), dec("1"))),
        dv("2.25")
    );
}

#[test]
fn explicit_casts_are_exact_or_fail() {
    assert_eq!(ok(&cast(int("5"), Type::Decimal)), dv("5"));
    assert_eq!(
        code(&cast(s(&"9".repeat(39)), Type::Decimal)),
        "ARITHMETIC_OVERFLOW"
    );
    assert_eq!(ok(&cast(dec("5.00"), Type::Int64)), iv("5"));
    assert_eq!(code(&cast(dec("5.50"), Type::Int64)), "INVALID_CAST");
    assert_eq!(ok(&cast(dec("123.40"), Type::Decimal)), dv("123.40"));
    assert_eq!(ok(&cast(dec("1.50"), Type::String)), sv("1.50"));
    assert_eq!(ok(&cast(int("-7"), Type::String)), sv("-7"));
    assert_eq!(ok(&cast(boolean(Some(false)), Type::String)), sv("false"));
    assert_eq!(
        ok(&cast(date("2026-11-12"), Type::String)),
        sv("2026-11-12")
    );
    assert_eq!(ok(&cast(s("42"), Type::Int64)), iv("42"));
    assert_eq!(code(&cast(s("4.2"), Type::Int64)), "INVALID_CAST");
    assert_eq!(
        ok(&cast(s("2026-11-12"), Type::Date)),
        Value::Date {
            value: "2026-11-12".into()
        }
    );
    assert_eq!(code(&cast(s("12/11/2026"), Type::Date)), "INVALID_CAST");
    assert_eq!(ok(&cast(s("true"), Type::Boolean)), bool_value(Some(true)));
    assert_eq!(code(&cast(s("TRUE"), Type::Boolean)), "INVALID_CAST");
    assert_eq!(ok(&cast(null(), Type::Decimal)), Value::Null);
    for e in [
        cast(boolean(Some(true)), Type::Int64),
        cast(date("2026-11-12"), Type::Decimal),
        cast(int("1"), Type::Date),
        cast(dec("1"), Type::Boolean),
    ] {
        assert_eq!(static_code(e).as_deref(), Some("INVALID_CAST"));
    }
}

#[test]
fn dates_accept_only_iso_calendar_dates() {
    for valid in ["2026-11-12", "2024-02-29", "0001-01-01", "9999-12-31"] {
        assert_eq!(
            ok(&date(valid)),
            Value::Date {
                value: valid.into()
            }
        );
    }
    for invalid in [
        "2026-02-29",
        "2026-13-01",
        "2026-1-05",
        "26-11-12",
        "12/11/2026",
        "2026/11/12",
        "2026-11-12T00:00:00",
        "2026-11-12Z",
        " 2026-11-12",
        "+2026-11-12",
        "-001-01-01",
        "0000-01-01",
        "0000-12-31",
        "10000-01-01",
        "20261112",
        "",
    ] {
        assert_eq!(code(&date(invalid)), "INVALID_VALUE", "{invalid:?}");
    }
}

#[test]
fn null_operands_propagate_through_typed_arithmetic() {
    assert_eq!(ok(&add(null(), dec("1.00"))), Value::Null);
    assert_eq!(ok(&mul(int("2"), null())), Value::Null);
    assert_eq!(ok(&quantize(null(), 2, Rounding::HalfEven)), Value::Null);
    assert_eq!(ok(&cast(null(), Type::Int64)), Value::Null);
}

fn json_run(
    rows: &str,
    fields: serde_json::Value,
    columns: serde_json::Value,
    filter: Option<serde_json::Value>,
) -> iresiphi::RunReport {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("lines.json");
    std::fs::write(&input, rows).unwrap();
    let mut output = serde_json::json!({"id":"review","anchor":"lines","columns":columns});
    if let Some(filter) = filter {
        output["filter"] = filter;
    }
    let recipe = Recipe::from_json(
        &serde_json::json!({"format_version":"0.1","name":"run","sources":[{"id":"lines","identity":["id"],"grain":["id"],"projection":{"array":"","fields":fields}}],"outputs":[output]})
            .to_string(),
    )
    .unwrap();
    let bindings = BTreeMap::from([(
        "lines".into(),
        Binding {
            path: input.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    )]);
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false))
}

#[test]
fn filters_retain_only_true_rows() {
    let fields = serde_json::json!({
        "id":{"path":"/id","data_type":{"kind":"string"}},
        "amount":{"path":"/amount","data_type":{"kind":"decimal"},"nullable":true}
    });
    let threshold = serde_json::json!({"op":"literal","value":{"kind":"decimal","value":"10"}});
    let report = json_run(
        r#"[{"id":"high","amount":"20"},{"id":"unknown","amount":null},{"id":"low","amount":"5"}]"#,
        fields,
        serde_json::json!([{"name":"id","expr":{"op":"field","source":"lines","field":"id"}}]),
        Some(
            serde_json::json!({"op":"less","left":threshold,"right":{"op":"field","source":"lines","field":"amount"}}),
        ),
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let ids: Vec<_> = report.tables["review"]
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(ids, vec![sv("high")]);
}

#[test]
fn billable_weight_and_surcharge_quantize_round_up_end_to_end() {
    let fields = serde_json::json!({
        "id":{"path":"/id","data_type":{"kind":"string"}},
        "actual_lb":{"path":"/actual_lb","data_type":{"kind":"decimal"}},
        "rate":{"path":"/rate","data_type":{"kind":"decimal"}},
        "currency":{"path":"/currency","data_type":{"kind":"string"}}
    });
    let billable = serde_json::json!({
        "op":"quantize",
        "expr":{"op":"field","source":"lines","field":"actual_lb"},
        "scale":0,
        "rounding":"ceiling"
    });
    let surcharge = serde_json::json!({
        "op":"quantize",
        "expr":{"op":"multiply","left":billable,"right":{"op":"field","source":"lines","field":"rate"}},
        "scale":2,
        "rounding":"away_from_zero"
    });
    let columns = serde_json::json!([
        {"name":"id","expr":{"op":"field","source":"lines","field":"id"}},
        {"name":"billable_lb","expr":billable},
        {"name":"charge","expr":surcharge}
    ]);
    let report = json_run(
        r#"[
            {"id":"p1","actual_lb":"2.100","rate":"1.0010","currency":"USD"},
            {"id":"p2","actual_lb":"2.000","rate":"1.5000","currency":"USD"},
            {"id":"p3","actual_lb":"0.001","rate":"0.0010","currency":"USD"}
        ]"#,
        fields,
        columns,
        None,
    );
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );
    let rows = &report.tables["review"];
    assert_eq!(rows.len(), 3);
    // 2.1 lb -> 3 lb; 3 * 1.0010 = 3.0030 -> 3.01
    assert_eq!(rows[0]["billable_lb"], dv("3"));
    assert_eq!(rows[0]["charge"], dv("3.01"));
    // 2.0 lb -> 2 lb; 2 * 1.5000 = 3.0000 -> 3.00
    assert_eq!(rows[1]["billable_lb"], dv("2"));
    assert_eq!(rows[1]["charge"], dv("3.00"));
    // 0.001 lb -> 1 lb; 1 * 0.0010 = 0.0010 -> 0.01
    assert_eq!(rows[2]["billable_lb"], dv("1"));
    assert_eq!(rows[2]["charge"], dv("0.01"));
}

#[test]
fn upward_quantize_overflow_fails_the_run_without_publishing_rows() {
    let fields = serde_json::json!({
        "id":{"path":"/id","data_type":{"kind":"string"}},
        "weight":{"path":"/weight","data_type":{"kind":"decimal"}}
    });
    let columns = serde_json::json!([
        {"name":"billable","expr":{"op":"quantize","expr":{"op":"field","source":"lines","field":"weight"},"scale":1,"rounding":"ceiling"}}
    ]);
    let max38 = "9".repeat(38);
    let report = json_run(
        &format!(r#"[{{"id":"ok","weight":"2.1"}},{{"id":"overflow","weight":"{max38}"}}]"#),
        fields,
        columns,
        None,
    );
    assert_eq!(report.status.as_str(), "failed");
    assert_eq!(report.diagnostics[0].code, "ARITHMETIC_OVERFLOW");
    assert!(report.tables.is_empty());
}

#[test]
fn integer_overflow_fails_the_run_without_publishing_rows() {
    let fields = serde_json::json!({
        "id":{"path":"/id","data_type":{"kind":"string"}},
        "n":{"path":"/n","data_type":{"kind":"int64"}}
    });
    let columns = serde_json::json!([{"name":"next","expr":{"op":"add","left":{"op":"field","source":"lines","field":"n"},"right":{"op":"literal","value":{"kind":"int64","value":"1"}}}}]);
    let report = json_run(
        &format!(r#"[{{"id":"a","n":"1"}},{{"id":"b","n":"{}"}}]"#, i64::MAX),
        fields,
        columns,
        None,
    );
    assert_eq!(report.status.as_str(), "failed");
    assert_eq!(report.diagnostics[0].code, "ARITHMETIC_OVERFLOW");
    assert!(report.tables.is_empty());
}

fn valid_on(d: Expr, from: Expr, to: Expr) -> Expr {
    Expr::ValidOn {
        date: b(d),
        valid_from: b(from),
        valid_to: b(to),
    }
}

fn divide(l: Expr, r: Expr, scale: u8, rounding: Rounding) -> Expr {
    Expr::Divide {
        left: b(l),
        right: b(r),
        scale,
        rounding,
        on_zero: OnZero::Error,
    }
}
fn quotient(l: &str, r: &str, scale: u8, rounding: Rounding) -> Value {
    ok(&divide(dec(l), dec(r), scale, rounding))
}

#[test]
fn division_is_exact_then_rounded_once_to_the_declared_scale() {
    use Rounding::*;
    for (l, r, scale, expected) in [
        ("1", "4", 2, "0.25"),
        ("10", "4", 4, "2.5000"),
        ("1", "3", 4, "0.3333"),
        ("2", "3", 4, "0.6667"),
        ("2", "3", 0, "1"),
        ("1", "3", 38, "0.33333333333333333333333333333333333333"),
        ("1.50", "0.5", 0, "3"),
        ("1.5", "0.500", 3, "3.000"),
        ("0.001", "250", 6, "0.000004"),
        ("100", "0.001", 1, "100000.0"),
        ("-7", "2", 1, "-3.5"),
        ("7", "-2", 1, "-3.5"),
        ("-7", "-2", 1, "3.5"),
        ("0", "-3", 2, "0.00"),
        // Rounding to three places first would reach 1.245 and then 1.24.
        ("1.2451", "1", 2, "1.25"),
        ("1.24499", "1", 2, "1.24"),
    ] {
        assert_eq!(quotient(l, r, scale, HalfEven), dv(expected), "{l} / {r}");
    }
    // Two integers give a decimal, never an integer quotient.
    assert_eq!(ok(&divide(int("7"), int("2"), 2, HalfEven)), dv("3.50"));
    assert_eq!(ok(&divide(int("8"), int("2"), 0, HalfEven)), dv("4"));
    let least = int("-9223372036854775808");
    assert_eq!(
        ok(&divide(least, int("-1"), 0, HalfEven)),
        dv("9223372036854775808")
    );
}

#[test]
fn division_rounds_ties_and_remainders_as_declared() {
    use Rounding::*;
    // A quotient at scale 0: half even, toward zero, ceiling, away from zero, half away
    // from zero.
    for (l, r, expected) in [
        ("1", "2", ["0", "0", "1", "1", "1"]),
        ("3", "2", ["2", "1", "2", "2", "2"]),
        ("5", "2", ["2", "2", "3", "3", "3"]),
        ("-1", "2", ["0", "0", "0", "-1", "-1"]),
        ("-3", "2", ["-2", "-1", "-1", "-2", "-2"]),
        ("3", "-2", ["-2", "-1", "-1", "-2", "-2"]),
        ("-5", "-2", ["2", "2", "3", "3", "3"]),
        ("1", "3", ["0", "0", "1", "1", "0"]),
        ("-1", "3", ["0", "0", "0", "-1", "0"]),
        ("-2", "3", ["-1", "0", "0", "-1", "-1"]),
        ("6", "3", ["2", "2", "2", "2", "2"]),
    ] {
        for (mode, expected) in [
            HalfEven,
            TowardZero,
            Ceiling,
            AwayFromZero,
            HalfAwayFromZero,
        ]
        .into_iter()
        .zip(expected)
        {
            assert_eq!(quotient(l, r, 0, mode), dv(expected), "{l} / {r} {mode:?}");
        }
    }
}

#[test]
fn division_handles_the_whole_decimal_range() {
    use Rounding::*;
    let widest = "9".repeat(38);
    let smallest = format!("0.{}1", "0".repeat(37));
    // The scaled numerator has 76 digits and the quotient has one.
    assert_eq!(
        quotient(&widest, &widest, 37, HalfEven),
        dv(&format!("1.{}", "0".repeat(37)))
    );
    assert_eq!(quotient(&smallest, &smallest, 2, HalfEven), dv("1.00"));
    assert_eq!(
        quotient(&smallest, &widest, 38, AwayFromZero),
        dv(&smallest)
    );
    assert_eq!(
        quotient(&smallest, &widest, 38, HalfEven),
        dv(&format!("0.{}", "0".repeat(38)))
    );
    assert_eq!(
        quotient(&format!("-{widest}"), "1", 0, HalfEven),
        dv(&format!("-{widest}"))
    );
    // The same values give the same quotient through either integer width.
    assert_eq!(
        quotient(&format!("1.{}", "0".repeat(37)), "3", 2, HalfEven),
        dv("0.33")
    );
    for (l, r, scale) in [
        (widest.as_str(), "0.1", 0),
        (widest.as_str(), "1", 1),
        ("1", smallest.as_str(), 1),
        ("1", "1", 38),
    ] {
        assert_eq!(
            code(&divide(dec(l), dec(r), scale, HalfEven)),
            "ARITHMETIC_OVERFLOW",
            "{l} / {r}"
        );
    }
    // Rounding up can carry into a 39th digit.
    let tie = format!("{}.5", "9".repeat(37));
    assert_eq!(
        quotient(&tie, "1", 0, HalfEven),
        dv(&format!("1{}", "0".repeat(37)))
    );
    let carry = divide(dec(&widest), dec("1.0000000000000000001"), 0, Ceiling);
    assert!(matches!(ok(&carry), Value::Decimal { .. }));
}

#[test]
fn dividing_by_zero_fails_or_gives_null_as_declared() {
    let by_zero = |l: Expr, r: Expr, on_zero| Expr::Divide {
        left: b(l),
        right: b(r),
        scale: 2,
        rounding: Rounding::HalfEven,
        on_zero,
    };
    for (l, r) in [
        (dec("1"), dec("0.00")),
        (dec("0"), dec("0")),
        (int("1"), int("0")),
        (int("0"), int("0")),
    ] {
        let fails = by_zero(l.clone(), r.clone(), OnZero::Error);
        assert_eq!(code(&fails), "DIVISION_BY_ZERO");
        assert_eq!(ok(&by_zero(l, r, OnZero::Null)), Value::Null);
    }
    // A missing number is null whatever the other is.
    for on_zero in [OnZero::Error, OnZero::Null] {
        for (l, r) in [
            (null(), dec("0")),
            (dec("1"), null()),
            (null(), null()),
            (null(), int("2")),
        ] {
            assert_eq!(ok(&by_zero(l, r, on_zero)), Value::Null);
        }
    }
    // A branch that is not selected is not calculated.
    let guarded = Expr::Case {
        condition: b(boolean(Some(false))),
        then: b(by_zero(int("1"), int("0"), OnZero::Error)),
        otherwise: b(dec("1")),
    };
    assert_eq!(ok(&guarded), dv("1"));
}

#[test]
fn division_takes_two_integers_or_two_decimals_and_a_scale_up_to_38() {
    let half_even = |l, r, scale| divide(l, r, scale, Rounding::HalfEven);
    for (l, r) in [
        (int("1"), dec("2")),
        (dec("1"), int("2")),
        (s("1"), s("2")),
        (dec("1"), boolean(Some(true))),
        (null(), s("2")),
    ] {
        assert_eq!(
            static_code(half_even(l, r, 2)).as_deref(),
            Some("TYPE_MISMATCH")
        );
    }
    assert_eq!(
        static_code(half_even(dec("1"), dec("2"), 39)).as_deref(),
        Some("INVALID_TYPE")
    );
    for e in [
        half_even(int("1"), int("2"), 38),
        half_even(dec("1"), null(), 0),
        half_even(null(), null(), 0),
    ] {
        assert_eq!(static_code(e), None);
    }
}

#[test]
fn rate_validity_is_inclusive_lower_exclusive_upper_and_open_ended() {
    let on = |d: &str, from: &str, to: Option<&str>| {
        ok(&valid_on(
            date(d),
            date(from),
            to.map(date).unwrap_or_else(null),
        ))
    };
    // A rate ending 2026-11-12 does not apply on that date.
    assert_eq!(
        on("2026-11-12", "2026-01-01", Some("2026-11-12")),
        bool_value(Some(false))
    );
    assert_eq!(
        on("2026-11-11", "2026-01-01", Some("2026-11-12")),
        bool_value(Some(true))
    );
    assert_eq!(
        on("2026-11-12", "2026-11-12", Some("2026-11-13")),
        bool_value(Some(true))
    );
    assert_eq!(
        on("2026-11-11", "2026-11-12", Some("2026-11-13")),
        bool_value(Some(false))
    );
    // A null upper bound is the explicit open-ended interval.
    assert_eq!(on("9999-12-31", "2026-01-01", None), bool_value(Some(true)));
    assert_eq!(
        on("2025-12-31", "2026-01-01", None),
        bool_value(Some(false))
    );
    // An unknown date or lower bound is unknown, not false.
    assert_eq!(
        ok(&valid_on(null(), date("2026-01-01"), null())),
        Value::Null
    );
    assert_eq!(
        ok(&valid_on(date("2026-11-12"), null(), date("2027-01-01"))),
        Value::Null
    );
    assert_eq!(
        code(&valid_on(
            date("2026-11-12"),
            date("2026-11-12"),
            date("2026-11-12")
        )),
        "INVALID_INTERVAL"
    );
    assert_eq!(
        static_code(valid_on(s("2026-11-12"), date("2026-01-01"), null())).as_deref(),
        Some("TYPE_MISMATCH")
    );
}

#[test]
fn case_combines_any_decimal_branches_without_widening() {
    let min_charge = dec("50.0000");
    let computed_small = mul(dec("2.5000"), dec("10.0000")); // 25.00000000
    let computed_large = mul(dec("2.5000"), dec("30.0000")); // 75.00000000

    let take_min = Expr::Case {
        condition: b(lt(computed_small.clone(), min_charge.clone())),
        then: b(min_charge.clone()),
        otherwise: b(computed_small),
    };
    assert_eq!(static_code(take_min.clone()), None);
    assert_eq!(
        iresiphi::validation::expression_type(&take_min, &recipe()).unwrap(),
        Some(Type::Decimal)
    );
    assert_eq!(ok(&take_min), dv("50.0000"));

    let take_computed = Expr::Case {
        condition: b(lt(computed_large.clone(), min_charge.clone())),
        then: b(min_charge),
        otherwise: b(computed_large),
    };
    assert_eq!(ok(&take_computed), dv("75.00000000"));

    // Extreme integer digits and extreme fractional digits can coexist in branches without widening overflow.
    let wide_int = dec(&"9".repeat(38));
    let wide_frac = dec(&format!("0.{}1", "0".repeat(37)));
    let pick_int = Expr::Case {
        condition: b(boolean(Some(true))),
        then: b(wide_int.clone()),
        otherwise: b(wide_frac.clone()),
    };
    assert_eq!(
        iresiphi::validation::expression_type(&pick_int, &recipe()).unwrap(),
        Some(Type::Decimal)
    );
    assert_eq!(ok(&pick_int), dv(&"9".repeat(38)));

    let pick_frac = Expr::Case {
        condition: b(boolean(Some(false))),
        then: b(wide_int),
        otherwise: b(wide_frac),
    };
    assert_eq!(ok(&pick_frac), dv(&format!("0.{}1", "0".repeat(37))));

    // Null branch preserves Type::Decimal.
    let with_null = Expr::Case {
        condition: b(boolean(Some(true))),
        then: b(null()),
        otherwise: b(dec("50.0000")),
    };
    assert_eq!(
        iresiphi::validation::expression_type(&with_null, &recipe()).unwrap(),
        Some(Type::Decimal)
    );
    assert_eq!(ok(&with_null), Value::Null);
}

#[test]
fn coalesce_combines_any_decimal_branches_without_widening() {
    let min_charge = dec("50.0000");
    let computed = mul(dec("2.5000"), dec("10.0000"));
    let first_wins = Expr::Coalesce {
        values: vec![min_charge.clone(), computed.clone()],
    };
    assert_eq!(static_code(first_wins.clone()), None);
    assert_eq!(
        iresiphi::validation::expression_type(&first_wins, &recipe()).unwrap(),
        Some(Type::Decimal)
    );
    assert_eq!(ok(&first_wins), dv("50.0000"));

    let multi = Expr::Coalesce {
        values: vec![null(), dec("12.34"), dec("0.0001"), dec("123456789012")],
    };
    assert_eq!(
        iresiphi::validation::expression_type(&multi, &recipe()).unwrap(),
        Some(Type::Decimal)
    );
    assert_eq!(ok(&multi), dv("12.34"));

    // All-null coalesce still yields null with no type.
    let all_null = Expr::Coalesce {
        values: vec![null(), null()],
    };
    assert_eq!(
        iresiphi::validation::expression_type(&all_null, &recipe()).unwrap(),
        None
    );
    assert_eq!(ok(&all_null), Value::Null);
}

#[test]
fn case_and_coalesce_reject_cross_kind_branches() {
    for mixed in [
        Expr::Case {
            condition: b(boolean(Some(true))),
            then: b(dec("50.0000")),
            otherwise: b(s("50.0000")),
        },
        Expr::Case {
            condition: b(boolean(Some(true))),
            then: b(dec("50.0000")),
            otherwise: b(int("50")),
        },
        Expr::Case {
            condition: b(boolean(Some(true))),
            then: b(dec("50.0000")),
            otherwise: b(date("2026-01-01")),
        },
        Expr::Case {
            condition: b(boolean(Some(true))),
            then: b(dec("50.0000")),
            otherwise: b(boolean(Some(true))),
        },
        Expr::Coalesce {
            values: vec![dec("50.0000"), s("50.0000")],
        },
        Expr::Coalesce {
            values: vec![dec("50.0000"), int("50")],
        },
        Expr::Coalesce {
            values: vec![null(), dec("50.0000"), s("fallback")],
        },
    ] {
        assert_eq!(static_code(mixed.clone()).as_deref(), Some("TYPE_MISMATCH"));
        assert_eq!(code(&mixed), "TYPE_MISMATCH");
    }

    // Comparing wide decimals by value.
    assert_eq!(
        ok(&lt(dec("0.1"), dec(&"1".repeat(38)))),
        bool_value(Some(true))
    );
}

#[test]
fn mixed_scale_case_and_coalesce_execute_with_exact_totals_grouping_and_bundle_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let lines_path = dir.path().join("lines.json");
    let rates_path = dir.path().join("rates.json");
    std::fs::write(
        &lines_path,
        r#"[
            {"id":"L1","lane":"SYD-MEL","weight":"10.0000","floor":"50.0000","override":null,"currency":"AUD"},
            {"id":"L2","lane":"SYD-MEL","weight":"30.0000","floor":"50.0000","override":"80.00","currency":"AUD"}
        ]"#,
    )
    .unwrap();
    std::fs::write(
        &rates_path,
        r#"[{"lane":"SYD-MEL","rate":"2.5000","min_charge":"50.0000","currency":"AUD"}]"#,
    )
    .unwrap();

    let product = serde_json::json!({
        "op": "multiply",
        "left": {"op": "field", "source": "rates", "field": "rate", "path": ["lane_rate"]},
        "right": {"op": "field", "source": "lines", "field": "weight"}
    });
    let min_charge = serde_json::json!({
        "op": "field", "source": "rates", "field": "min_charge", "path": ["lane_rate"]
    });
    let expected = serde_json::json!({
        "op": "case",
        "condition": {"op": "less", "left": product, "right": min_charge},
        "then": min_charge,
        "otherwise": product
    });
    let floor = serde_json::json!({"op": "field", "source": "lines", "field": "floor"});
    let owned_expected = serde_json::json!({
        "op": "case",
        "condition": {"op": "less", "left": product, "right": floor},
        "then": floor,
        "otherwise": product
    });
    let owned_effective = serde_json::json!({
        "op": "coalesce",
        "values": [
            {"op": "field", "source": "lines", "field": "override"},
            owned_expected
        ]
    });
    let recipe_doc = serde_json::json!({
        "format_version": "0.1",
        "name": "freight-min-charge",
        "sources": [
            {
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "array": "",
                    "fields": {
                        "id": {"path": "/id", "data_type": {"kind": "string"}},
                        "lane": {"path": "/lane", "data_type": {"kind": "string"}},
                        "weight": {"path": "/weight", "data_type": {"kind": "decimal"}},
                        "floor": {"path": "/floor", "data_type": {"kind": "decimal"}},
                        "override": {"path": "/override", "data_type": {"kind": "decimal"}, "nullable": true},
                        "currency": {"path": "/currency", "data_type": {"kind": "string"}}
                    }
                }
            },
            {
                "id": "rates",
                "identity": ["lane"],
                "grain": ["lane"],
                "projection": {
                    "array": "",
                    "fields": {
                        "lane": {"path": "/lane", "data_type": {"kind": "string"}},
                        "rate": {"path": "/rate", "data_type": {"kind": "decimal"}},
                        "min_charge": {"path": "/min_charge", "data_type": {"kind": "decimal"}},
                        "currency": {"path": "/currency", "data_type": {"kind": "string"}}
                    }
                }
            }
        ],
        "relationships": [
            {
                "id": "lane_rate",
                "from": "lines",
                "to": "rates",
                "from_keys": ["lane"],
                "to_keys": ["lane"],
                "cardinality": "many_to_one"
            }
        ],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "expected", "expr": expected},
                    {"name": "effective", "expr": owned_effective}
                ]
            },
            {
                "id": "by_currency",
                "anchor": "lines",
                "columns": [
                    {"name": "currency", "expr": {"op": "field", "source": "lines", "field": "currency"}}
                ],
                "group_by": ["currency"],
                "aggregates": [
                    {"name": "expected_total", "function": "sum", "expr": owned_expected},
                    {"name": "effective_total", "function": "sum", "expr": owned_effective}
                ]
            }
        ]
    });
    let recipe: Recipe = serde_json::from_value(recipe_doc).unwrap();
    assert!(validate(&recipe).valid, "{:?}", validate(&recipe));

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "lines".into(),
        Binding {
            path: lines_path.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    );
    bindings.insert(
        "rates".into(),
        Binding {
            path: rates_path.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    );
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    let review = &report.tables["review"];
    let row = |id: &str| {
        review
            .iter()
            .find(|r| r["id"] == sv(id))
            .expect("row present")
    };
    // L1: 2.5000 * 10.0000 = 25.00000000 < min 50.0000 -> 50.0000; override null -> 50.0000
    assert_eq!(row("L1")["expected"], dv("50.0000"));
    assert_eq!(row("L1")["effective"], dv("50.0000"));
    // L2: 2.5000 * 30.0000 = 75.00000000 >= min 50.0000 -> 75.00000000; override -> 80.00
    assert_eq!(row("L2")["expected"], dv("75.00000000"));
    assert_eq!(row("L2")["effective"], dv("80.00"));

    // Review totals sum at the max scale of the values in each column.
    let cols = &report.manifest["totals"]["by_output"]["review"]["columns"];
    assert_eq!(cols["expected"]["population"], "125.00000000");
    assert_eq!(cols["effective"]["population"], "130.0000");

    // Grouped sum sums across mixed scales.
    let grouped = &report.tables["by_currency"];
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0]["expected_total"], dv("125.00000000"));
    assert_eq!(grouped[0]["effective_total"], dv("130.0000"));

    // Bundle write + read_bundle roundtrip preserves exact values and scales.
    let bundle_dir = dir.path().join("bundle");
    let bundled = ExecutionContext::default().run_bundle(
        &recipe,
        &bindings,
        &policy,
        &bundle_dir,
        &AtomicBool::new(false),
    );
    assert_eq!(
        bundled.status.as_str(),
        "succeeded",
        "{:?}",
        bundled.diagnostics
    );
    let read_back = iresiphi::sink::read_bundle(&bundle_dir).unwrap();
    let b_row = |id: &str| {
        read_back["review"]
            .iter()
            .find(|r| r["id"] == sv(id))
            .expect("bundle row present")
    };
    assert_eq!(b_row("L1")["expected"], dv("50.0000"));
    assert_eq!(b_row("L2")["expected"], dv("75.00000000"));
    assert_eq!(b_row("L2")["effective"], dv("80.00"));
}

#[test]
fn coalesce_over_empty_detail_aggregate_sums_across_mixed_scales() {
    let dir = tempfile::tempdir().unwrap();
    let lines_path = dir.path().join("lines.json");
    let detail_path = dir.path().join("detail.json");
    std::fs::write(
        &lines_path,
        r#"[
            {"id":"L1","currency":"AUD"},
            {"id":"L2","currency":"AUD"}
        ]"#,
    )
    .unwrap();
    std::fs::write(
        &detail_path,
        r#"[{"id":"D1","line_id":"L1","amount":"10.0000","currency":"AUD"}]"#,
    )
    .unwrap();

    let min_detail = serde_json::json!({
        "op": "aggregate",
        "relationship": "line_detail",
        "function": "min",
        "field": "amount"
    });
    let fallback = serde_json::json!({
        "op": "literal",
        "value": {"kind": "decimal", "value": "5.00"}
    });
    let charge = serde_json::json!({
        "op": "coalesce",
        "values": [min_detail, fallback]
    });
    let recipe_doc = serde_json::json!({
        "format_version": "0.1",
        "name": "detail-coalesce-widen",
        "sources": [
            {
                "id": "lines",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "array": "",
                    "fields": {
                        "id": {"path": "/id", "data_type": {"kind": "string"}},
                        "currency": {"path": "/currency", "data_type": {"kind": "string"}}
                    }
                }
            },
            {
                "id": "detail",
                "identity": ["id"],
                "grain": ["id"],
                "projection": {
                    "array": "",
                    "fields": {
                        "id": {"path": "/id", "data_type": {"kind": "string"}},
                        "line_id": {"path": "/line_id", "data_type": {"kind": "string"}},
                        "amount": {"path": "/amount", "data_type": {"kind": "decimal"}},
                        "currency": {"path": "/currency", "data_type": {"kind": "string"}}
                    }
                }
            }
        ],
        "relationships": [
            {
                "id": "line_detail",
                "from": "lines",
                "to": "detail",
                "from_keys": ["id"],
                "to_keys": ["line_id"],
                "cardinality": "one_to_many"
            }
        ],
        "outputs": [
            {
                "id": "review",
                "anchor": "lines",
                "columns": [
                    {"name": "id", "expr": {"op": "field", "source": "lines", "field": "id"}},
                    {"name": "charge", "expr": charge}
                ]
            },
            {
                "id": "totals",
                "anchor": "lines",
                "columns": [
                    {"name": "currency", "expr": {"op": "field", "source": "lines", "field": "currency"}}
                ],
                "group_by": ["currency"],
                "aggregates": [
                    {"name": "charge_sum", "function": "sum", "expr": charge}
                ]
            }
        ]
    });
    let recipe: Recipe = serde_json::from_value(recipe_doc).unwrap();
    assert!(validate(&recipe).valid, "{:?}", validate(&recipe));

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "lines".into(),
        Binding {
            path: lines_path.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    );
    bindings.insert(
        "detail".into(),
        Binding {
            path: detail_path.into(),
            adapter: Adapter::Json,
            settings: BTreeMap::new(),
        },
    );
    let policy = Policy {
        allowed_read_roots: vec![dir.path().into()],
        allowed_output_roots: vec![dir.path().into()],
        evidence: iresiphi::model::Evidence::Full,
        ..Policy::default()
    };
    let report =
        ExecutionContext::default().run(&recipe, &bindings, &policy, &AtomicBool::new(false));
    assert_eq!(
        report.status.as_str(),
        "succeeded",
        "{:?}",
        report.diagnostics
    );

    let review = &report.tables["review"];
    let row = |id: &str| {
        review
            .iter()
            .find(|r| r["id"] == sv(id))
            .expect("row present")
    };
    assert_eq!(row("L1")["charge"], dv("10.0000"));
    assert_eq!(row("L2")["charge"], dv("5.00"));

    let cols = &report.manifest["totals"]["by_output"]["review"]["columns"];
    assert_eq!(cols["charge"]["population"], "15.0000");

    assert_eq!(report.tables["totals"][0]["charge_sum"], dv("15.0000"));
}
