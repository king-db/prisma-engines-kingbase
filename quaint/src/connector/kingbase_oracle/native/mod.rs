//! Native connection support for KingbaseES in Oracle-compatible mode.
//!
//! SQL AST queries are rendered by the dedicated Kingbase Oracle visitor and
//! executed with Oracle-compatible bind parameter types.

mod column_type;
mod conversion;
mod error;

use column_type::column_type_from_type;
use error::convert_driver_error;

use crate::{
    ast::{Query, Value},
    connector::{
        metrics, queryable::*, DescribedColumn, DescribedParameter, DescribedQuery, IsolationLevel, ResultSet,
        Transaction,
    },
    error::{Error, ErrorKind, NativeErrorKind},
    visitor::{KingbaseOracle as KingbaseOracleVisitor, Visitor},
};
use async_trait::async_trait;
use futures::{future::FutureExt, Future};
use kingbase_postgres_native_tls::MakeTlsConnector;
use kingbase_tokio_postgres::{
    config::{ChannelBinding, LoadBalanceHosts, SslMode, SslNegotiation, TargetSessionAttrs},
    Config,
};
use kingbase_tokio_postgres::{types::Type, Client};
use native_tls::{Certificate, Identity, TlsConnector};
use percent_encoding::percent_decode;
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};
use tokio::task::JoinHandle;
use tracing_futures::WithSubscriber;

use super::{
    url::{SslAcceptMode, SslParams},
    KingbaseOracleUrl,
};

const DB_SYSTEM_NAME: &str = "kingbase";

/// A native KingbaseES connection using Oracle-compatible database semantics.
pub struct KingbaseOracle {
    client: Client,
    backslash_escapes: Arc<RwLock<bool>>,
    handle: JoinHandle<()>,
    socket_timeout: Option<Duration>,
    pg_bouncer: bool,
    is_healthy: AtomicBool,
}

