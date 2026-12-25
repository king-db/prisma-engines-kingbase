//! Decimal conversions shared by the two native Kingbase connectors.
use crate::error::{Error, ErrorKind};
use bigdecimal::{BigDecimal, Zero};

/// Validate NUMERIC's base-10000 weight and fractional scale before expanding
/// zeroes. The coefficient is already allocated; the exponent can be enormous.
pub(crate) fn to_driver_decimal(value: &BigDecimal) -> crate::Result<kingbase_bigdecimal::BigDecimal> {
    let (coefficient, scale) = value.as_bigint_and_exponent();
    if coefficient.is_zero() {
        let scale = if (0..=0x3fff).contains(&scale) { scale } else { 0 };
        return Ok(kingbase_bigdecimal::BigDecimal::new(coefficient, scale));
    }
    if scale > 0x3fff || i128::from(value.digits()) - i128::from(scale) > 131_072 {
        return Err(Error::builder(ErrorKind::value_out_of_range(
            "Decimal exceeds the Kingbase NUMERIC range",
        ))
        .build());
    }
    Ok(kingbase_bigdecimal::BigDecimal::new(coefficient, scale))
}

pub(crate) fn numeric_text(value: &BigDecimal) -> crate::Result<String> {
    let bounded = to_driver_decimal(value)?;
    let (coefficient, scale) = bounded.as_bigint_and_exponent();
    Ok(BigDecimal::new(coefficient, scale).to_string())
}

fn scientific_text(value: &BigDecimal) -> String {
    if value.is_zero() {
        return "0".into();
    }
    let (coefficient, scale) = value.as_bigint_and_exponent();
    format!("{coefficient}e{}", -i128::from(scale))
}

pub(crate) fn to_f32(value: &BigDecimal) -> crate::Result<f32> {
    scientific_text(value)
        .parse::<f32>()
        .ok()
        .filter(|float| float.is_finite() && (*float != 0.0 || value.is_zero()))
        .ok_or_else(|| Error::builder(ErrorKind::conversion("Decimal value is out of range for FLOAT4")).build())
}

pub(crate) fn to_f64(value: &BigDecimal) -> crate::Result<f64> {
    scientific_text(value)
        .parse::<f64>()
        .ok()
        .filter(|float| float.is_finite() && (*float != 0.0 || value.is_zero()))
        .ok_or_else(|| Error::builder(ErrorKind::conversion("Decimal value is out of range for FLOAT8")).build())
}
