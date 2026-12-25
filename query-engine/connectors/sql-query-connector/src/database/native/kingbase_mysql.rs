use crate::database::{catch, connection::SqlConnection};
use crate::{FromSource, SqlError};
use async_trait::async_trait;
use connector_interface::{
    error::{ConnectorError, ErrorKind},
    Connection, Connector,
};
use quaint::{pooled::Quaint, prelude::ConnectionInfo};
use std::time::Duration;

pub struct KingbaseMysql {
    pool: Quaint,
    connection_info: ConnectionInfo,
    features: psl::PreviewFeatures,
}

#[async_trait]
impl FromSource for KingbaseMysql {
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
impl Connector for KingbaseMysql {
    async fn get_connection<'a>(&'a self) -> connector_interface::Result<Box<dyn Connection + Send + Sync + 'static>> {
        catch(&self.connection_info, async {
            let conn = self.pool.check_out().await.map_err(SqlError::from)?;
            let conn = SqlConnection::new(conn, self.connection_info.clone(), self.features);
            Ok(Box::new(conn) as Box<dyn Connection + Send + Sync + 'static>)
        })
        .await
    }

    fn name(&self) -> &'static str {
        "kingbase-mysql"
    }

    fn should_retry_on_transient_error(&self) -> bool {
        false
    }
}
