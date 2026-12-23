//! Exact Decimal128 values with per-value scale (up to 38 significant digits).
//! Intermediate coefficients never use binary floats.
use crate::model::{Value, ValueRef};
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use smol_str::{SmolStr, SmolStrBuilder};
use std::{
    cmp::Ordering,
    fmt,
    hash::{BuildHasher, Hash, Hasher},
};

/// Maximum significant decimal digits (and maximum fractional scale) supported
/// by the Decimal128 exact representation.
pub const MAX_PRECISION: u8 = 38;
const COEFFICIENT_LIMIT: u128 = 10u128.pow(MAX_PRECISION as u32);
const POWERS_OF_TEN: [i128; MAX_PRECISION as usize + 1] = {
    let mut powers = [1; MAX_PRECISION as usize + 1];
    let mut scale = 1;
    while scale < powers.len() {
        powers[scale] = powers[scale - 1] * 10;
        scale += 1;
    }
    powers
};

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

impl Rounding {
    /// Whether an inexact quotient moves one unit away from zero, given the
    /// truncated quotient's parity, the sign of the exact value, and how its
    /// discarded part compares with one half.
    fn moves_away(self, odd: bool, positive: bool, discarded: Ordering) -> bool {
        match self {
            Self::TowardZero => false,
            Self::HalfEven => {
                discarded == Ordering::Greater || (discarded == Ordering::Equal && odd)
            }
            Self::Ceiling => positive,
            Self::AwayFromZero => true,
        }
    }
}

/// `coefficient` divided by a positive `divisor`, rounded as declared, when
/// both fit an i128.
fn div_round_i128(coefficient: i128, divisor: i128, rounding: Rounding) -> i128 {
    let quotient = coefficient / divisor;
    let remainder = (coefficient % divisor).abs();
    let away = remainder != 0
        && rounding.moves_away(
            quotient % 2 != 0,
            coefficient > 0,
            // Doubling the remainder could exceed i128.
            remainder.cmp(&(divisor - remainder)),
        );
    quotient + i128::from(away) * coefficient.signum()
}

