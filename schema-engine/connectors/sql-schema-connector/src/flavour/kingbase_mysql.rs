mod connection;

use crate::flavour::{SqlFlavour, State};
use indoc::indoc;
use quaint::connector::{KingbaseMysqlUrl, DEFAULT_KINGBASE_MYSQL_SCHEMA};
use schema_connector::{
    migrations_directory::MigrationDirectory, BoxFuture, ConnectorError, ConnectorParams, ConnectorResult, Namespaces,
};
use sql_schema_describer::SqlSchema;
use std::{future, time::Duration};
use url::Url;

use connection::Connection;

type ConnectorState = State<Params, Connection>;

const ADVISORY_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const ADVISORY_LOCK_KEY: i64 = 72707369;

struct Params {
    connector_params: ConnectorParams,
    url: KingbaseMysqlUrl,
    raw_url: Url,
}

impl Clone for Params {
    fn clone(&self) -> Self {
        Self {
            connector_params: ConnectorParams {
                connection_string: self.connector_params.connection_string.clone(),
                preview_features: self.connector_params.preview_features,
                shadow_database_connection_string: self.connector_params.shadow_database_connection_string.clone(),
            },
            url: self.url.clone(),
            raw_url: self.raw_url.clone(),
        }
    }
}

impl Params {
    fn new(connector_params: ConnectorParams) -> ConnectorResult<Self> {
        if let Some(shadow_db_url) = &connector_params.shadow_database_connection_string {
            super::validate_connection_infos_do_not_match(&connector_params.connection_string, shadow_db_url)?;
        }

        let raw_url: Url = connector_params
            .connection_string
            .parse()
            .map_err(ConnectorError::url_parse_error)?;
        let url = KingbaseMysqlUrl::new(raw_url.clone()).map_err(ConnectorError::url_parse_error)?;

        Ok(Self {
            connector_params,
            url,
            raw_url,
        })
    }

    fn database_name(&self) -> &str {
        self.url
            .dbname()
            .unwrap_or(quaint::connector::DEFAULT_KINGBASE_MYSQL_DB)
    }

    fn schema_name(&self) -> &str {
        self.url
            .schema()
            .unwrap_or(quaint::connector::DEFAULT_KINGBASE_MYSQL_SCHEMA)
    }
}

pub(crate) struct KingbaseMysqlFlavour {
    state: ConnectorState,
}

impl std::fmt::Debug for KingbaseMysqlFlavour {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KingbaseMysqlFlavour").finish()
    }
}

impl Default for KingbaseMysqlFlavour {
    fn default() -> Self {
        Self { state: State::Initial }
    }
}

impl KingbaseMysqlFlavour {
    fn schema_name(&self) -> &str {
        self.state
            .params()
            .and_then(|params| params.url.schema())
            .unwrap_or(DEFAULT_KINGBASE_MYSQL_SCHEMA)
    }
}

