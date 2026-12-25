use std::fmt::Display;

use super::*;
use crate::{datamodel_rendering::SqlDatamodelRenderer, BoxFuture, TestError};
use quaint::{prelude::Queryable, single::Quaint};

#[derive(Debug, Default, Clone)]
pub(crate) struct KingbaseMysqlConnectorTag;

impl ConnectorTagInterface for KingbaseMysqlConnectorTag {
    fn raw_execute<'a>(&'a self, query: &'a str, connection_url: &'a str) -> BoxFuture<'a, Result<(), TestError>> {
        Box::pin(async move {
            let conn = Quaint::new(connection_url).await?;
            Ok(conn.raw_cmd(query).await?)
        })
    }

    fn datamodel_provider(&self) -> &'static str {
        "kingbase-mysql"
    }

    fn datamodel_renderer(&self) -> Box<dyn DatamodelRenderer> {
        Box::new(SqlDatamodelRenderer::new())
    }

    fn capabilities(&self) -> ConnectorCapabilities {
        psl::builtin_connectors::KINGBASE_MYSQL.capabilities()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KingbaseMysqlVersion {
    R3,
}

impl TryFrom<&str> for KingbaseMysqlVersion {
    type Error = TestError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value.to_ascii_lowercase().as_str() {
            "r3" | "v009r003c018" => Ok(Self::R3),
            _ => Err(TestError::parse_error(format!(
                "Unknown Kingbase mysql version `{value}`"
            ))),
        }
    }
}
impl Display for KingbaseMysqlVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("R3")
    }
}
