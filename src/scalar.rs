//! Exact Decimal128 values with per-value scale (up to 38 significant digits).
//! Intermediate coefficients never use binary floats.
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use std::{cmp::Ordering, fmt};

/// Maximum significant decimal digits (and maximum fractional scale) supported
/// by the Decimal128 exact representation.
pub const MAX_PRECISION: u8 = 38;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Decimal {
    pub coefficient: i128,
    pub scale: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rounding {
    HalfEven,
    TowardZero,
    Ceiling,
    AwayFromZero,
}

/// Divide `coefficient` by a positive `divisor` using the declared rounding mode.
pub(crate) fn div_round(coefficient: &BigInt, divisor: &BigInt, rounding: Rounding) -> BigInt {
    let mut quotient = coefficient / divisor;
    let remainder = (coefficient % divisor).abs();
    if remainder.is_zero() {
        return quotient;
    }
    match rounding {
        Rounding::TowardZero => {}
        Rounding::HalfEven => {
            let twice = &remainder * 2;
            if twice > *divisor || (twice == *divisor && !(&quotient % BigInt::from(2)).is_zero()) {
                quotient += if coefficient.is_negative() { -1 } else { 1 };
            }
        }
        Rounding::Ceiling => {
            if coefficient.is_positive() {
                quotient += 1;
            }
        }
        Rounding::AwayFromZero => {
            quotient += if coefficient.is_negative() { -1 } else { 1 };
        }
    }
    quotient
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarError {
    pub message: String,
    pub overflow: bool,
}
impl ScalarError {
    pub fn is_overflow(&self) -> bool {
        self.overflow
    }
}
impl fmt::Display for ScalarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ScalarError {}

fn malformed(message: &str) -> ScalarError {
    ScalarError {
        message: message.into(),
        overflow: false,
    }
}
fn overflow(message: &str) -> ScalarError {
    ScalarError {
        message: message.into(),
        overflow: true,
    }
}
fn power(scale: u8) -> BigInt {
    BigInt::from(10).pow(u32::from(scale))
}

fn fixed_parts(text: &str) -> Result<(bool, &str, &str), ScalarError> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(value) => (true, value),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (integer, fraction) = match unsigned.split_once('.') {
        Some((_, "")) => return Err(malformed("malformed decimal")),
        Some(parts) => parts,
        None => (unsigned, ""),
    };
    if integer.is_empty()
        || !integer.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(malformed("malformed decimal"));
    }
    let limit = usize::from(MAX_PRECISION);
    if fraction.len() > limit {
        return Err(overflow("decimal scale exceeds maximum of 38"));
    }
    let integer = integer.trim_start_matches('0');
    // With no significant integer digit, scale already bounds precision.
    if integer.len() > limit - fraction.len() {
        return Err(overflow("decimal exceeds maximum precision of 38 digits"));
    }
    Ok((negative, integer, fraction))
}

impl Decimal {
    /// Construct a validated exact decimal from an arbitrary-precision coefficient
    /// and scale, rejecting scales above 38 or magnitudes with more than 38 digits.
    pub fn from_big(coefficient: BigInt, scale: u8) -> Result<Self, ScalarError> {
        if scale > MAX_PRECISION {
            return Err(overflow("decimal scale exceeds maximum of 38"));
        }
        if coefficient.abs() >= power(MAX_PRECISION) {
            return Err(overflow("decimal exceeds maximum precision of 38 digits"));
        }
        Ok(Self {
            coefficient: coefficient
                .to_i128()
                .ok_or_else(|| overflow("decimal exceeds maximum precision of 38 digits"))?,
            scale,
        })
    }

    /// Parse fixed-point decimal text keeping its written fractional scale
    /// (including trailing fractional zeros); exponents and surrounding
    /// whitespace are rejected.
    pub fn parse(text: &str) -> Result<Self, ScalarError> {
        let (negative, integer, fraction) = fixed_parts(text)?;
        // At most 38 digits, so every intermediate coefficient fits in i128.
        let coefficient = integer
            .bytes()
            .chain(fraction.bytes())
            .fold(0, |coefficient, digit| {
                coefficient * 10 + i128::from(digit - b'0')
            });
        Ok(Self {
            coefficient: if negative { -coefficient } else { coefficient },
            scale: fraction.len() as u8,
        })
    }

    pub(crate) fn validate_fixed_text(text: &str) -> Result<(), ScalarError> {
        fixed_parts(text).map(|_| ())
    }

    fn valid(self) -> Result<(), ScalarError> {
        Self::from_big(BigInt::from(self.coefficient), self.scale).map(|_| ())
    }

    /// Number of integer digits in `|self|` (0 when `|self| < 1`).
    pub fn int_digits(self) -> u8 {
        let abs = self.coefficient.unsigned_abs();
        if abs == 0 {
            return 0;
        }
        let digits = abs.to_string().len();
        digits.saturating_sub(usize::from(self.scale)) as u8
    }

    /// Value-normalized text with trailing fractional zeros stripped, so equal
    /// mathematical decimals (`10.5`, `10.50`, `10.500`) produce the same key.
    pub fn canonical_key_text(self) -> String {
        if self.coefficient == 0 {
            return "0".into();
        }
        let mut coefficient = self.coefficient;
        let mut scale = self.scale;
        while scale > 0 && coefficient % 10 == 0 {
            coefficient /= 10;
            scale -= 1;
        }
        Self { coefficient, scale }.to_string()
    }

    /// Exact comparison by mathematical value, never overflowing.
    pub fn cmp_value(self, other: Self) -> Ordering {
        let s = self.scale.max(other.scale);
        let left = BigInt::from(self.coefficient) * power(s - self.scale);
        let right = BigInt::from(other.coefficient) * power(s - other.scale);
        left.cmp(&right)
    }