impl KingbaseOracleUrl {
    /// Build the native driver's configuration explicitly, as the PostgreSQL connector does.
    pub(crate) fn to_config(&self) -> crate::Result<Config> {
        // Hostless URLs could not receive the Kingbase default port in the
        // previous implementation; keep rejecting them instead of changing routing.
        if !self.url.has_host() {
            return Err(Error::builder(ErrorKind::DatabaseUrlIsInvalid("missing Kingbase URL host".into())).build());
        }
        let mut config = Config::new();
        let mut ports = Vec::new();
        let decode = |value: &str| {
            percent_decode(value.as_bytes())
                .decode_utf8()
                .map(|value| value.into_owned())
                .map_err(|_| {
                    Error::builder(ErrorKind::DatabaseUrlIsInvalid(
                        "invalid UTF-8 in connection URL".into(),
                    ))
                    .build()
                })
        };

        if !self.url.username().is_empty() || self.url.password().is_some() {
            config.user(decode(self.url.username())?);
        }
        if let Some(password) = self.url.password() {
            config.password(percent_decode(password.as_bytes()).collect::<Vec<_>>());
        }
        if let Some(host) = self.url.host_str().filter(|host| !host.is_empty()) {
            let hosts = host.split(',').collect::<Vec<_>>();
            for (index, host) in hosts.iter().enumerate() {
                let host = host
                    .strip_prefix('[')
                    .and_then(|host| host.strip_suffix(']'))
                    .unwrap_or(host);
                let host = percent_decode(host.as_bytes()).collect::<Vec<_>>();
                #[cfg(unix)]
                if host.first() == Some(&b'/') {
                    use std::os::unix::ffi::OsStrExt;
                    config.host_path(std::ffi::OsStr::from_bytes(&host));
                } else {
                    config.host(std::str::from_utf8(host.as_slice()).map_err(|_| {
                        Error::builder(ErrorKind::DatabaseUrlIsInvalid("invalid UTF-8 in host".into())).build()
                    })?);
                }
                #[cfg(not(unix))]
                {
                    let host = std::str::from_utf8(&host).map_err(|_| {
                        Error::builder(ErrorKind::DatabaseUrlIsInvalid("invalid UTF-8 in host".into())).build()
                    })?;
                    // The driver's non-Unix host parser also splits decoded commas.
                    for host in host.split(',') {
                        config.host(host);
                    }
                }
                // Preserve the driver's ordering for comma-separated authority hosts.
                ports.push(if index + 1 == hosts.len() {
                    self.port()
                } else {
                    super::DEFAULT_KINGBASE_ORACLE_PORT
                });
            }
        }
        if let Some(database) = self.dbname() {
            config.dbname(database);
        }

        let params = &self.query_params;
        if let Some(user) = &params.user {
            config.user(user);
        }
        if let Some(password) = &params.password.0 {
            config.password(password);
        }
        if let Some(options) = &params.options {
            config.options(options);
        }
        if let Some(application_name) = &params.application_name {
            config.application_name(application_name);
        }
        for host in &params.hosts {
            #[cfg(unix)]
            config.host(host);
            #[cfg(not(unix))]
            for host in host.split(',') {
                config.host(host);
            }
        }
        for address in &params.hostaddrs {
            config.hostaddr(*address);
        }
        let host_count = config.get_hosts().len().max(config.get_hostaddrs().len());
        if params.ports.is_empty() {
            ports.resize(host_count, self.port());
        } else if params.ports.len() == 1 {
            ports = vec![params.ports[0]; host_count];
        } else if params.ports.len() == host_count {
            ports.clone_from(&params.ports);
        } else {
            return Err(Error::builder(ErrorKind::DatabaseUrlIsInvalid(
                "number of ports must match number of hosts".into(),
            ))
            .build());
        }
        for port in ports {
            config.port(port);
        }
        if let Some(timeout) = params.driver_connect_timeout {
            config.connect_timeout(timeout);
        }
        if let Some(timeout) = params.tcp_user_timeout {
            config.tcp_user_timeout(timeout);
        }
        if let Some(keepalives) = params.keepalives {
            config.keepalives(keepalives);
        }
        if let Some(timeout) = params.keepalives_idle {
            config.keepalives_idle(timeout);
        }
        if let Some(timeout) = params.keepalives_interval {
            config.keepalives_interval(timeout);
        }
        if let Some(retries) = params.keepalives_retries {
            config.keepalives_retries(retries);
        }
        if let Some(value) = &params.ssl_mode {
            config.ssl_mode(match value.as_str() {
                "disable" => SslMode::Disable,
                "require" => SslMode::Require,
                _ => SslMode::Prefer,
            });
        }
        if let Some(value) = &params.ssl_negotiation {
            config.ssl_negotiation(match value.as_str() {
                "direct" => SslNegotiation::Direct,
                _ => SslNegotiation::Postgres,
            });
        }
        if let Some(value) = &params.target_session_attrs {
            config.target_session_attrs(match value.as_str() {
                "read-write" => TargetSessionAttrs::ReadWrite,
                "read-only" => TargetSessionAttrs::ReadOnly,
                _ => TargetSessionAttrs::Any,
            });
        }
        if let Some(value) = &params.channel_binding {
            config.channel_binding(match value.as_str() {
                "disable" => ChannelBinding::Disable,
                "require" => ChannelBinding::Require,
                _ => ChannelBinding::Prefer,
            });
        }
        if let Some(value) = &params.load_balance_hosts {
            config.load_balance_hosts(match value.as_str() {
                "random" => LoadBalanceHosts::Random,
                _ => LoadBalanceHosts::Disable,
            });
        }
        config.pgbouncer_mode(self.pg_bouncer());
        let schema = self.schema().unwrap_or(super::DEFAULT_KINGBASE_ORACLE_SCHEMA);
        if !self.pg_bouncer() {
            config.search_path(format!("\"{}\"", schema.replace('"', "\"\"")));
        }
        Ok(config)
    }
}

