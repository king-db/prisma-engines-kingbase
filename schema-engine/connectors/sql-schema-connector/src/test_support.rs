use crate::{sql_schema_calculator, SqlSchemaConnector};
use schema_connector::{ConnectorResult, DatabaseSchema};
use std::ops::Deref;

pub(crate) struct TestConnector(SqlSchemaConnector);
impl Deref for TestConnector {
    type Target = SqlSchemaConnector;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl TestConnector {
    pub(crate) fn mysql() -> Self {
        Self(SqlSchemaConnector::new_mysql())
    }
    pub(crate) fn postgres() -> Self {
        Self(SqlSchemaConnector::new_postgres())
    }
    pub(crate) fn kingbase_mysql() -> Self {
        Self(SqlSchemaConnector::new_kingbase_mysql())
    }
    pub(crate) fn kingbase_oracle() -> Self {
        Self(SqlSchemaConnector::new_kingbase_oracle())
    }
    pub(crate) fn schema_from_datamodel(
        &self,
        files: Vec<(String, psl::SourceFile)>,
        _namespace: Option<&str>,
    ) -> ConnectorResult<DatabaseSchema> {
        let scheme = match self.0.flavour.connector_type() {
            "postgresql" => "postgresql",
            other => other,
        };
        let url = format!("{scheme}://localhost/test");
        let datasource_url = format!("datasource db {{\n url = {}", serde_json::to_string(&url).unwrap());
        let files = files
            .into_iter()
            .map(|(name, source)| {
                (
                    name,
                    psl::SourceFile::from(source.as_str().replace("datasource db {", &datasource_url)),
                )
            })
            .collect::<Vec<_>>();
        let schema =
            psl::parse_schema_multi(&files).map_err(schema_connector::ConnectorError::new_schema_parser_error)?;
        Ok(DatabaseSchema::new(sql_schema_calculator::calculate_sql_schema(
            &schema,
            self.0.flavour.as_ref(),
        )))
    }
}