/// Divide `coefficient` by a positive `divisor` using the declared rounding mode.
pub(crate) fn div_round(coefficient: &BigInt, divisor: &BigInt, rounding: Rounding) -> BigInt {
    let mut quotient = coefficient / divisor;
    let remainder = (coefficient % divisor).abs();
    if remainder.is_zero() {
        return quotient;
    }
    let odd = !(&quotient % BigInt::from(2)).is_zero();
    let half = remainder.cmp(&(divisor - &remainder));
    if rounding.moves_away(odd, coefficient.is_positive(), half) {
        quotient += if coefficient.is_negative() { -1 } else { 1 };
    }
    quotient
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarError {
    pub message: String,
    pub overflow: bool,
}
impl ScalarError {
    /// The code of this error where `other` is that of text that is no decimal.
    pub(crate) fn code(&self, other: &'static str) -> &'static str {
        if self.overflow {
            "PRECISION_OVERFLOW"
        } else {
            other
        }
    }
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

/// The text a decimal is kept as: its digits as written, without a plus sign, leading
/// zeros or a minus sign on zero. It accepts what [`Decimal::parse`] does, which
/// leaves out an exponent such as `1e5`.
pub(crate) fn plain_text(text: &str) -> Result<SmolStr, ScalarError> {
    let (negative, integer, fraction) = fixed_parts(text)?;
    let zero = integer.is_empty() && fraction.bytes().all(|b| b == b'0');
    let mut plain = SmolStrBuilder::new();
    if negative && !zero {
        plain.push('-');
    }
    plain.push_str(if integer.is_empty() { "0" } else { integer });
    if !fraction.is_empty() {
        plain.push('.');
        plain.push_str(fraction);
    }
    Ok(plain.finish())
}

/// Whether `text` is a number written with an exponent, such as `1e5` or `-2.5E-3`.
pub(crate) fn has_exponent(text: &str) -> bool {
    text.split_once(['e', 'E']).is_some_and(|(number, power)| {
        let digits = power.strip_prefix(['+', '-']).unwrap_or(power);
        fixed_parts(number).is_ok()
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
    })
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
    /// whitespace are rejected, in source files as in recipes.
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
        if self.scale > MAX_PRECISION {
            return Err(overflow("decimal scale exceeds maximum of 38"));
        }
        if self.coefficient.unsigned_abs() >= COEFFICIENT_LIMIT {
            return Err(overflow("decimal exceeds maximum precision of 38 digits"));
        }
        Ok(())
    }

    fn rescale(self, scale: u8) -> Option<i128> {
        let factor = *POWERS_OF_TEN.get(usize::from(scale - self.scale))?;
        self.coefficient.checked_mul(factor)
    }

    fn from_coefficient(coefficient: Option<i128>, scale: u8) -> Result<Self, ScalarError> {
        let coefficient = coefficient
            .ok_or_else(|| overflow("decimal exceeds maximum precision of 38 digits"))?;
        let value = Self { coefficient, scale };
        value.valid()?;
        Ok(value)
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
        if self.scale == other.scale {
            return self.coefficient.cmp(&other.coefficient);
        }
        let s = self.scale.max(other.scale);
        if let (Some(left), Some(right)) = (self.rescale(s), other.rescale(s)) {
            return left.cmp(&right);
        }
        let left = BigInt::from(self.coefficient) * power(s - self.scale);
        let right = BigInt::from(other.coefficient) * power(s - other.scale);
        left.cmp(&right)
    }

    fn add_sub(self, other: Self, subtract: bool) -> Result<Self, ScalarError> {
        self.valid()?;
        other.valid()?;
        let out_scale = self.scale.max(other.scale);
        if let (Some(left), Some(right)) = (self.rescale(out_scale), other.rescale(out_scale)) {
            let coefficient = if subtract {
                left.checked_sub(right)
            } else {
                left.checked_add(right)
            };
            return Self::from_coefficient(coefficient, out_scale);
        }
        // An intermediate can exceed i128 even when the two terms cancel.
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
        Self::from_coefficient(self.coefficient.checked_mul(other.coefficient), out_scale)
    }

    pub fn quantize(self, scale: u8, rounding: Rounding) -> Result<Self, ScalarError> {
        self.valid()?;
        if scale > MAX_PRECISION {
            return Err(overflow("decimal scale exceeds maximum of 38"));
        }
        if scale >= self.scale {
            return Self::from_coefficient(self.rescale(scale), scale);
        }
        let divisor = POWERS_OF_TEN[usize::from(self.scale - scale)];
        let coefficient = div_round_i128(self.coefficient, divisor, rounding);
        Ok(Self { coefficient, scale })
    }

    /// The exact quotient by a nonzero `divisor`, rounded once to `scale`.
    ///
    /// Scaling the numerator (or the divisor) by a power of ten turns the two
    /// coefficients into one integer division, so no digit is lost before the
    /// rounding.
    pub(crate) fn divide(
        self,
        divisor: Self,
        scale: u8,
        rounding: Rounding,
    ) -> Result<Self, ScalarError> {
        if scale > MAX_PRECISION {
            return Err(overflow("decimal scale exceeds maximum of 38"));
        }
        // self / divisor × 10^scale = coefficients × 10^shift
        let shift = i32::from(scale) + i32::from(divisor.scale) - i32::from(self.scale);
        let places = shift.unsigned_abs() as usize;
        let (above, below) = (self.coefficient, divisor.coefficient);
        let scaled = POWERS_OF_TEN.get(places).and_then(|factor| {
            Some(if shift < 0 {
                (above, below.checked_mul(*factor)?)
            } else {
                (above.checked_mul(*factor)?, below)
            })
        });
        // Validated coefficients are far from i128::MIN, but a product can reach
        // it, and it has no negation.
        let positive = scaled.and_then(|(above, below)| {
            Some((above.checked_mul(below.signum())?, below.checked_abs()?))
        });
        if let Some((above, below)) = positive {
            let quotient = div_round_i128(above, below, rounding);
            return Self::from_coefficient(Some(quotient), scale);
        }
        let factor = BigInt::from(10).pow(shift.unsigned_abs());
        let above = BigInt::from(above) * below.signum();
        let below = BigInt::from(below).abs();
        let quotient = if shift < 0 {
            div_round(&above, &(below * factor), rounding)
        } else {
            div_round(&(above * factor), &below, rounding)
        };
        Self::from_big(quotient, scale)
    }
}

impl From<i64> for Decimal {
    fn from(value: i64) -> Self {
        Self {
            coefficient: value.into(),
            scale: 0,
        }
    }
}

/// Value-normalized key representation for identities, lookups, uniqueness
/// checks and group keys. Returns `None` if any key component is null.
/// Decimals normalize trailing fractional zeros so `10.5` and `10.50` match.
///
/// Every component is checked before a null discards the key, so an
/// unparseable decimal is never hidden by a null in the same key.
pub(crate) fn canonical_key<'a>(
    values: impl IntoIterator<Item = impl Into<ValueRef<'a>>>,
) -> Result<Option<String>, crate::model::Error> {
    let (key, has_null) = key_text(values)?;
    Ok((!has_null).then_some(key))
}

/// What makes a value that is not null different from others when they are counted.
/// Decimals count by their [`decimal_key_parts`], and any other value by itself.
#[derive(PartialEq, Eq, Hash)]
pub(crate) enum DistinctKey<'a> {
    Value(&'a Value),
    Decimal(DecimalKey<'a>),
}

pub(crate) fn distinct_key(value: &Value) -> Result<DistinctKey<'_>, crate::model::Error> {
    let Value::Decimal { value: text } = value else {
        return Ok(DistinctKey::Value(value));
    };
    decimal_key_parts(text)
        .map(DistinctKey::Decimal)
        .map_err(invalid_component)
}

/// Key text in which nulls are ordinary components, as in group keys.
pub(crate) fn key_with_nulls<'a>(
    values: impl IntoIterator<Item = &'a Value>,
) -> Result<String, crate::model::Error> {
    Ok(key_text(values)?.0)
}