impl KingbaseOracle {
    pub async fn new(url: KingbaseOracleUrl) -> crate::Result<Self> {
        let config = url.to_config()?;
        let tls = make_tls_connector(url.ssl_params())?;
        let connect = config.connect(tls);
        let (client, mut connection) = match url.connect_timeout() {
            Some(duration) => tokio::time::timeout(duration, connect)
                .await
                .map_err(|_| Error::builder(ErrorKind::Native(NativeErrorKind::ConnectTimeout)).build())?
                .map_err(convert_driver_error)?,
            None => connect.await.map_err(convert_driver_error)?,
        };

        let backslash_escapes = Arc::new(RwLock::new(
            connection.parameter("standard_conforming_strings") == Some("off"),
        ));
        let connection_strings = Arc::clone(&backslash_escapes);
        let handle = tokio::spawn(
            std::future::poll_fn(move |cx| {
                // Serialize the setting update with scanner reads: query replies
                // can wake another runtime thread before this poll finishes.
                let mut escapes = connection_strings.write().unwrap();
                let result = std::pin::Pin::new(&mut connection).poll(cx);
                *escapes = connection.parameter("standard_conforming_strings") == Some("off");
                result
            })
            .map(|result| {
                if let Err(error) = result {
                    tracing::error!("Error in Kingbase Oracle connection: {error:?}");
                }
            })
            .with_current_subscriber(),
        );

        if client.compatible_mode() != kingbase_tokio_postgres::CompatibleMode::Oracle {
            return Err(Error::builder(ErrorKind::QueryInvalidInput(format!(
                "kingbase-oracle requires Oracle compatibility mode; the driver detected {:?}. Verify database_mode and mode-detection permissions.", client.compatible_mode(),
            ))).build());
        }

        if url.pg_bouncer() {
            let schema = url.schema().unwrap_or(super::DEFAULT_KINGBASE_ORACLE_SCHEMA);
            let sql = format!("SET search_path = \"{}\"", schema.replace('"', "\"\""));
            let result = match url.socket_timeout() {
                Some(duration) => tokio::time::timeout(duration, client.simple_query(&sql))
                    .await
                    .map_err(|_| Error::builder(ErrorKind::SocketTimeout).build())?,
                None => client.simple_query(&sql).await,
            };
            driver_result(result)?;
        }

        let connection = Self {
            client,
            backslash_escapes,
            handle,
            socket_timeout: url.socket_timeout(),
            pg_bouncer: url.pg_bouncer(),
            is_healthy: AtomicBool::new(true),
        };

        Ok(connection)
    }

    async fn perform_io<F, T>(&self, future: F) -> crate::Result<T>
    where
        F: Future<Output = Result<T, kingbase_tokio_postgres::Error>>,
    {
        let result = match self.socket_timeout {
            Some(duration) => tokio::time::timeout(duration, future)
                .await
                .map_err(|_| Error::builder(ErrorKind::SocketTimeout).build())?,
            None => future.await,
        }
        .map_err(convert_driver_error);

        match result {
            Err(error) if error.is_closed() => {
                self.is_healthy.store(false, Ordering::SeqCst);
                Err(error)
            }
            result => result,
        }
    }