impl SqlFlavour for KingbaseMysqlFlavour {
    fn acquire_lock(&mut self) -> BoxFuture<'_, ConnectorResult<()>> {
        with_connection(&mut self.state, |_params, connection| async move {
            tokio::time::timeout(
                ADVISORY_LOCK_TIMEOUT,
                connection.raw_cmd(&format!("SELECT sys_advisory_lock({ADVISORY_LOCK_KEY})")),
            )
            .await
            .map_err(|_| {
                ConnectorError::user_facing(user_facing_errors::common::DatabaseTimeout {
                    database_host: _params.url.host().to_owned(),
                    database_port: _params.url.port().to_string(),
                    context: format!(
                        "Timed out trying to acquire a Kingbase advisory lock (SELECT sys_advisory_lock({ADVISORY_LOCK_KEY})). Timeout: {}ms. See https://pris.ly/d/migrate-advisory-locking for details.",
                        ADVISORY_LOCK_TIMEOUT.as_millis()
                    ),
                })
            })??;

            Ok(())
        })
    }

    fn apply_migration_script<'a>(
        &'a mut self,
        migration_name: &'a str,
        script: &'a str,
    ) -> BoxFuture<'a, ConnectorResult<()>> {
        with_connection(&mut self.state, move |_params, connection| async move {
            connection.apply_migration_script(migration_name, script).await
        })
    }

    fn check_schema_features(&self, schema: &psl::ValidatedSchema) -> ConnectorResult<()> {
        super::MysqlFlavour::default().check_schema_features(schema)
    }

    fn connection_string(&self) -> Option<&str> {
        self.state
            .params()
            .map(|p| p.connector_params.connection_string.as_str())
    }

    fn set_params(&mut self, params: ConnectorParams) -> ConnectorResult<()> {
        self.state.set_params(Params::new(params)?);
        Ok(())
    }

    fn datamodel_connector(&self) -> &'static dyn psl::datamodel_connector::Connector {
        psl::builtin_connectors::KINGBASE_MYSQL
    }

    fn empty_database_schema(&self) -> SqlSchema {
        let mut schema = SqlSchema::default();
        schema.set_connector_data(Box::new(
            sql_schema_describer::kingbase_mysql::KingbaseMysqlSchemaExt::default(),
        ));
        schema
    }

    fn connector_type(&self) -> &'static str {
        "kingbase-mysql"
    }

    fn create_database(&mut self) -> BoxFuture<'_, ConnectorResult<String>> {
        let params = self.state.get_unwrapped_params();
        let database_name = params.database_name().to_owned();
        let admin_url = maintenance_url(&params.raw_url, &database_name);

        Box::pin(async move {
            let mut connection = Connection::new(admin_url).await?;
            connection
                .raw_cmd(&format!("CREATE DATABASE {}", quote_identifier(&database_name)))
                .await?;
            Ok(database_name)
        })
    }

    fn create_migrations_table(&mut self) -> BoxFuture<'_, ConnectorResult<()>> {
        let sql = indoc! {r#"
            CREATE TABLE _prisma_migrations (
                id                      VARCHAR(36) PRIMARY KEY NOT NULL,
                checksum                VARCHAR(64) NOT NULL,
                finished_at             DATETIME(3),
                migration_name          VARCHAR(255) NOT NULL,
                logs                    TEXT,
                rolled_back_at          DATETIME(3),
                started_at              DATETIME(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3),
                applied_steps_count     INTEGER UNSIGNED NOT NULL DEFAULT 0
            );
        "#};

        self.raw_cmd(sql)
    }

    fn describe_schema(&mut self, _namespaces: Option<Namespaces>) -> BoxFuture<'_, ConnectorResult<SqlSchema>> {
        with_connection(&mut self.state, |params, connection| async move {
            connection.describe_schema(params).await
        })
    }

    fn drop_database(&mut self) -> BoxFuture<'_, ConnectorResult<()>> {
        let params = self.state.get_unwrapped_params().clone();
        // Kingbase refuses to drop a database while this connector still owns a
        // session connected to it. Dropping the connection also leaves the
        // connector reusable in the parameterized state.
        self.state = State::WithParams(params.clone());
        let database_name = params.database_name().to_owned();
        let admin_url = maintenance_url(&params.raw_url, &database_name);

        Box::pin(async move {
            let mut connection = Connection::new(admin_url).await?;
            connection
                .raw_cmd(&format!("DROP DATABASE IF EXISTS {}", quote_identifier(&database_name)))
                .await
        })
    }

    fn drop_migrations_table(&mut self) -> BoxFuture<'_, ConnectorResult<()>> {
        self.raw_cmd("DROP TABLE _prisma_migrations")
    }

    fn table_names(&mut self, _namespaces: Option<Namespaces>) -> BoxFuture<'_, ConnectorResult<Vec<String>>> {
        Box::pin(async move {
            let schema_name = self.schema_name().to_owned();
            let rows = self
                .query_raw(
                    "SELECT table_name FROM information_schema.tables WHERE table_schema = ? AND table_type = 'BASE TABLE' ORDER BY table_name",
                    &[schema_name.into()],
                )
                .await?;

            Ok(rows
                .into_iter()
                .flat_map(|row| row.get("table_name").and_then(|value| value.to_string()))
                .collect())
        })
    }

    fn ensure_connection_validity(&mut self) -> BoxFuture<'_, ConnectorResult<()>> {
        with_connection(&mut self.state, |_params, _connection| future::ready(Ok(())))
    }

    fn query<'a>(
        &'a mut self,
        query: quaint::ast::Query<'a>,
    ) -> BoxFuture<'a, ConnectorResult<quaint::prelude::ResultSet>> {
        with_connection(&mut self.state, move |_params, connection| async move {
            connection.query(query).await
        })
    }

    fn query_raw<'a>(
        &'a mut self,
        sql: &'a str,
        params: &'a [quaint::Value<'a>],
    ) -> BoxFuture<'a, ConnectorResult<quaint::prelude::ResultSet>> {
        with_connection(&mut self.state, move |_conn_params, connection| async move {
            connection.query_raw(sql, params).await
        })
    }

    fn raw_cmd<'a>(&'a mut self, sql: &'a str) -> BoxFuture<'a, ConnectorResult<()>> {
        with_connection(&mut self.state, move |_params, connection| async move {
            connection.raw_cmd(sql).await
        })
    }

    fn reset(&mut self, namespaces: Option<Namespaces>) -> BoxFuture<'_, ConnectorResult<()>> {
        Box::pin(async move { crate::best_effort_reset(self, namespaces).await })
    }

    fn sql_schema_from_migration_history<'a>(
        &'a mut self,
        migrations: &'a [MigrationDirectory],
        shadow_database_url: Option<String>,
        namespaces: Option<Namespaces>,
    ) -> BoxFuture<'a, ConnectorResult<SqlSchema>> {
        let shadow_database_url = shadow_database_url.or_else(|| {
            self.state
                .params()
                .and_then(|p| p.connector_params.shadow_database_connection_string.clone())
        });
        if let Some(url) = shadow_database_url {
            return Box::pin(async move {
                let params = self.state.get_unwrapped_params();
                super::validate_connection_infos_do_not_match(&params.connector_params.connection_string, &url)?;
                let mut shadow = Self::default();
                shadow.set_params(ConnectorParams {
                    connection_string: url,
                    preview_features: params.connector_params.preview_features,
                    shadow_database_connection_string: None,
                })?;
                shadow.ensure_connection_validity().await?;
                if shadow.reset(namespaces.clone()).await.is_err() {
                    crate::best_effort_reset(&mut shadow, namespaces.clone()).await?;
                }
                apply_migrations_and_describe(&mut shadow, migrations, namespaces).await
            });
        }
        with_connection(&mut self.state, move |params, connection| async move {
            let name = crate::new_shadow_database_name();
            connection
                .raw_cmd(&format!("CREATE DATABASE {}", quote_identifier(&name)))
                .await
                .map_err(|err| err.into_shadow_db_creation_error())?;
            let url = database_url(&params.raw_url, &name);
            let mut shadow = KingbaseMysqlFlavour::default();
            shadow.set_params(ConnectorParams {
                connection_string: url.to_string(),
                preview_features: params.connector_params.preview_features,
                shadow_database_connection_string: None,
            })?;
            let result = async {
                shadow.ensure_connection_validity().await?;
                if let Some(schema) = params.url.schema() {
                    shadow
                        .raw_cmd(&format!("CREATE SCHEMA IF NOT EXISTS {}", quote_identifier(schema)))
                        .await?;
                }
                apply_migrations_and_describe(&mut shadow, migrations, namespaces).await
            }
            .await;
            drop(shadow);
            connection
                .raw_cmd(&format!("DROP DATABASE IF EXISTS {}", quote_identifier(&name)))
                .await?;
            result
        })
    }

    fn set_preview_features(&mut self, preview_features: enumflags2::BitFlags<psl::PreviewFeature>) {
        match &mut self.state {
            State::Initial => {}
            State::WithParams(params) | State::Connected(params, _) => {
                params.connector_params.preview_features = preview_features;
            }
        }
    }

    fn version(&mut self) -> BoxFuture<'_, ConnectorResult<Option<String>>> {
        with_connection(&mut self.state, |_params, connection| async move {
            connection.version().await
        })
    }

    fn search_path(&self) -> &str {
        self.schema_name()
    }

    fn describe_query<'a>(
        &'a mut self,
        sql: &'a str,
    ) -> BoxFuture<'a, ConnectorResult<quaint::connector::DescribedQuery>> {
        with_connection(&mut self.state, move |_params, connection| async move {
            connection.describe_query(sql).await
        })
    }
}

