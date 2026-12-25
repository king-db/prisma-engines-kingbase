use bytes::BytesMut;
use kingbase_postgres_types::{FromSql, IsNull, ToSql, Type};

/// Adapter between Quaint's BigDecimal 0.3 value type and the Kingbase
/// driver's BigDecimal 0.4 wire codec.
#[derive(Debug, Clone)]
pub struct DecimalWrapper(pub bigdecimal::BigDecimal);

impl FromSql<'_> for DecimalWrapper {
    fn from_sql(ty: &Type, raw: &[u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let value = <kingbase_bigdecimal::BigDecimal as FromSql>::from_sql(ty, raw)?;
        let (coefficient, scale) = value.as_bigint_and_exponent();
        let value = bigdecimal::BigDecimal::new(coefficient, scale);
        Ok(Self(value))
    }

    fn accepts(ty: &Type) -> bool {
        ty == &Type::NUMERIC
    }
}

impl ToSql for DecimalWrapper {
    fn to_sql(&self, ty: &Type, out: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let value = crate::connector::kingbase_decimal::to_driver_decimal(&self.0)?;
        <kingbase_bigdecimal::BigDecimal as ToSql>::to_sql(&value, ty, out)
    }

    fn accepts(ty: &Type) -> bool {
        ty == &Type::NUMERIC
    }

    kingbase_postgres_types::to_sql_checked!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_15_extreme_numeric_exponents_are_rejected_before_expansion() {
        let start = std::time::Instant::now();
        for text in [
            "1e1000000000",
            "1e-1000000000",
            "1e9223372036854775807",
            "1e-9223372036854775807",
        ] {
            let value = DecimalWrapper(text.parse().unwrap());
            let mut out = BytesMut::new();
            assert!(value.to_sql_checked(&Type::NUMERIC, &mut out).is_err());
            assert!(out.is_empty());
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn issue_15_numeric_wire_boundaries_and_normal_values_roundtrip() {
        for text in [
            "0",
            "-12.3400",
            "0.000001",
            "12345678901234567890.123456789",
            "1e131071",
            "1e-16383",
        ] {
            let value = text.parse::<bigdecimal::BigDecimal>().unwrap();
            let mut out = BytesMut::new();
            DecimalWrapper(value.clone())
                .to_sql_checked(&Type::NUMERIC, &mut out)
                .unwrap();
            assert_eq!(DecimalWrapper::from_sql(&Type::NUMERIC, &out).unwrap().0, value);
        }
        for text in ["0e1000000000", "0e-1000000000"] {
            let mut out = BytesMut::new();
            DecimalWrapper(text.parse().unwrap())
                .to_sql_checked(&Type::NUMERIC, &mut out)
                .unwrap();
            assert_eq!(out.as_ref(), &[0; 8]);
        }
        for text in ["1e131072", "1e-16384"] {
            let mut out = BytesMut::new();
            assert!(DecimalWrapper(text.parse().unwrap())
                .to_sql_checked(&Type::NUMERIC, &mut out)
                .is_err());
            assert!(out.is_empty());
        }
    }
}