    fn add_sub(self, other: Self, subtract: bool) -> Result<Self, ScalarError> {
        self.valid()?;
        other.valid()?;
        let out_scale = self.scale.max(other.scale);
        let left = BigInt::from(self.coefficient) * power(out_scale - self.scale);
        let right = BigInt::from(other.coefficient) * power(out_scale - other.scale);
        Self::from_big(
            if subtract { left - right } else { left + right },
            out_scale,
        )
    }

    pub fn checked_add(self, other: Self) -> Result<Self, ScalarError> {
        self.add_sub(other, false)
    }

    pub fn checked_sub(self, other: Self) -> Result<Self, ScalarError> {
        self.add_sub(other, true)
    }

    pub fn checked_mul(self, other: Self) -> Result<Self, ScalarError> {
        self.valid()?;
        other.valid()?;
        let out_scale = self
            .scale
            .checked_add(other.scale)
            .filter(|&s| s <= MAX_PRECISION)
            .ok_or_else(|| overflow("decimal product scale exceeds maximum of 38"))?;
        Self::from_big(
            BigInt::from(self.coefficient) * BigInt::from(other.coefficient),
            out_scale,
        )
    }

    pub fn quantize(self, scale: u8, rounding: Rounding) -> Result<Self, ScalarError> {
        self.valid()?;
        if scale > MAX_PRECISION {
            return Err(overflow("decimal scale exceeds maximum of 38"));
        }
        let coefficient = BigInt::from(self.coefficient);
        if scale >= self.scale {
            return Self::from_big(coefficient * power(scale - self.scale), scale);
        }
        let divisor = power(self.scale - scale);
        let quotient = div_round(&coefficient, &divisor, rounding);
        Self::from_big(quotient, scale)
    }
}

/// Value-normalized key representation for identities, lookups, uniqueness
/// checks and group keys. Returns `None` if any key component is null.
/// Decimals normalize trailing fractional zeros so `10.5` and `10.50` match.
pub(crate) fn canonical_key<'a>(
    values: impl IntoIterator<Item = &'a crate::model::Value>,
) -> Option<String> {
    use crate::model::Value;
    let mut normalized = Vec::new();
    for v in values {
        match v {
            Value::Null => return None,
            Value::Decimal { value } => {
                let text = Decimal::parse(value)
                    .map(Decimal::canonical_key_text)
                    .unwrap_or_else(|_| value.clone());
                normalized.push(Value::Decimal { value: text });
            }
            other => normalized.push(other.clone()),
        }
    }
    Some(serde_json::to_string(&normalized).expect("values serialize"))
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.coefficient.unsigned_abs().to_string();
        if self.coefficient < 0 {
            f.write_str("-")?;
        }
        if self.scale == 0 {
            return f.write_str(&digits);
        }
        let padded = format!("{:0>width$}", digits, width = usize::from(self.scale) + 1);
        let split = padded.len() - usize::from(self.scale);
        write!(f, "{}.{}", &padded[..split], &padded[split..])
    }
}

#[cfg(test)]
mod canonical_key_tests {
    use super::canonical_key;
    use crate::model::Value;

    fn decimal(text: &str) -> Value {
        Value::Decimal { value: text.into() }
    }

    #[test]
    fn unparseable_decimal_key_is_an_error_without_its_text() {
        for bad in ["abcq", "1.2.3q", "1e5q", "--1q", ""] {
            let error = canonical_key([&decimal(bad)])
                .expect_err("an unparseable decimal must not become a key");
            let shown = format!("{error:?}");
            assert!(bad.is_empty() || !shown.contains(bad), "{shown}");
            assert!(canonical_key([&Value::String { value: "x".into() }, &decimal(bad)]).is_err());
        }
    }

    #[test]
    fn equal_decimals_share_a_key_and_nulls_have_none() {
        let a = canonical_key([&decimal("1.50")]).unwrap();
        let b = canonical_key([&decimal("1.5")]).unwrap();
        assert!(a.is_some());
        assert_eq!(a, b);
        assert_ne!(a, canonical_key([&decimal("1.51")]).unwrap());
        assert_eq!(
            canonical_key([&decimal("1.5"), &Value::Null]).unwrap(),
            None
        );
    }

    /// Run: cargo test --release --lib council_bench_canonical_key -- --ignored --nocapture
    #[test]
    #[ignore]
    fn council_bench_canonical_key() {
        let keys: Vec<[Value; 3]> = (0..1_000_000u64)
            .map(|i| {
                [
                    Value::String {
                        value: format!("customer-{:06}", i % 50_000),
                    },
                    decimal(&format!("{}.{:02}00", i % 9_973, i % 100)),
                    Value::Int64 {
                        value: (i % 12).to_string(),
                    },
                ]
            })
            .collect();
        let decimals: Vec<Value> = (0..1_000_000u64)
            .map(|i| decimal(&format!("-{}.{:06}", i * 31, i % 1_000_000)))
            .collect();
        let mut mixed = f64::INFINITY;
        let mut single = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = keys
                .iter()
                .map(|k| canonical_key(k.iter()).unwrap().unwrap().len())
                .sum();
            mixed = mixed.min(started.elapsed().as_secs_f64() * 1000.0);
            let started = std::time::Instant::now();
            total += decimals
                .iter()
                .map(|d| canonical_key([d]).unwrap().unwrap().len())
                .sum::<usize>();
            single = single.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH canonical_key_mixed_1m {mixed:.3} ms");
        println!("COUNCIL_BENCH canonical_key_decimal_1m {single:.3} ms");
    }
}