    fn check_bind_variables_len(params: &[Value<'_>]) -> crate::Result<()> {
        if params.len() <= i16::MAX as usize {
            Ok(())
        } else {
            Err(Error::builder(ErrorKind::QueryInvalidInput(format!(
                "too many bind variables in prepared statement, expected maximum of {}, received {}",
                i16::MAX,
                params.len()
            )))
            .build())
        }
    }

    async fn query_raw_impl(&self, sql: &str, params: &[Value<'_>], types: &[Type]) -> crate::Result<ResultSet> {
        Self::check_bind_variables_len(params)?;
        check_kingbase_parameter_count_with_string_mode(
            sql,
            params.len(),
            false,
            *self.backslash_escapes.read().unwrap(),
        )?;

        let statement = self.perform_io(self.client.prepare_typed(sql, types)).await?;
        if statement.params().len() != params.len() {
            return Err(Error::builder(ErrorKind::IncorrectNumberOfParameters {
                expected: statement.params().len(),
                actual: params.len(),
            })
            .build());
        }

        let converted = conversion::convert_params(params);
        let parameter_refs = conversion::as_params(&converted);
        let rows = self.perform_io(self.client.query(&statement, &parameter_refs)).await?;

        let names = statement
            .columns()
            .iter()
            .map(|column| column.name().to_owned())
            .collect::<Vec<_>>();
        let types = statement
            .columns()
            .iter()
            .map(|column| column_type_from_type(column.type_()))
            .collect::<Vec<_>>();
        let mut result = ResultSet::new(names, types, Vec::new());

        for row in rows {
            result.rows.push(conversion::convert_row(&row)?);
        }

        Ok(result)
    }

    async fn execute_raw_impl(&self, sql: &str, params: &[Value<'_>], types: &[Type]) -> crate::Result<u64> {
        Self::check_bind_variables_len(params)?;
        check_kingbase_parameter_count_with_string_mode(
            sql,
            params.len(),
            false,
            *self.backslash_escapes.read().unwrap(),
        )?;

        let statement = self.perform_io(self.client.prepare_typed(sql, types)).await?;
        if statement.params().len() != params.len() {
            return Err(Error::builder(ErrorKind::IncorrectNumberOfParameters {
                expected: statement.params().len(),
                actual: params.len(),
            })
            .build());
        }

        let converted = conversion::convert_params(params);
        let parameter_refs = conversion::as_params(&converted);
        self.perform_io(self.client.execute(&statement, &parameter_refs)).await
    }

    /// Closes the connection and waits for its background task.
    pub async fn close(self) {
        drop(self.client);
        self.handle.await.expect("Kingbase Oracle connection task panicked");
    }
}

fn driver_result<T>(result: Result<T, kingbase_tokio_postgres::Error>) -> crate::Result<T> {
    result.map_err(convert_driver_error)
}

fn make_tls_connector(ssl_params: &SslParams) -> crate::Result<MakeTlsConnector> {
    let mut tls_builder = TlsConnector::builder();

    if let Some(certificate_file) = &ssl_params.certificate_file {
        let certificate = fs::read(certificate_file).map_err(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: format!("cert file not found ({error})"),
            }))
            .build()
        })?;
        let certificate = Certificate::from_pem(&certificate).map_err(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: error.to_string(),
            }))
            .build()
        })?;
        tls_builder.add_root_certificate(certificate);
    }

    tls_builder.danger_accept_invalid_certs(ssl_params.ssl_accept_mode == SslAcceptMode::AcceptInvalidCerts);

    if let Some(identity_file) = &ssl_params.identity_file {
        let identity = fs::read(identity_file).map_err(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: format!("identity file not found ({error})"),
            }))
            .build()
        })?;
        let password = ssl_params.identity_password.0.as_deref().unwrap_or("");
        let identity = Identity::from_pkcs12(&identity, password).map_err(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: error.to_string(),
            }))
            .build()
        })?;
        tls_builder.identity(identity);
    }

    tls_builder
        .build()
        .map_err(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: error.to_string(),
            }))
            .build()
        })
        .map(MakeTlsConnector::new)
}

impl_default_TransactionCapable!(KingbaseOracle);

#[async_trait]
impl Queryable for KingbaseOracle {
    async fn query(&self, query: Query<'_>) -> crate::Result<ResultSet> {
        let (sql, params) = KingbaseOracleVisitor::build(query)?;
        self.query_raw_typed(sql.as_str(), &params).await
    }

    async fn query_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet> {
        metrics::query(
            "kingbase_oracle.query",
            DB_SYSTEM_NAME,
            sql,
            params,
            move || async move { self.query_raw_impl(sql, params, &[]).await },
        )
        .await
    }

    async fn query_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet> {
        metrics::query(
            "kingbase_oracle.query",
            DB_SYSTEM_NAME,
            sql,
            params,
            move || async move {
                self.query_raw_impl(sql, params, &conversion::params_to_types(params))
                    .await
            },
        )
        .await
    }