async fn apply_migrations_and_describe(
    connector: &mut KingbaseMysqlFlavour,
    migrations: &[MigrationDirectory],
    namespaces: Option<Namespaces>,
) -> ConnectorResult<SqlSchema> {
    for migration in migrations.iter() {
        let script = migration.read_migration_script()?;

        tracing::debug!(
            "Applying migration `{}` to Kingbase shadow database.",
            migration.migration_name()
        );

        connector
            .apply_migration_script(migration.migration_name(), &script)
            .await
            .map_err(|error| error.into_migration_does_not_apply_cleanly(migration.migration_name().to_owned()))?;
    }

    connector.describe_schema(namespaces).await
}

fn database_url(url: &Url, database_name: &str) -> Url {
    let mut database_url = url.clone();
    database_url.set_path(&format!("/{database_name}"));
    database_url
        .query_pairs_mut()
        .clear()
        .extend_pairs(url.query_pairs().filter(|(key, _)| key != "dbname"));
    database_url
}

fn maintenance_url(url: &Url, database_name: &str) -> Url {
    let maintenance_database = if database_name.eq_ignore_ascii_case("test") {
        "template1"
    } else {
        "test"
    };
    let mut maintenance_url = database_url(url, maintenance_database);
    let query = url
        .query_pairs()
        .filter(|(key, _)| key != "schema" && key != "dbname")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    maintenance_url
        .query_pairs_mut()
        .clear()
        .extend_pairs(query.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    maintenance_url
}

fn quote_identifier(identifier: &str) -> String {
    format!("`{}`", identifier.replace('`', "``"))
}

fn with_connection<'a, O, F, C>(state: &'a mut ConnectorState, f: C) -> BoxFuture<'a, ConnectorResult<O>>
where
    O: 'a,
    F: future::Future<Output = ConnectorResult<O>> + Send + 'a,
    C: FnOnce(&'a mut Params, &'a mut Connection) -> F + Send + 'a,
{
    match state {
        State::Initial => panic!("logic error: Initial"),
        State::Connected(params, connection) => Box::pin(f(params, connection)),
        state @ State::WithParams(_) => Box::pin(async move {
            state
                .try_connect(|params| Box::pin(async move { Connection::new(params.raw_url.clone()).await }))
                .await?;
            with_connection(state, f).await
        }),
    }
}

pub(crate) fn index_is_created_separately(index: sql_schema_describer::walkers::IndexWalker<'_>) -> bool {
    index.index_type() == sql_schema_describer::IndexType::Fulltext
        || (index.is_unique() && index.columns().any(|column| column.length().is_some()))
}

#[cfg(test)]
mod issue_22_tests {
    use super::*;
    #[test]
    fn derived_database_urls_remove_inherited_database_overrides() {
        let url = Url::parse(
            "kingbase-mysql://u:p@localhost/ignored?dbname=first&db%6eame=app&schema=tenant&connect_timeout=7",
        )
        .unwrap();
        let shadow = database_url(&url, "v5_shadow_probe");
        assert_eq!(
            KingbaseMysqlUrl::new(shadow.clone()).unwrap().dbname(),
            Some("v5_shadow_probe")
        );
        assert!(!shadow.query_pairs().any(|(key, _)| key == "dbname"));
        let admin = maintenance_url(&url, "app");
        assert_eq!(KingbaseMysqlUrl::new(admin.clone()).unwrap().dbname(), Some("test"));
        assert!(!admin.query_pairs().any(|(key, _)| key == "dbname" || key == "schema"));
    }
}
