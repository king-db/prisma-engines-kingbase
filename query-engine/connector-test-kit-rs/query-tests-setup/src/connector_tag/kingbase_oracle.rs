use std::fmt::Display;

use super::*;
use crate::{datamodel_rendering::SqlDatamodelRenderer, BoxFuture, TestError};
use quaint::{prelude::Queryable, single::Quaint};

#[derive(Debug, Default, Clone)]
pub(crate) struct KingbaseOracleConnectorTag;

impl ConnectorTagInterface for KingbaseOracleConnectorTag {
    fn raw_execute<'a>(&'a self, query: &'a str, connection_url: &'a str) -> BoxFuture<'a, Result<(), TestError>> {
        Box::pin(async move {
            let conn = Quaint::new(connection_url).await?;
            Ok(conn.raw_cmd(query).await?)
        })
    }

    fn datamodel_provider(&self) -> &'static str {
        "kingbase-oracle"
    }

    fn datamodel_renderer(&self) -> Box<dyn DatamodelRenderer> {
        Box::new(SqlDatamodelRenderer::new())
    }

    fn capabilities(&self) -> ConnectorCapabilities {
        psl::builtin_connectors::KINGBASE_ORACLE.capabilities()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KingbaseOracleVersion {
    R2,
}

impl TryFrom<&str> for KingbaseOracleVersion {
    type Error = TestError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value.to_ascii_lowercase().as_str() {
            "r2" | "v009r002c016" => Ok(Self::R2),
            _ => Err(TestError::parse_error(format!(
                "Unknown Kingbase oracle version `{value}`"
            ))),
        }
    }
}
impl Display for KingbaseOracleVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("R2")
    }
}