    async fn execute(&self, query: Query<'_>) -> crate::Result<u64> {
        let (sql, params) = KingbaseOracleVisitor::build(query)?;
        self.execute_raw_typed(sql.as_str(), &params).await
    }

    async fn execute_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64> {
        metrics::query(
            "kingbase_oracle.query",
            DB_SYSTEM_NAME,
            sql,
            params,
            move || async move { self.execute_raw_impl(sql, params, &[]).await },
        )
        .await
    }

    async fn execute_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64> {
        metrics::query(
            "kingbase_oracle.query",
            DB_SYSTEM_NAME,
            sql,
            params,
            move || async move {
                self.execute_raw_impl(sql, params, &conversion::params_to_types(params))
                    .await
            },
        )
        .await
    }

    async fn raw_cmd(&self, command: &str) -> crate::Result<()> {
        metrics::query(
            "kingbase_oracle.query",
            DB_SYSTEM_NAME,
            command,
            &[],
            move || async move {
                self.perform_io(self.client.simple_query(command)).await?;
                Ok(())
            },
        )
        .await
    }

    async fn version(&self) -> crate::Result<Option<String>> {
        let result = self.query_raw("SELECT version()", &[]).await?;
        Ok(result
            .first()
            .and_then(|row| row.get("version").and_then(|value| value.to_string())))
    }

    async fn describe_query(&self, sql: &str) -> crate::Result<DescribedQuery> {
        let statement = self.perform_io(self.client.prepare_typed(sql, &[])).await?;
        let columns = statement
            .columns()
            .iter()
            .map(|column| {
                DescribedColumn::new_named(column.name(), column_type_from_type(column.type_())).is_nullable(true)
            })
            .collect();
        let parameters = statement
            .params()
            .iter()
            .enumerate()
            .map(|(index, typ)| DescribedParameter::new_unnamed(index, column_type_from_type(typ)))
            .collect();

        Ok(DescribedQuery {
            columns,
            parameters,
            enum_names: None,
        })
    }

    fn is_healthy(&self) -> bool {
        self.is_healthy.load(Ordering::SeqCst)
    }

    async fn server_reset_query(&self, transaction: &dyn Transaction) -> crate::Result<()> {
        if self.pg_bouncer {
            transaction.raw_cmd("DEALLOCATE ALL").await
        } else {
            Ok(())
        }
    }

    async fn set_tx_isolation_level(&self, isolation_level: IsolationLevel) -> crate::Result<()> {
        if !matches!(
            isolation_level,
            IsolationLevel::ReadCommitted | IsolationLevel::Serializable
        ) {
            return Err(Error::builder(ErrorKind::invalid_isolation_level(&isolation_level)).build());
        }

        self.raw_cmd(&format!("SET TRANSACTION ISOLATION LEVEL {isolation_level}"))
            .await
    }

