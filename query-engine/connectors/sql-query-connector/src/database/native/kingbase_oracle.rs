use crate::database::{catch, connection::SqlConnection};
use crate::{FromSource, SqlError};
use async_trait::async_trait;
use connector_interface::{
    error::{ConnectorError, ErrorKind},
    Connection, Connector,
};
use quaint::{pooled::Quaint, prelude::ConnectionInfo};
use std::time::Duration;

pub struct KingbaseOracle {
    pool: Quaint,
    connection_info: ConnectionInfo,
    features: psl::PreviewFeatures,
}

#[async_trait]
impl FromSource for KingbaseOracle {
    async fn from_source(
        _: &psl::Datasource,
        url: &str,
        features: psl::PreviewFeatures,
    ) -> connector_interface::Result<Self> {
        let connection_info = ConnectionInfo::from_url(url).map_err(|err| {
            ConnectorError::from_kind(ErrorKind::InvalidDatabaseUrl {
                details: err.to_string(),
                url: url.to_owned(),
            })
        })?;
        let mut builder = Quaint::builder(url)
            .map_err(SqlError::from)
            .map_err(|err| err.into_connector_error(&connection_info))?;
        builder.health_check_interval(Duration::from_secs(15));
        builder.test_on_check_out(true);
        let pool = builder.build();
        let connection_info = pool.connection_info().to_owned();
        Ok(Self {
            pool,
            connection_info,
            features,
        })
    }
}

#[async_trait]
impl Connector for KingbaseOracle {
    async fn get_connection<'a>(&'a self) -> connector_interface::Result<Box<dyn Connection + Send + Sync + 'static>> {
        catch(&self.connection_info, async {
            let conn = self.pool.check_out().await.map_err(SqlError::from)?;
            let conn = SqlConnection::new(conn, self.connection_info.clone(), self.features);
            Ok(Box::new(conn) as Box<dyn Connection + Send + Sync + 'static>)
        })
        .await
    }

    fn name(&self) -> &'static str {
        "kingbase-oracle"
    }

    fn should_retry_on_transient_error(&self) -> bool {
        false
    }
}

/// Raw SQL carries no model field type. Let the server infer whether a date
/// parameter targets a plain timestamp or a timestamp with a time zone.
pub(crate) fn convert_raw_parameter(value: query_structure::PrismaValue) -> quaint::Value<'static> {
    let value = crate::model_extensions::convert_lossy(value);
    if matches!(value.typed, quaint::ValueType::DateTime(_)) {
        value.with_native_column_type(Some("RAW_DATETIME"))
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::convert_raw_parameter;
    use query_structure::PrismaValue;

    #[test]
    fn only_raw_dates_request_server_type_inference() {
        let date = PrismaValue::DateTime("1900-10-10T01:10:10.001Z".parse().unwrap());
        let date = convert_raw_parameter(date);
        assert_eq!(date.native_column_type_name(), Some("RAW_DATETIME"));
        for value in [
            PrismaValue::Int(1),
            PrismaValue::String("value".into()),
            PrismaValue::Null,
        ] {
            assert_eq!(
                convert_raw_parameter(value.clone()),
                crate::model_extensions::convert_lossy(value)
            );
        }
    }
}