/// Add the text [`key_with_nulls`] gives to `key`.
pub(crate) fn write_key_with_nulls<'a>(
    key: &mut String,
    values: impl IntoIterator<Item = &'a Value>,
) -> Result<(), crate::model::Error> {
    write_key(key, values).map(|_| ())
}

/// The text of [`write_key`], and whether a component is null.
fn key_text<'a>(
    values: impl IntoIterator<Item = impl Into<ValueRef<'a>>>,
) -> Result<(String, bool), crate::model::Error> {
    // `serde_json::to_string` starts at the same capacity.
    let mut key = String::with_capacity(128);
    let has_null = write_key(&mut key, values)?;
    Ok((key, has_null))
}

/// Add to `key` the JSON array `serde_json` gives for the values with each decimal
/// replaced by its canonical text, written directly without cloning any value. Gives
/// whether a component is null.
///
/// Values are validated when read, so a decimal that does not parse here is a
/// broken invariant: it fails as `INTERNAL_ERROR` instead of keying on its raw
/// text. The message never contains the value.
fn write_key<'a>(
    key: &mut String,
    values: impl IntoIterator<Item = impl Into<ValueRef<'a>>>,
) -> Result<bool, crate::model::Error> {
    let mut has_null = false;
    key.push('[');
    for (i, value) in values.into_iter().enumerate() {
        if i > 0 {
            key.push(',');
        }
        match value.into() {
            ValueRef::Null => {
                has_null = true;
                key.push_str(r#"{"kind":"null"}"#);
            }
            ValueRef::Boolean(value) => {
                key.push_str(r#"{"kind":"boolean","value":"#);
                key.push_str(if value { "true" } else { "false" });
                key.push('}');
            }
            ValueRef::Int64(value) => push_text(key, r#"{"kind":"int64","value":""#, value),
            ValueRef::String(value) => push_text(key, r#"{"kind":"string","value":""#, value),
            ValueRef::Date(value) => push_text(key, r#"{"kind":"date","value":""#, value),
            ValueRef::Timestamp(value) => push_text(key, r#"{"kind":"timestamp","value":""#, value),
            ValueRef::Decimal(value) => {
                key.push_str(r#"{"kind":"decimal","value":""#);
                push_decimal_key_text(key, value).map_err(invalid_component)?;
                key.push_str(r#""}"#);
            }
        }
    }
    key.push(']');
    Ok(has_null)
}

fn invalid_component(cause: ScalarError) -> crate::model::Error {
    crate::model::Error::new(
        "INTERNAL_ERROR",
        crate::model::Phase::Execution,
        format!("invalid decimal key component: {cause}"),
    )
}

/// A hash that two keys share when [`canonical_key`] gives the same text for both,
/// without writing that text. `None` when a component is null.
pub(crate) fn key_hash(
    hashing: &ahash::RandomState,
    values: &[ValueRef<'_>],
) -> Result<Option<u64>, crate::model::Error> {
    let mut hasher = hashing.build_hasher();
    let mut has_null = false;
    for &value in values {
        std::mem::discriminant(&value).hash(&mut hasher);
        match value {
            ValueRef::Null => has_null = true,
            ValueRef::Boolean(value) => value.hash(&mut hasher),
            ValueRef::Int64(text)
            | ValueRef::String(text)
            | ValueRef::Date(text)
            | ValueRef::Timestamp(text) => {
                text.hash(&mut hasher);
            }
            ValueRef::Decimal(text) => {
                decimal_key_parts(text)
                    .map_err(invalid_component)?
                    .hash(&mut hasher);
            }
        }
    }
    Ok((!has_null).then(|| hasher.finish()))
}

/// Whether [`canonical_key`] gives the same text for both keys, neither with a null.
pub(crate) fn same_key(
    a: &[ValueRef<'_>],
    b: &[ValueRef<'_>],
) -> Result<bool, crate::model::Error> {
    for (a, b) in a.iter().zip(b) {
        if !same_key_value(*a, *b)? {
            return Ok(false);
        }
    }
    Ok(a.len() == b.len())
}

fn same_key_value(a: ValueRef<'_>, b: ValueRef<'_>) -> Result<bool, crate::model::Error> {
    let (ValueRef::Decimal(a_text), ValueRef::Decimal(b_text)) = (a, b) else {
        return Ok(a == b);
    };
    if a_text == b_text {
        return Ok(true);
    }
    let parts = |text| decimal_key_parts(text).map_err(invalid_component);
    Ok(parts(a_text)? == parts(b_text)?)
}

/// Append a JSON object whose prefix includes the string value's opening quote.
fn push_text(key: &mut String, prefix: &str, text: &str) {
    key.push_str(prefix);
    crate::json_string::push_contents(key, text);
    key.push_str(r#""}"#);
}

/// The parts of a decimal's canonical key text. Equal decimals have equal parts.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct DecimalKey<'a> {
    /// Never set for zero.
    negative: bool,
    /// "0" when there are none.
    integer_digits: &'a str,
    /// Without trailing zeros.
    fraction_digits: &'a str,
}

/// The parts of the decimal `text`, borrowed from it.
fn decimal_key_parts(text: &str) -> Result<DecimalKey<'_>, ScalarError> {
    let (negative, integer, fraction) = fixed_parts(text)?;
    let fraction = fraction.trim_end_matches('0');
    if integer.is_empty() {
        return Ok(DecimalKey {
            negative: negative && !fraction.is_empty(),
            integer_digits: "0",
            fraction_digits: fraction,
        });
    }
    Ok(DecimalKey {
        negative,
        integer_digits: integer,
        fraction_digits: fraction,
    })
}

/// Append the text [`Decimal::canonical_key_text`] gives for the decimal
/// `text` parses to, taken from the validated digits without building the
/// coefficient: no sign for zero, no leading integer zeros, and no trailing
/// fractional zeros.
fn push_decimal_key_text(key: &mut String, text: &str) -> Result<(), ScalarError> {
    let parts = decimal_key_parts(text)?;
    if parts.negative {
        key.push('-');
    }
    key.push_str(parts.integer_digits);
    if !parts.fraction_digits.is_empty() {
        key.push('.');
        key.push_str(parts.fraction_digits);
    }
    Ok(())
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.coefficient.unsigned_abs();
        if self.coefficient < 0 {
            f.write_str("-")?;
        }
        if self.scale == 0 {
            return write!(f, "{digits}");
        }
        let places = usize::from(self.scale);
        let unit = POWERS_OF_TEN[places].unsigned_abs();
        write!(f, "{}.{:0places$}", digits / unit, digits % unit)
    }
}

/// Write the decimal that has these digits, the last `scale` of them after the point.
pub(crate) fn write_decimal(
    into: &mut impl fmt::Write,
    negative: bool,
    digits: &str,
    scale: u8,
) -> fmt::Result {
    if negative {
        into.write_str("-")?;
    }
    if scale == 0 {
        return into.write_str(digits);
    }
    let padded = format!("{digits:0>width$}", width = usize::from(scale) + 1);
    let split = padded.len() - usize::from(scale);
    write!(into, "{}.{}", &padded[..split], &padded[split..])
}

#[cfg(test)]
mod canonical_key_tests {
    use super::canonical_key;
    use crate::model::{Value, ValueRef};

    fn decimal(text: &str) -> Value {
        Value::Decimal { value: text.into() }
    }

    #[test]
    fn plain_text_keeps_the_written_digits() {
        let longest = "9".repeat(38);
        let smallest = format!("0.{}1", "0".repeat(37));
        for (text, plain) in [
            ("12.50", "12.50"),
            ("+12.50", "12.50"),
            ("-12.50", "-12.50"),
            ("0012.30", "12.30"),
            ("-0012.30", "-12.30"),
            ("000", "0"),
            ("-0", "0"),
            ("-0.00", "0.00"),
            ("00.05", "0.05"),
            ("-00.05", "-0.05"),
            (&longest, &longest),
            (&smallest, &smallest),
        ] {
            assert_eq!(super::plain_text(text).unwrap(), plain, "{text}");
            assert_eq!(
                super::Decimal::parse(text).unwrap().to_string(),
                plain,
                "{text}"
            );
        }
        let zeros = "0".repeat(38);
        for text in [format!("1{zeros}"), format!("0.{zeros}1")] {
            assert!(
                super::plain_text(&text).unwrap_err().is_overflow(),
                "{text}"
            );
        }
        for text in [
            "", "-", ".", ".5", "5.", "1.2.3", "--5", "+-5", " 5", "1e5", "1,0", "\u{663}",
        ] {
            assert!(
                !super::plain_text(text).unwrap_err().is_overflow(),
                "{text}"
            );
        }
    }

    #[test]
    fn unparseable_decimal_key_is_an_error_without_its_text() {
        for bad in ["abcq", "1.2.3q", "1e5q", "--1q", ""] {
            let error = canonical_key([&decimal(bad)])
                .expect_err("an unparseable decimal must not become a key");
            let shown = format!("{error:?}");
            assert!(bad.is_empty() || !shown.contains(bad), "{shown}");
            assert!(canonical_key([&Value::String { value: "x".into() }, &decimal(bad)]).is_err());
            let key = [ValueRef::Decimal(bad)];
            let hashing = ahash::RandomState::new();
            for error in [
                super::key_hash(&hashing, &key).err(),
                super::same_key(&key, &[ValueRef::Decimal("1")]).err(),
                super::distinct_key(&decimal(bad)).err(),
            ] {
                let error = error.expect("an unparseable decimal must not become a key");
                assert_eq!(error.code, "INTERNAL_ERROR");
                assert_eq!(
                    error.message,
                    "invalid decimal key component: malformed decimal"
                );
            }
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

    #[test]
    fn decimals_are_one_key_when_their_canonical_parts_are_equal() {
        // The parts and the canonical text of each group of equal decimals.
        type Parts = (bool, &'static str, &'static str);
        let groups: [(&[&str], Parts, &str); 9] = [
            (
                &["10.5", "10.50", "+10.500", "010.5"],
                (false, "10", "5"),
                "10.5",
            ),
            (&["0", "-0", "0.00", "-0.00", "+0"], (false, "0", ""), "0"),
            (&["10.05"], (false, "10", "05"), "10.05"),
            (&["1"], (false, "1", ""), "1"),
            (&["-1"], (true, "1", ""), "-1"),
            (&["0.5"], (false, "0", "5"), "0.5"),
            (&["-0.5"], (true, "0", "5"), "-0.5"),
            (&["12", "12.0"], (false, "12", ""), "12"),
            (&["120"], (false, "120", ""), "120"),
        ];
        let hashing = ahash::RandomState::new();
        let hash = |text| {
            super::key_hash(&hashing, &[ValueRef::Decimal(text)])
                .unwrap()
                .expect("a decimal is not null")
        };
        let written = || {
            groups
                .iter()
                .enumerate()
                .flat_map(|(group, (texts, ..))| texts.iter().map(move |text| (group, *text)))
        };
        for (group, a) in written() {
            let (_, parts, canonical) = groups[group];
            let found = super::decimal_key_parts(a).unwrap();
            let found = (found.negative, found.integer_digits, found.fraction_digits);
            assert_eq!(found, parts, "{a}");
            assert_eq!(
                canonical_key([&decimal(a)]).unwrap().unwrap(),
                format!(r#"[{{"kind":"decimal","value":"{canonical}"}}]"#),
                "{a}"
            );
            for (other, b) in written() {
                let equal = group == other;
                assert_eq!(
                    super::same_key(&[ValueRef::Decimal(a)], &[ValueRef::Decimal(b)]).unwrap(),
                    equal,
                    "{a} and {b}"
                );
                assert_eq!(
                    super::distinct_key(&decimal(a)).unwrap()
                        == super::distinct_key(&decimal(b)).unwrap(),
                    equal,
                    "{a} and {b}"
                );
                if equal {
                    assert_eq!(hash(a), hash(b), "{a} and {b}");
                }
            }
        }
    }

    /// A change to `Value`'s serde layout must fail here, not silently change keys.
    #[test]
    fn every_value_variant_keys_as_serde_json_serializes_it() {
        let samples = [
            Value::Null,
            Value::Boolean { value: true },
            Value::Int64 { value: "7".into() },
            Value::String { value: "s".into() },
            decimal("1.50"),
            Value::Date {
                value: "2026-12-06".into(),
            },
            Value::Timestamp {
                value: "2026-12-06T12:34:56.5Z".into(),
            },
        ];
        // An exhaustive match: a new variant does not compile until it is
        // listed here, as a reminder to add a sample above.
        let covered = samples
            .iter()
            .map(|value| match value {
                Value::Null => 0,
                Value::Boolean { .. } => 1,
                Value::Int64 { .. } => 2,
                Value::String { .. } => 3,
                Value::Decimal { .. } => 4,
                Value::Date { .. } => 5,
                Value::Timestamp { .. } => 6,
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(covered.len(), samples.len());
        for value in &samples {
            let alone = std::slice::from_ref(value);
            assert_eq!(super::key_with_nulls(alone).unwrap(), serialized_key(alone));
        }
        assert_eq!(
            super::key_with_nulls(&samples).unwrap(),
            serialized_key(&samples)
        );
    }

    /// The key text before keys were written directly: serialize the values
    /// with each decimal replaced by its canonical text.
    fn serialized_key(values: &[Value]) -> String {
        let normalized: Vec<Value> = values
            .iter()
            .map(|v| match v {
                Value::Decimal { value } => decimal(
                    &super::Decimal::parse(value)
                        .expect("valid decimal")
                        .canonical_key_text(),
                ),
                other => other.clone(),
            })
            .collect();
        serde_json::to_string(&normalized).unwrap()
    }

    #[test]
    fn key_text_matches_serialized_values_byte_for_byte() {
        let mut decimals = vec![
            "9".repeat(38),
            format!("-{}", "9".repeat(38)),
            format!("0.{}", "9".repeat(38)),
            format!("-0.{}0", "0".repeat(37)),
            format!("{}.{}", "1".repeat(19), "0".repeat(19)),
        ];
        for sign in ["", "-", "+"] {
            for integer in ["0", "00", "1", "007", "10", "100", "120", "9876543210"] {
                for fraction in [
                    "", ".0", ".00", ".5", ".50", ".05", ".500", ".123", ".000001",
                ] {
                    decimals.push(format!("{sign}{integer}{fraction}"));
                }
            }
        }
        let others = [
            Value::String {
                value: "plain".into(),
            },
            Value::String {
                value: String::new().into(),
            },
            Value::String {
                value: "quote \" back \\ slash".into(),
            },
            Value::String {
                value: "ctl \u{0}\u{1f}\n\t\r\u{7f} é ✓ 😀 / <>".into(),
            },
            Value::Int64 {
                value: "-42".into(),
            },
            Value::Date {
                value: "2026-12-06".into(),
            },
            Value::Boolean { value: true },
            Value::Boolean { value: false },
        ];
        for text in &decimals {
            for other in &others {
                for values in [
                    vec![decimal(text)],
                    vec![other.clone(), decimal(text), other.clone()],
                ] {
                    let expected = serialized_key(&values);
                    assert_eq!(canonical_key(&values).unwrap(), Some(expected.clone()));
                    assert_eq!(super::key_with_nulls(&values).unwrap(), expected);
                }
                let with_null = [decimal(text), Value::Null, other.clone()];
                assert_eq!(canonical_key(&with_null).unwrap(), None);
                assert_eq!(
                    super::key_with_nulls(&with_null).unwrap(),
                    serialized_key(&with_null)
                );
            }
        }
        assert_eq!(super::key_with_nulls([]).unwrap(), "[]");
        assert_eq!(
            canonical_key(std::iter::empty::<&Value>()).unwrap(),
            Some("[]".into())
        );
    }

    #[test]
    fn key_text_matches_serde_at_every_escape_position() {
        for byte in 0..=0x7f {
            let ch = char::from(byte);
            for padding in 0..32 {
                let values = [
                    Value::String {
                        value: format!("{}{ch}é日😀", "a".repeat(padding)).into(),
                    },
                    Value::String {
                        value: format!("é日😀{ch}{ch}").into(),
                    },
                ];
                assert_eq!(
                    canonical_key(&values).unwrap().unwrap(),
                    serialized_key(&values),
                    "byte {byte:#x} at offset {padding}"
                );
            }
        }
    }

    #[test]
    fn decimal_key_errors_report_the_parse_cause_without_the_value() {
        let precision = "1".repeat(39);
        let scale = format!("0.{}", "0".repeat(39));
        for (text, expected_cause) in [
            ("invalid-input", "malformed decimal"),
            (&precision, "decimal exceeds maximum precision of 38 digits"),
            (&scale, "decimal scale exceeds maximum of 38"),
        ] {
            let values = [Value::Null, decimal(text)];
            for error in [
                canonical_key(&values).unwrap_err(),
                super::key_with_nulls(&values).unwrap_err(),
            ] {
                assert_eq!(error.code, "INTERNAL_ERROR");
                assert_eq!(error.phase, crate::model::Phase::Execution);
                assert!(error.message.contains(expected_cause), "{}", error.message);
                assert!(!error.message.contains(text));
            }
        }
    }

    #[test]
    fn unparseable_decimal_is_an_internal_error_even_beside_a_null() {
        for values in [
            [Value::Null, decimal("abcq")],
            [decimal("1.2.3q"), Value::Null],
        ] {
            let error = canonical_key(&values).unwrap_err();
            assert_eq!(error.code, "INTERNAL_ERROR");
            assert_eq!(
                super::key_with_nulls(&values).unwrap_err().code,
                "INTERNAL_ERROR"
            );
        }
        let overflow = format!("1{}", "0".repeat(38));
        assert!(canonical_key([&decimal(&overflow)]).is_err());
    }

    /// Run: cargo test --release --lib council_bench_canonical_key -- --ignored --nocapture
    #[test]
    #[ignore]
    fn council_bench_canonical_key() {
        let keys: Vec<[Value; 3]> = (0..1_000_000u64)
            .map(|i| {
                [
                    Value::String {
                        value: format!("customer-{:06}", i % 50_000).into(),
                    },
                    decimal(&format!("{}.{:02}00", i % 9_973, i % 100)),
                    Value::Int64 {
                        value: (i % 12).to_string().into(),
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

    #[test]
    #[ignore]
    fn council_bench_canonical_key_extra() {
        let wide: Vec<[Value; 8]> = (0..1_000_000u64)
            .map(|i| {
                [
                    Value::Date {
                        value: format!("2024-{:02}-{:02}", 1 + i % 12, 1 + i % 28).into(),
                    },
                    Value::Date {
                        value: "2025-01-31".into(),
                    },
                    Value::Int64 {
                        value: (i % 1000).to_string().into(),
                    },
                    Value::Boolean { value: i % 2 == 0 },
                    Value::String {
                        value: format!("{:06}", i % 999_983).into(),
                    },
                    Value::Int64 {
                        value: (i * 7).to_string().into(),
                    },
                    Value::String {
                        value: "abcdef".into(),
                    },
                    Value::Boolean { value: true },
                ]
            })
            .collect();
        let long: String = (0..200).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let escaped: Vec<[Value; 2]> = (0..1_000_000usize)
            .map(|i| {
                let mut s = long.clone();
                s.replace_range(i % 100..i % 100 + 1, "\"");
                s.replace_range(100 + i % 99..100 + i % 99 + 1, "\n");
                [
                    Value::String { value: s.into() },
                    decimal(&format!("{}.{:02}0", i % 977, i % 100)),
                ]
            })
            .collect();
        let mut w = f64::INFINITY;
        let mut e = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let t = std::time::Instant::now();
            total += wide
                .iter()
                .map(|k| canonical_key(k.iter()).unwrap().unwrap().len())
                .sum::<usize>();
            w = w.min(t.elapsed().as_secs_f64() * 1000.0);
            let t = std::time::Instant::now();
            total += escaped
                .iter()
                .map(|k| canonical_key(k.iter()).unwrap().unwrap().len())
                .sum::<usize>();
            e = e.min(t.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH canonical_key_wide8_1m {w:.3} ms");
        println!("COUNCIL_BENCH canonical_key_escaped_1m {e:.3} ms");
    }
}
#[test]
fn decimal_sum_can_fit_when_an_aligned_operand_exceeds_i128() {
    let positive = Decimal {
        coefficient: 18 * 10i128.pow(36),
        scale: 0,
    };
    let negative = Decimal {
        coefficient: -9 * 10i128.pow(37),
        scale: 1,
    };
    assert_eq!(
        positive.checked_add(negative).unwrap(),
        Decimal {
            coefficient: 9 * 10i128.pow(37),
            scale: 1
        },
    );
}
#[test]
fn only_an_overflow_changes_the_code_of_a_decimal_error() {
    let code = |text: &str| Decimal::parse(text).unwrap_err().code("INVALID_VALUE");
    assert_eq!(code(&"9".repeat(39)), "PRECISION_OVERFLOW");
    assert_eq!(code("ten"), "INVALID_VALUE");
}
#[test]
fn a_decimal_is_written_with_every_digit_of_its_scale() {
    let write = |coefficient, scale| Decimal { coefficient, scale }.to_string();
    assert_eq!(write(-5, 3), "-0.005");
    assert_eq!(write(1250, 2), "12.50");
    assert_eq!(write(-7, 0), "-7");
    // An allocation's sums can have more digits than a Decimal holds.
    let mut text = String::new();
    write_decimal(&mut text, true, &"9".repeat(60), 2).unwrap();
    assert_eq!(text, format!("-{}.99", "9".repeat(58)));
}

/// Resolve the fraction exactly before rank arithmetic.
pub(crate) fn statistic_fraction(
    function: crate::model::AggregateFunction,
    options: &crate::model::OrderStatistic,
    phase: crate::model::Phase,
) -> crate::model::Result<Decimal> {
    use crate::model::{AggregateFunction, Error};
    let invalid = || {
        Error::new(
            "INVALID_EXPRESSION",
            phase,
            "percentile requires an exact decimal fraction from 0 to 1; median uses 0.5",
        )
    };
    match (function, &options.fraction) {
        (AggregateFunction::Median, None) => Ok(Decimal {
            coefficient: 5,
            scale: 1,
        }),
        (AggregateFunction::Percentile, Some(Value::Decimal { value })) => {
            let fraction = Decimal::parse(value).map_err(|_| invalid())?;
            if fraction.coefficient < 0 || fraction.cmp_value(Decimal::from(1)) == Ordering::Greater
            {
                return Err(invalid());
            }
            Ok(fraction)
        }
        _ => Err(invalid()),
    }
}

/// Reduce the non-null numeric inputs using exact zero-based rank (n - 1) × p.
/// Round only the finished value, so wide interpolants can still fit the result.
pub(crate) fn order_statistic<'a>(
    values: impl Iterator<Item = &'a Value>,
    function: crate::model::AggregateFunction,
    options: &crate::model::OrderStatistic,
) -> crate::model::Result<Value> {
    use crate::model::{Error, Interpolation, Phase};
    use smol_str::ToSmolStr;
    let invalid = || {
        Error::new(
            "TYPE_MISMATCH",
            Phase::Aggregate,
            "order statistic requires numeric values",
        )
    };
    let mut values = values
        .map(|value| match value {
            Value::Int64 { value } => value
                .parse::<i64>()
                .map(Decimal::from)
                .map_err(|_| invalid()),
            Value::Decimal { value } => Decimal::parse(value).map_err(|_| invalid()),
            _ => Err(invalid()),
        })
        .collect::<crate::model::Result<Vec<_>>>()?;
    if values.is_empty() {
        return Ok(Value::Null);
    }
    values.sort_unstable_by(|a, b| a.cmp_value(*b));
    let fraction = statistic_fraction(function, options, Phase::Aggregate)?;
    let denominator = BigInt::from(POWERS_OF_TEN[fraction.scale as usize]);
    let rank = BigInt::from(values.len() - 1) * fraction.coefficient;
    let lower_index = (&rank / &denominator)
        .to_usize()
        .expect("fraction is in [0, 1]");
    let remainder = rank % &denominator;
    let lower = values[lower_index];
    let upper = values[lower_index + usize::from(!remainder.is_zero())];
    let outcome = match options.interpolation {
        Interpolation::Lower => lower.quantize(options.scale, options.rounding),
        Interpolation::Higher => upper.quantize(options.scale, options.rounding),
        Interpolation::Linear => {
            let scale = lower.scale.max(upper.scale).max(options.scale);
            let align = |d: Decimal| {
                BigInt::from(d.coefficient) * POWERS_OF_TEN[(scale - d.scale) as usize]
            };
            let numerator = align(lower) * (&denominator - &remainder) + align(upper) * remainder;
            let divisor = denominator * POWERS_OF_TEN[(scale - options.scale) as usize];
            Decimal::from_big(
                div_round(&numerator, &divisor, options.rounding),
                options.scale,
            )
        }
    }
    .map_err(|e| Error::new("ARITHMETIC_OVERFLOW", Phase::Aggregate, e.to_string()))?;
    Ok(Value::Decimal {
        value: outcome.to_smolstr(),
    })
}