    fn requires_isolation_first(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn issue_46_oracle_server_supports_native_on_conflict() {
        use crate::{prelude::Queryable, single::Quaint, tests::test_api::kingbase_oracle::CONN_STR};
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd("CREATE TEMPORARY TABLE issue46(id INT PRIMARY KEY, name VARCHAR2(20))")
            .await
            .unwrap();
        let rows = conn
            .query_raw(
                "INSERT INTO issue46 VALUES(1,'first'),(2,'second') ON CONFLICT DO NOTHING RETURNING id",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        let rows = conn.query_raw("INSERT INTO issue46 VALUES(1,'unused') ON CONFLICT(id) DO UPDATE SET id=3,name='updated' WHERE issue46.id=1 RETURNING CAST(id AS BIGINT),name", &[]).await.unwrap();
        assert_eq!(rows.first().unwrap()[0].as_integer(), Some(3));
        assert_eq!(rows.first().unwrap()[1].as_str(), Some("updated"));
        assert!(conn
            .query_raw(
                "INSERT INTO issue46 VALUES(3,'ignored') ON CONFLICT(id) DO NOTHING RETURNING id",
                &[]
            )
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn issue_18_server_foreign_key_errors_keep_the_constraint_name() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd(r#"CREATE TEMPORARY TABLE "v5_fk_parent" (id INTEGER PRIMARY KEY);
          CREATE TEMPORARY TABLE "v5_fk_child" (parent INTEGER, CONSTRAINT "v5_fk_constraint" FOREIGN KEY (parent) REFERENCES "v5_fk_parent"(id))"#).await.unwrap();
        let error = conn
            .query_raw(
                r#"INSERT INTO "v5_fk_child" VALUES ($1)"#,
                &[crate::ast::Value::int32(99)],
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error.kind(), ErrorKind::ForeignKeyConstraintViolation { constraint: crate::error::DatabaseConstraint::Index(name) } if name == "v5_fk_constraint"),
            "{error:?}"
        );
        assert_eq!(error.original_code(), Some("23503"));
    }

    use super::*;
    use crate::{single::Quaint, tests::test_api::kingbase_oracle::CONN_STR};

    #[tokio::test]
    async fn issue_3_socket_timeout_covers_result_rows() {
        let mut url = url::Url::parse(CONN_STR.as_str()).unwrap();
        url.query_pairs_mut().append_pair("socket_timeout", "1");
        let connection = KingbaseOracle::new(KingbaseOracleUrl::new(url).unwrap()).await.unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            connection.query_raw("SELECT i AS value, REPEAT('x', 8192) AS padding, pg_sleep(CASE WHEN i = 128 THEN 2 ELSE 0 END)::TEXT AS delay FROM generate_series(1, 128) AS i", &[]),
        )
        .await
        .expect("query result collection exceeded the socket timeout guard");
        let Err(error) = result else {
            panic!("query returned rows instead of honoring socket_timeout");
        };
        assert!(matches!(error.kind(), ErrorKind::SocketTimeout), "{error:?}");
        connection.close().await;
    }

    #[tokio::test]
    async fn issue_3_disconnect_during_result_read_marks_connection_unhealthy() {
        let url = KingbaseOracleUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap();
        let connection = KingbaseOracle::new(url).await.unwrap();
        let observer = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let pid = connection
            .query_raw("SELECT pg_backend_pid() AS pid", &[])
            .await
            .unwrap();
        let pid = pid.first().unwrap()[0].as_i32().unwrap();
        let query = connection.query_raw("SELECT i AS value, REPEAT('x', 8192) AS padding, pg_sleep(CASE WHEN i = 128 THEN 10 ELSE 0 END)::TEXT AS delay FROM generate_series(1, 128) AS i /* issue_3_result_read */", &[]);
        let interrupt = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let active = observer
                        .query_raw(
                            &format!(
                                "SELECT query, wait_event FROM sys_stat_activity WHERE pid = {pid} AND state = 'active'"
                            ),
                            &[],
                        )
                        .await
                        .unwrap();
                    if active.first().is_some_and(|row| {
                        row[0].as_str().is_some_and(|sql| sql.contains("issue_3_result_read"))
                            && row[1]
                                .as_str()
                                .is_some_and(|event| event.to_ascii_lowercase().contains("sleep"))
                    }) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the test query did not start executing");
            // Drop only this test connection's transport after execution starts.
            connection.handle.abort();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(7), async { tokio::join!(query, interrupt) })
            .await
            .expect("disconnect did not unblock result collection");
        let error = result.unwrap_err();
        assert!(error.is_closed(), "{error:?}");
        assert!(!connection.is_healthy(), "closed query connection was left healthy");
    }
}

#[cfg(test)]
mod remaining_issue_tests {
    use crate::{prelude::Queryable, single::Quaint, tests::test_api::kingbase_oracle::CONN_STR, Value};
    #[tokio::test]
    async fn issue_35_raw_and_varbinary_roundtrip_with_metadata() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let raw = conn.query_raw("SELECT EXISTS(SELECT 1 FROM sys_type t JOIN sys_namespace n ON n.oid=t.typnamespace WHERE n.nspname='sys' AND t.typname='raw')", &[]).await.unwrap();
        let mut natives = vec!["VARBINARY(16)"];
        if raw.first().unwrap()[0].as_bool() == Some(true) {
            natives.push("RAW(16)");
        } else {
            eprintln!("RAW extension type is absent on this R2 instance; its codec and metadata are covered by issue_35_varbinary_and_dynamic_raw_use_bytes_codecs_and_metadata.");
        }
        for native in natives {
            conn.raw_cmd(&format!("CREATE TEMPORARY TABLE issue35(value {native})"))
                .await
                .unwrap();
            conn.execute_raw(
                "INSERT INTO issue35(value) VALUES ($1)",
                &[Value::bytes(vec![0, 1, 0x80, 0xff])],
            )
            .await
            .unwrap();
            let rows = conn.query_raw("SELECT value FROM issue35", &[]).await.unwrap();
            assert_eq!(rows.types(), vec![crate::connector::ColumnType::Bytes]);
            assert_eq!(rows.first().unwrap()[0].as_bytes(), Some([0, 1, 0x80, 0xff].as_slice()));
            assert_eq!(
                conn.query_raw("SELECT value FROM issue35 WHERE 1=0", &[])
                    .await
                    .unwrap()
                    .types(),
                rows.types()
            );
            conn.raw_cmd("DROP TABLE issue35").await.unwrap();
        }
    }
    #[tokio::test]
    async fn issue_36_unicode_character_parameters_use_text() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let rows = conn
            .query_raw_typed("SELECT $1", &[Value::character('中')])
            .await
            .unwrap();
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("中"));
    }
}

#[cfg(test)]
mod native_upsert_regressions {
    use crate::{
        ast::{Insert, OnConflict, Update},
        prelude::*,
        single::Quaint,
        tests::test_api::kingbase_oracle::CONN_STR,
    };
    #[tokio::test]
    async fn issue_46_native_upsert_ast_supports_returning_and_conflict_column_updates() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd("CREATE TEMPORARY TABLE issue46_ast(id INT PRIMARY KEY, name VARCHAR2(20))")
            .await
            .unwrap();
        let insert: Insert<'_> = Insert::multi_into("issue46_ast", ["id", "name"])
            .values((1, "first"))
            .values((2, "second"))
            .into();
        let rows = conn
            .query(
                insert
                    .on_conflict(OnConflict::DoNothing)
                    .returning(["id", "name"])
                    .into(),
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        let insert: Insert<'_> = Insert::single_into("issue46_ast")
            .value("id", 1)
            .value("name", "unused")
            .into();
        let update = Update::table("issue46_ast")
            .set("name", "updated")
            .so_that(("issue46_ast", "id").equals(1));
        let rows = conn
            .query(
                insert
                    .on_conflict(OnConflict::Update(update, vec!["id".into()]))
                    .returning(["name"])
                    .into(),
            )
            .await
            .unwrap();
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("updated"));
        let insert: Insert<'_> = Insert::single_into("issue46_ast")
            .value("id", 1)
            .value("name", "ignored")
            .into();
        let rows = conn
            .query(
                insert
                    .on_conflict(OnConflict::Update(Update::table("issue46_ast"), vec!["id".into()]))
                    .returning(["id"])
                    .into(),
            )
            .await
            .unwrap();
        assert!(rows.is_empty());
        let insert: Insert<'_> = Insert::single_into("issue46_ast")
            .value("id", 1)
            .value("name", "unused")
            .into();
        let update = Update::table("issue46_ast").set("id", 3).set("name", "moved");
        let rows = conn
            .query(
                insert
                    .on_conflict(OnConflict::Update(update, vec!["id".into()]))
                    .returning(["name"])
                    .into(),
            )
            .await
            .unwrap();
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("moved"));
    }
}
