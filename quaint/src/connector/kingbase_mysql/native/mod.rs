//! Native KingbaseES connector for the MySQL-compatible provider.
//!
//! Kingbase speaks the PostgreSQL wire protocol, but this connector is kept
//! separate from the PostgreSQL connector so provider-specific URL routing and
//! value conversion do not change the existing PostgreSQL path.

mod column_type;
mod conversion;
mod error;
mod transaction;

use column_type::column_type_from_column;

use crate::{
    ast::{Query, Value},
    connector::{
        metrics, queryable::*, timeout, ColumnType, DescribedColumn, DescribedParameter, DescribedQuery,
        IsolationLevel, ResultSet, Transaction,
    },
    error::{Error, ErrorKind, NativeErrorKind},
    visitor::KingbaseMysql as KingbaseMysqlVisitor,
};
use async_trait::async_trait;
use futures::{future::FutureExt, Future, StreamExt};
use kingbase_tokio_postgres::{
    config::{ChannelBinding, LoadBalanceHosts, SslMode, SslNegotiation, TargetSessionAttrs},
    Config,
};
use native_tls::{Certificate, Identity, TlsConnector};
use percent_encoding::percent_decode;
use std::{
    collections::HashMap,
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};
use tokio::{sync::Mutex, task::JoinHandle};
use tracing_futures::WithSubscriber;

use super::{
    url::{SslAcceptMode, SslParams},
    KingbaseMysqlUrl,
};
use kingbase_postgres_native_tls::MakeTlsConnector;
use kingbase_tokio_postgres::{types::Type, Client, Statement};

const DB_SYSTEM_NAME: &str = "kingbase";

const INDEX_NAMES_SQL: &str = "SELECT n.nspname, c.relname, d.description \
    FROM sys_catalog.sys_class c \
    JOIN sys_catalog.sys_namespace n ON n.oid=c.relnamespace \
    JOIN sys_catalog.sys_description d ON d.objoid=c.oid AND d.objsubid=0 \
    AND d.classoid=(SELECT classid FROM sys_catalog.sys_get_object_address(\
        'view', ARRAY['sys_catalog','sys_class'], ARRAY[]::text[])) \
    WHERE c.relkind IN ('i','I') AND d.description LIKE 'prisma:logical-index:%'";

/// A native Kingbase connection using the Kingbase MySQL SQL visitor.
pub struct KingbaseMysql {
    client: Client,
    backslash_escapes: Arc<RwLock<bool>>,
    operation: Mutex<()>,
    handle: JoinHandle<()>,
    socket_timeout: Option<Duration>,
    pg_bouncer: bool,
    is_healthy: AtomicBool,
    logical_index_names: RwLock<HashMap<(String, String), String>>,
    transaction_active: AtomicBool,
}

impl KingbaseMysqlUrl {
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
                    super::DEFAULT_KINGBASE_MYSQL_PORT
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
        let schema = self.schema().unwrap_or(super::DEFAULT_KINGBASE_MYSQL_SCHEMA);
        if !self.pg_bouncer() {
            config.search_path(format!("\"{}\"", schema.replace('"', "\"\"")));
        }
        Ok(config)
    }
}

impl KingbaseMysql {
    pub async fn new(url: KingbaseMysqlUrl) -> crate::Result<Self> {
        let config = url.to_config()?;
        let tls = make_tls_connector(url.ssl_params())?;
        let (client, mut connection) = timeout::connect(url.connect_timeout(), config.connect(tls)).await?;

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
                    tracing::error!("Error in Kingbase connection: {error:?}");
                }
            })
            .with_current_subscriber(),
        );

        if client.compatible_mode() != kingbase_tokio_postgres::CompatibleMode::Mysql {
            return Err(Error::builder(ErrorKind::QueryInvalidInput(format!(
                "kingbase-mysql requires Mysql compatibility mode; the driver detected {:?}. Verify database_mode and mode-detection permissions.", client.compatible_mode(),
            ))).build());
        }

        if url.pg_bouncer() {
            let schema = url.schema().unwrap_or(super::DEFAULT_KINGBASE_MYSQL_SCHEMA);
            let sql = format!("SET search_path = \"{}\"", schema.replace('"', "\"\""));
            timeout::socket(url.socket_timeout(), client.simple_query(&sql)).await?;
        }

        Ok(Self {
            client,
            backslash_escapes,
            operation: Mutex::new(()),
            handle,
            socket_timeout: url.socket_timeout(),
            pg_bouncer: url.pg_bouncer(),
            is_healthy: AtomicBool::new(true),
            logical_index_names: RwLock::new(HashMap::new()),
            transaction_active: AtomicBool::new(false),
        })
    }

    async fn refresh_index_names(&self) {
        // Error decoration must never replace the original database error.
        if let Ok(rows) = timeout::socket(self.socket_timeout, self.client.query(INDEX_NAMES_SQL, &[])).await {
            let mut names = self.logical_index_names.write().unwrap();
            names.clear();
            for row in rows {
                let description: &str = row.get(2);
                if let Some(logical) = description
                    .strip_prefix("prisma:logical-index:")
                    .filter(|s| !s.is_empty())
                {
                    names.insert((row.get(0), row.get(1)), logical.to_owned());
                }
            }
        }
    }

    async fn map_driver_error(&self, error: kingbase_tokio_postgres::Error) -> Error {
        if let Some((schema, index, db_error)) = error.as_db_error().and_then(|db_error| {
            let (schema, index) = (db_error.schema()?, db_error.constraint()?);
            (db_error.code().code() == "23505" && index.starts_with("_prisma_idx_"))
                .then_some((schema, index, db_error))
        }) {
            let key = (schema.to_owned(), index.to_owned());
            if !self.transaction_active.load(Ordering::SeqCst) {
                // An autocommit connection may outlive migrations on another session.
                self.refresh_index_names().await;
            }
            let logical = self.logical_index_names.read().unwrap().get(&key).cloned();
            if let Some(logical) = logical {
                let mut mapped = super::error::KingbaseError::from(db_error);
                mapped.constraint = Some(logical);
                return mapped.into();
            }
        }
        error.into()
    }

    async fn perform_io<F, T>(&self, fut: F) -> crate::Result<T>
    where
        F: Future<Output = Result<T, kingbase_tokio_postgres::Error>>,
    {
        // Time out the user operation separately so error decoration cannot
        // replace an already-received constraint violation with a timeout.
        let result = timeout::socket(self.socket_timeout, async { Ok::<_, Error>(fut.await) }).await?;
        let result = match result {
            Ok(value) => Ok(value),
            Err(error) => Err(self.map_driver_error(error).await),
        };
        match result {
            Err(error) if error.is_closed() => {
                self.is_healthy.store(false, Ordering::SeqCst);
                Err(error)
            }
            result => result,
        }
    }

    fn check_bind_variables_len(&self, params: &[Value<'_>]) -> crate::Result<()> {
        if params.len() > i16::MAX as usize {
            Err(Error::builder(ErrorKind::QueryInvalidInput(format!(
                "too many bind variables in prepared statement, expected maximum of {}, received {}",
                i16::MAX,
                params.len()
            )))
            .build())
        } else {
            Ok(())
        }
    }

    async fn prepare_statement(
        &self,
        sql: &str,
        params: &[Value<'_>],
        types: Option<&[Type]>,
    ) -> crate::Result<Statement> {
        check_kingbase_parameter_count_with_string_mode(
            sql,
            params.len(),
            true,
            *self.backslash_escapes.read().unwrap(),
        )?;
        let mut hints = types.unwrap_or_default().to_vec();
        let mut infer_datetime = false;
        for (parameter, hint) in params.iter().zip(&mut hints) {
            if matches!(&parameter.typed, crate::ast::ValueType::DateTime(Some(_))) && *hint == Type::MYSQL_DATETIME {
                // JavaScript Date also carries DATE and TIME query parameters.
                *hint = Type::UNKNOWN;
                infer_datetime = true;
            }
        }

        // Failed type inference must not abort an interactive transaction before
        // we can retry with the previous DATETIME hint.
        let savepoint = (infer_datetime && self.transaction_active.load(Ordering::SeqCst))
            .then(|| format!("prisma_datetime_prepare_{}", uuid::Uuid::new_v4().simple()));
        if let Some(name) = &savepoint {
            self.perform_io(self.client.simple_query(&format!("SAVEPOINT {name}")))
                .await?;
        }
        let result = async {
            let mut statement = loop {
                match self.perform_io(self.client.prepare_typed(sql, &hints)).await {
                    Ok(statement) => break statement,
                    Err(error) => {
                        if !infer_datetime || !matches!(error.original_code(), Some("42P18" | "42P08" | "42725")) {
                            return Err(error);
                        }
                        // Indeterminate-parameter errors identify the unresolved $N,
                        // even in localized messages. Keep other column-inferred types.
                        let unresolved = (error.original_code() == Some("42P18"))
                            .then(|| {
                                error.original_message()?.split('$').skip(1).find_map(|tail| {
                                    tail.chars()
                                        .take_while(char::is_ascii_digit)
                                        .collect::<String>()
                                        .parse::<usize>()
                                        .ok()?
                                        .checked_sub(1)
                                })
                            })
                            .flatten();
                        let mut fallback = hints.clone();
                        for (index, (parameter, hint)) in params.iter().zip(&mut fallback).enumerate() {
                            if matches!(&parameter.typed, crate::ast::ValueType::DateTime(Some(_)))
                                && *hint == Type::UNKNOWN
                                && unresolved.map_or(true, |unresolved| unresolved == index)
                            {
                                *hint = Type::MYSQL_DATETIME;
                            }
                        }
                        if fallback == hints {
                            return Err(error);
                        }
                        if let Some(name) = &savepoint {
                            self.perform_io(self.client.simple_query(&format!("ROLLBACK TO SAVEPOINT {name}")))
                                .await?;
                        }
                        hints = fallback;
                    }
                }
            };

            // Unconstrained or non-temporal contexts retain the previous DATETIME
            // binding. Concrete temporal columns keep the database-inferred type.
            let mut refined = statement.params().to_vec();
            let mut changed = false;
            for (index, (parameter, typ)) in params.iter().zip(&mut refined).enumerate() {
                if parameter.is_null() {
                    continue;
                }
                let replacement = if matches!(&parameter.typed, crate::ast::ValueType::DateTime(_))
                    && types.and_then(|types| types.get(index)) == Some(&Type::MYSQL_DATETIME)
                {
                    if matches!(
                        *typ,
                        Type::DATE
                            | Type::MYSQL_SYS_DATE
                            | Type::TIME
                            | Type::MYSQL_SYS_TIME
                            | Type::TIMETZ
                            | Type::TIMESTAMP
                            | Type::TIMESTAMPTZ
                            | Type::MYSQL_DATETIME
                            | Type::MYSQL_SYS_TIMESTAMP
                    ) {
                        continue;
                    }
                    Type::MYSQL_DATETIME
                } else if *typ == Type::TEXT && parameter.native_column_type.as_ref().is_some_and(|native| {
                    native.name == "BIT"
                        && match native.length {
                            Some(crate::ast::TypeDataLength::Constant(width)) => width > 53,
                            _ => {
                                matches!(&parameter.typed, crate::ast::ValueType::Bytes(Some(bytes)) if bytes.len() > 6)
                            }
                        }
                }) {
                    // KES compares BIT against text through floating point, losing
                    // precision above 2^53. Rebind wide BIT parameters exactly.
                    Type::MYSQL_SYS_BIT
                } else if types.is_none() && *typ == Type::TEXT {
                    match &parameter.typed {
                        crate::ast::ValueType::Int32(_) => Type::INT4,
                        crate::ast::ValueType::Int64(_) => Type::INT8,
                        // MySQL evaluates FLOAT query parameters as doubles.
                        crate::ast::ValueType::Float(_) | crate::ast::ValueType::Double(_) => Type::FLOAT8,
                        crate::ast::ValueType::Numeric(_) => Type::NUMERIC,
                        _ => continue,
                    }
                } else {
                    continue;
                };
                *typ = replacement;
                changed = true;
            }
            if changed {
                statement = self.perform_io(self.client.prepare_typed(sql, &refined)).await?;
            }
            for typ in statement
                .params()
                .iter()
                .chain(statement.columns().iter().map(|column| column.type_()))
            {
                column_type::ensure_supported_type(typ)?;
            }

            if statement.params().len() != params.len() {
                return Err(Error::builder(ErrorKind::IncorrectNumberOfParameters {
                    expected: statement.params().len(),
                    actual: params.len(),
                })
                .build());
            }

            Ok(statement)
        }
        .await;

        if let Some(name) = &savepoint {
            if result.is_err() {
                self.perform_io(self.client.simple_query(&format!("ROLLBACK TO SAVEPOINT {name}")))
                    .await?;
            }
            self.perform_io(self.client.simple_query(&format!("RELEASE SAVEPOINT {name}")))
                .await?;
        }

        result
    }

    async fn query_raw_impl(
        &self,
        sql: &str,
        params: &[Value<'_>],
        types: Option<&[Type]>,
    ) -> crate::Result<ResultSet> {
        // Keep the INSERT and its connection-local LAST_INSERT_ID() together.
        let _operation = self.operation.lock().await;
        self.check_bind_variables_len(params)?;
        let converted_params = conversion::conv_params(params)?;
        let statement = self.prepare_statement(sql, params, types).await?;
        let rows = self
            .perform_io(self.client.query(&statement, &converted_params))
            .await?;

        let names = statement
            .columns()
            .iter()
            .map(|column| column.name().to_owned())
            .collect::<Vec<_>>();
        let types = statement
            .columns()
            .iter()
            .map(column_type_from_column)
            .collect::<Vec<_>>();
        let mut result = ResultSet::new(names, types, Vec::new());

        for row in rows {
            result.rows.push(row.get_result_row()?);
        }

        if is_insert_statement(sql) {
            let row = self
                .perform_io(self.client.query_one("SELECT CAST(LAST_INSERT_ID() AS CHAR)", &[]))
                .await?;
            let id: String = row.try_get(0)?;
            let id = id.parse::<u64>().map_err(|error| {
                Error::builder(ErrorKind::conversion(format!("Invalid last insert id: {error}"))).build()
            })?;
            result.set_last_insert_id(id);
        }
        Ok(result)
    }

    /// Closes the connection and waits for its background task.
    pub async fn close(self) {
        drop(self.client);
        self.handle.await.expect("Kingbase connection task panicked");
    }
}

fn is_insert_statement(mut sql: &str) -> bool {
    loop {
        sql = sql.trim_start();
        if sql.starts_with("--") || sql.starts_with('#') {
            sql = sql.find('\n').map_or("", |end| &sql[end + 1..]);
        } else if let Some(rest) = sql.strip_prefix("/*") {
            let mut depth = 1;
            sql = rest;
            while !sql.is_empty() && depth > 0 {
                if let Some(rest) = sql.strip_prefix("/*") {
                    depth += 1;
                    sql = rest;
                } else if let Some(rest) = sql.strip_prefix("*/") {
                    depth -= 1;
                    sql = rest;
                } else {
                    sql = &sql[sql.chars().next().unwrap().len_utf8()..];
                }
            }
        } else {
            let token = sql
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                .next()
                .unwrap_or("");
            return token.eq_ignore_ascii_case("INSERT") || token.eq_ignore_ascii_case("REPLACE");
        }
    }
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

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn issue_18_server_foreign_key_errors_keep_the_constraint_name() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd(r#"CREATE TEMPORARY TABLE `v5_fk_parent` (id INTEGER PRIMARY KEY);
          CREATE TEMPORARY TABLE `v5_fk_child` (parent INTEGER, CONSTRAINT `v5_fk_constraint` FOREIGN KEY (parent) REFERENCES `v5_fk_parent`(id))"#).await.unwrap();
        let error = conn
            .query_raw(
                r#"INSERT INTO `v5_fk_child` VALUES (?)"#,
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

    #[tokio::test]
    async fn issue_14_overflowing_numeric_parameters_do_not_write_infinity_or_rows() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd("CREATE TEMPORARY TABLE v5_issue14 (f FLOAT, d DOUBLE, n DECIMAL(20,4))")
            .await
            .unwrap();
        for (column, value) in [
            ("f", Value::double(1e100)),
            ("f", Value::numeric("1e100".parse::<bigdecimal::BigDecimal>().unwrap())),
            ("d", Value::numeric("1e1000".parse::<bigdecimal::BigDecimal>().unwrap())),
            ("n", Value::double(f64::NAN)),
        ] {
            let error = conn
                .query_raw(&format!("INSERT INTO v5_issue14 ({column}) VALUES (?)"), &[value])
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error.kind(),
                    ErrorKind::ConversionError(_) | ErrorKind::ValueOutOfRange { .. }
                ),
                "{error:?}"
            );
        }
        assert!(conn
            .query_raw("SELECT f FROM v5_issue14", &[])
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn issue_16_unsigned_columns_accept_consistent_scalar_text_parameters() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        conn.raw_cmd("CREATE TEMPORARY TABLE v5_issue16 (id INT, a INT UNSIGNED, b BIGINT UNSIGNED)")
            .await
            .unwrap();
        for (id, value, expected) in [
            (
                1,
                Value::numeric("42.000".parse::<bigdecimal::BigDecimal>().unwrap()),
                42,
            ),
            (2, Value::double(42.0), 42),
            (3, Value::float(42.0), 42),
            (4, Value::boolean(true), 1),
            (5, Value::boolean(false), 0),
        ] {
            conn.query_raw(
                "INSERT INTO v5_issue16 VALUES (?, ?, ?)",
                &[Value::int32(id), value.clone(), value],
            )
            .await
            .unwrap();
            let rows = conn
                .query_raw(
                    "SELECT CAST(a AS BIGINT), CAST(b AS BIGINT) FROM v5_issue16 WHERE id = ?",
                    &[Value::int32(id)],
                )
                .await
                .unwrap();
            let row = rows.first().unwrap();
            assert_eq!(row[0].as_i64(), Some(expected));
            assert_eq!(row[1].as_i64(), Some(expected));
        }
        let maximum = Value::numeric("18446744073709551615".parse::<bigdecimal::BigDecimal>().unwrap());
        conn.query_raw("INSERT INTO v5_issue16 VALUES (6, 0, ?)", &[maximum.clone()])
            .await
            .unwrap();
        let rows = conn
            .query_raw("SELECT CAST(b AS CHAR) FROM v5_issue16 WHERE b = ?", &[maximum])
            .await
            .unwrap();
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("18446744073709551615"));
    }

    #[tokio::test]
    async fn issue_17_temporal_values_work_in_raw_string_contexts() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let instant = chrono::DateTime::parse_from_rfc3339("2024-07-31T14:37:36.123456Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for (value, expected) in [
            (Value::datetime(instant), instant.to_rfc3339()),
            (Value::date(instant.date_naive()), instant.date_naive().to_string()),
            (Value::time(instant.time()), instant.time().to_string()),
        ] {
            let result = conn.query_raw("SELECT CONCAT(?, '') AS value", &[value]).await.unwrap();
            assert_eq!(result.first().unwrap()[0].as_str(), Some(expected.as_str()));
        }
    }

    #[tokio::test]
    async fn issue_20_typed_unicode_characters_roundtrip_without_truncation() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        for character in ['a', '中', 'é', '🙂'] {
            let result = conn
                .query_raw_typed("SELECT ? AS value", &[Value::character(character)])
                .await
                .unwrap();
            assert_eq!(
                result.first().unwrap()[0].as_str(),
                Some(character.to_string().as_str())
            );
        }
    }

    use super::*;
    use crate::{connector::Queryable, single::Quaint, tests::test_api::kingbase_mysql::CONN_STR};

    #[tokio::test]
    async fn issue_3_socket_timeout_covers_result_rows() {
        let mut url = url::Url::parse(CONN_STR.as_str()).unwrap();
        url.query_pairs_mut().append_pair("socket_timeout", "1");
        let connection = KingbaseMysql::new(KingbaseMysqlUrl::new(url).unwrap()).await.unwrap();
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
        let url = KingbaseMysqlUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap();
        let connection = KingbaseMysql::new(url).await.unwrap();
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

    #[test]
    fn insert_classification_ignores_comments_and_literals() {
        for sql in [
            "INSERT INTO t VALUES (?)",
            "replace into t values (?)",
            " /* a /* nested */ b */ -- c\n # d\n INSERT INTO t VALUES (?)",
        ] {
            assert!(is_insert_statement(sql));
        }
        for sql in [
            "SELECT 'INSERT'",
            "/* INSERT */ SELECT 1",
            "-- INSERT",
            "INSERTION",
            "/* unclosed",
        ] {
            assert!(!is_insert_statement(sql));
        }
    }

    #[tokio::test]
    async fn inserts_return_v5_last_insert_id_on_the_same_connection() {
        use crate::ast::Insert;
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let table = format!("v5_insert_ids_{}", uuid::Uuid::new_v4().simple());
        connection
            .raw_cmd(&format!(
                "CREATE TEMPORARY TABLE `{table}` (id INT AUTO_INCREMENT PRIMARY KEY, value INT UNIQUE)"
            ))
            .await
            .unwrap();
        let result = connection
            .query(Insert::single_into(table.as_str()).value("value", 11).into())
            .await
            .unwrap();
        assert_eq!(result.last_insert_id(), Some(1));
        let result = connection
            .query_raw(
                &format!("/* v5 */ INSERT INTO `{table}` (value) VALUES (?), (?)"),
                &[Value::int32(12), Value::int32(13)],
            )
            .await
            .unwrap();
        assert_eq!(result.last_insert_id(), Some(2));
        let select = connection.query_raw("SELECT 1", &[]).await.unwrap();
        assert_eq!(select.last_insert_id(), None);

        let outcomes = futures::future::join_all((20..32).map(|value| {
            let connection = &connection;
            let table = &table;
            async move {
                let result = connection
                    .query(Insert::single_into(table.as_str()).value("value", value).into())
                    .await
                    .unwrap();
                (value, result.last_insert_id().unwrap())
            }
        }))
        .await;
        for (value, id) in outcomes {
            let row = connection
                .query_raw(
                    &format!("SELECT value FROM `{table}` WHERE id = ?"),
                    &[Value::int64(id as i64)],
                )
                .await
                .unwrap();
            assert_eq!(row.first().unwrap()[0].as_i32(), Some(value));
        }
        let tx = connection.start_transaction(None).await.unwrap();
        let result = tx
            .query(Insert::single_into(table.as_str()).value("value", 99).into())
            .await
            .unwrap();
        assert!(result.last_insert_id().is_some());
        tx.rollback().await.unwrap();
        let rows = connection
            .query_raw(&format!("SELECT value FROM `{table}` WHERE value = 99"), &[])
            .await
            .unwrap();
        assert!(rows.is_empty());
    }

    #[tokio::test]
    async fn pooled_connection_routes_to_kingbase_mysql() {
        let pool = crate::pooled::Quaint::builder(CONN_STR.as_str()).unwrap().build();
        let connection = pool.check_out().await.unwrap();
        let result = connection
            .query_raw_typed("SELECT ? AS value", &[Value::int32(42)])
            .await
            .unwrap();
        assert_eq!(result.first().unwrap()[0].as_i32(), Some(42));
    }

    #[tokio::test]
    async fn timestamps_preserve_utc_in_binary_and_json_results() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        // This test compares UTC JSON text. The caller, not the connector, selects the session zone.
        connection.raw_cmd("SET TIME ZONE 'UTC'").await.unwrap();
        let table = format!("r3_timestamp_{}", uuid::Uuid::new_v4().simple());
        connection
            .raw_cmd(&format!(
                "CREATE TEMPORARY TABLE `{table}` (ts TIMESTAMP(3), dt DATETIME(3))"
            ))
            .await
            .unwrap();
        let instant = chrono::DateTime::parse_from_rfc3339("2016-09-24T14:01:30.213Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        connection
            .execute_raw(
                &format!("INSERT INTO `{table}` VALUES (?, ?)"),
                &[Value::datetime(instant), Value::datetime(instant)],
            )
            .await
            .unwrap();
        let rows = connection
            .query_raw(
                &format!("SELECT ts, dt, JSON_OBJECT('ts', ts, 'dt', dt) FROM `{table}`"),
                &[],
            )
            .await
            .unwrap();
        let row = rows.first().unwrap();
        assert_eq!(row[0].as_datetime(), Some(instant));
        assert_eq!(row[1].as_datetime(), Some(instant));
        let json = row[2].as_json().unwrap();
        assert_eq!(json["ts"], json["dt"]);
        assert_eq!(json["ts"], "2016-09-24 14:01:30.213000");
    }

    #[tokio::test]
    async fn connections_preserve_configured_timezones_and_timestamp_instants() {
        let base_url = url::Url::parse(CONN_STR.as_str()).unwrap();
        let options = base_url
            .query_pairs()
            .find(|(name, _)| name == "options")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let parameters = base_url
            .query_pairs()
            .filter(|(name, _)| name != "options")
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        let instant = chrono::DateTime::parse_from_rfc3339("2016-09-24T14:01:30.213Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        for (timezone, expected_json_time) in [
            ("UTC", "2016-09-24 14:01:30.213000"),
            ("Asia/Shanghai", "2016-09-24 22:01:30.213000"),
            ("America/New_York", "2016-09-24 10:01:30.213000"),
        ] {
            let mut url = base_url.clone();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(parameters.clone())
                .append_pair("options", &format!("{options}\t-c\ttimezone={timezone}"));
            let connection = Quaint::new(url.as_str()).await.unwrap();
            let zone = connection.query_raw("SHOW TIME ZONE", &[]).await.unwrap();
            assert_eq!(zone.first().unwrap()[0].as_str(), Some(timezone));

            let table = format!("r3_session_zone_{}", uuid::Uuid::new_v4().simple());
            connection
                .raw_cmd(&format!("CREATE TEMPORARY TABLE `{table}` (ts TIMESTAMP(3))"))
                .await
                .unwrap();
            connection
                .execute_raw(
                    &format!("INSERT INTO `{table}` VALUES (?)"),
                    &[Value::datetime(instant)],
                )
                .await
                .unwrap();
            let rows = connection
                .query_raw(&format!("SELECT ts, JSON_OBJECT('ts', ts) FROM `{table}`"), &[])
                .await
                .unwrap();
            let row = rows.first().unwrap();
            assert_eq!(row[0].as_datetime(), Some(instant));
            // Raw JSON follows the database session zone, just as it does with the V7 adapter.
            assert_eq!(row[1].as_json().unwrap()["ts"], expected_json_time);

            // Relation queries use this AST path. Its JSON timestamp must represent
            // the same UTC time as the direct read, independently of the session zone.
            let timestamp = crate::ast::Column::from("ts")
                .type_family(crate::ast::TypeFamily::DateTime)
                .native_column_type(Some("TIMESTAMP"));
            let query = crate::ast::Select::from_table(table.as_str())
                .value(crate::ast::json_build_object(vec![("ts".into(), timestamp.into())]));
            let normalized = connection.query(query.into()).await.unwrap();
            assert_eq!(
                normalized.first().unwrap()[0].as_json().unwrap()["ts"],
                "2016-09-24 14:01:30.213000"
            );
            let zone = connection.query_raw("SHOW TIME ZONE", &[]).await.unwrap();
            assert_eq!(zone.first().unwrap()[0].as_str(), Some(timezone));
        }
    }

    #[tokio::test]
    async fn r3_tinyint_parameters_reject_overflow_without_inserting_rows() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let table = format!("r3_tinyint_{}", uuid::Uuid::new_v4().simple());
        connection
            .raw_cmd(&format!("CREATE TEMPORARY TABLE `{table}` (value TINYINT)"))
            .await
            .unwrap();
        let insert = format!("INSERT INTO `{table}` VALUES (?)");
        let select = format!("SELECT value FROM `{table}`");

        for integer in [i32::MIN, -129, 128, 255, 256, i32::MAX] {
            for value in [Value::int32(integer), Value::int64(i64::from(integer))] {
                let error = connection
                    .execute_raw(&insert, &[value])
                    .await
                    .expect_err("overflow must be rejected");
                assert!(matches!(error.kind(), ErrorKind::ValueOutOfRange { .. }), "{error:?}");
            }
            let result = connection.query_raw(&select, &[]).await.unwrap();
            assert!(result.is_empty(), "out-of-range value {integer} inserted a row");
        }

        for integer in [-128, -1, 0, 1, 127] {
            connection.execute_raw(&insert, &[Value::int32(integer)]).await.unwrap();
            let result = connection.query_raw(&select, &[]).await.unwrap();
            assert_eq!(result.len(), 1);
            assert_eq!(result.first().unwrap()[0].as_i32(), Some(integer));
            connection.raw_cmd(&format!("DELETE FROM `{table}`")).await.unwrap();
        }

        connection.execute_raw(&insert, &[Value::null_int32()]).await.unwrap();
        let result = connection.query_raw(&select, &[]).await.unwrap();
        assert_eq!(result.len(), 1);
        assert!(result.first().unwrap()[0].is_null());
    }

    #[tokio::test]
    async fn r3_bit_byte_parameters_preserve_non_byte_aligned_values() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        connection.raw_cmd("BEGIN").await.unwrap();
        let outcome = async {
            for (width, bytes, text) in [
                (7, vec![1], "01"),
                (8, vec![0xaa], "aa"),
                (9, vec![1, 1], "0101"),
                (17, vec![1, 1, 1], "010101"),
                (64, vec![0xff; 8], "ffffffffffffffff"),
            ] {
                let table = format!("r3_bits_{}", uuid::Uuid::new_v4().simple());
                connection
                    .raw_cmd(&format!(
                        "CREATE TEMPORARY TABLE `{table}`(id INT PRIMARY KEY,value BIT({width}))"
                    ))
                    .await?;
                connection
                    .execute_raw(
                        &format!("INSERT INTO `{table}` VALUES(1,?)"),
                        &[Value::bytes(bytes.clone())],
                    )
                    .await?;
                // Check binding independently of the driver's BIT result codec.
                let result = connection
                    .query_raw(&format!("SELECT HEX(value) FROM `{table}`"), &[])
                    .await?;
                assert_eq!(result.first().unwrap()[0].as_str().unwrap().to_ascii_lowercase(), text);
                if width >= 8 {
                    let result = connection
                        .query_raw(&format!("SELECT value FROM `{table}`"), &[])
                        .await?;
                    assert_eq!(result.first().unwrap()[0].as_bytes(), Some(bytes.as_slice()));
                }
            }
            Ok::<(), Error>(())
        }
        .await;
        connection.raw_cmd("ROLLBACK").await.unwrap();
        outcome.unwrap();
    }

    #[tokio::test]
    async fn r3_untyped_single_byte_bit_parameters_preserve_boolean_compatibility() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        for width in [1, 7, 8] {
            let table = format!("r3_bit_boolean_{}", uuid::Uuid::new_v4().simple());
            connection
                .raw_cmd(&format!("CREATE TEMPORARY TABLE `{table}` (value BIT({width}))"))
                .await
                .unwrap();
            for byte in [0, 1] {
                connection
                    .execute_raw(
                        &format!("INSERT INTO `{table}` VALUES (?)"),
                        &[Value::bytes(vec![byte])],
                    )
                    .await
                    .unwrap();
                let result = connection
                    .query_raw(&format!("SELECT value FROM `{table}`"), &[])
                    .await
                    .unwrap();
                let value = &result.first().unwrap()[0];
                if width == 1 {
                    assert_eq!(value.as_bool(), Some(byte == 1));
                } else {
                    assert_eq!(value.as_bytes(), Some([byte].as_slice()));
                }
                connection.raw_cmd(&format!("DELETE FROM `{table}`")).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn r3_bit_parameters_use_native_width_for_zero_and_boundary_values() {
        use crate::ast::{Insert, TypeDataLength};

        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        for width in [7_u16, 8, 9, 17, 64] {
            let table = format!("r3_bit_width_{}", uuid::Uuid::new_v4().simple());
            connection
                .raw_cmd(&format!("CREATE TEMPORARY TABLE `{table}` (value BIT({width}))"))
                .await
                .unwrap();
            let max = if width == 64 { u64::MAX } else { (1_u64 << width) - 1 };
            let mut values = vec![None, Some(0), Some(1), Some(max)];
            if width == 64 {
                values.push(Some(420666));
            }
            for number in values {
                let expected = number.map(|number| number.to_be_bytes()[8 - usize::from(width.div_ceil(8))..].to_vec());
                let parameter = match &expected {
                    Some(bytes) => Value::bytes(bytes.clone()),
                    None => Value::null_bytes(),
                }
                .with_native_column_type(Some(("BIT", Some(TypeDataLength::Constant(width)))));

                for path in ["query", "execute", "raw", "typed_raw"] {
                    let insert = Insert::single_into(table.as_str()).value("value", parameter.clone());
                    let sql = format!("INSERT INTO `{table}` (value) VALUES (?)");
                    match path {
                        "query" => {
                            connection.query(insert.into()).await.unwrap();
                        }
                        "execute" => {
                            connection.execute(insert.into()).await.unwrap();
                        }
                        "raw" => {
                            connection.execute_raw(&sql, &[parameter.clone()]).await.unwrap();
                        }
                        "typed_raw" => {
                            connection.execute_raw_typed(&sql, &[parameter.clone()]).await.unwrap();
                        }
                        _ => unreachable!(),
                    }
                    let result = connection
                        .query_raw(&format!("SELECT value FROM `{table}`"), &[])
                        .await
                        .unwrap();
                    assert_eq!(result.types(), &[ColumnType::Bytes]);
                    assert_eq!(
                        result.first().unwrap()[0].as_bytes(),
                        expected.as_deref(),
                        "BIT({width}), {number:?}, {path}"
                    );
                    connection.raw_cmd(&format!("DELETE FROM `{table}`")).await.unwrap();
                }
            }
        }
    }

    #[tokio::test]
    async fn r3_bit_filters_encode_inferred_text_as_decimal_without_changing_writes() {
        use crate::ast::TypeDataLength;

        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        connection.raw_cmd("BEGIN").await.unwrap();
        let outcome = async {
            for width in [1_u16, 7, 8, 9, 17, 64] {
                let table = format!("r3_bit_filter_{}", uuid::Uuid::new_v4().simple());
                connection
                    .raw_cmd(&format!(
                        "CREATE TEMPORARY TABLE `{table}` (id INT PRIMARY KEY, value BIT({width}))"
                    ))
                    .await?;
                let maximum = if width == 64 { u64::MAX } else { (1_u64 << width) - 1 };
                let mut numbers = vec![0, 1, maximum / 2, maximum - 1, maximum];
                if width == 64 {
                    numbers.extend([(1_u64 << 53) - 1, 1_u64 << 53, (1_u64 << 53) + 1]);
                }
                numbers.sort_unstable();
                numbers.dedup();
                for boolean in [false, true] {
                    if boolean && width != 1 {
                        continue;
                    }
                    let parameter = |number: Option<u64>| {
                        let value = if boolean {
                            number.map_or_else(Value::null_boolean, |number| Value::boolean(number != 0))
                        } else {
                            number.map_or_else(Value::null_bytes, |number| Value::bytes(number.to_be_bytes().to_vec()))
                        };
                        value.with_native_column_type(Some(("BIT", Some(TypeDataLength::Constant(width)))))
                    };
                    for (id, number) in numbers.iter().enumerate() {
                        connection
                            .execute_raw(
                                &format!("INSERT INTO `{table}` VALUES (?, ?)"),
                                &[Value::int32(id as i32), parameter(Some(*number))],
                            )
                            .await?;
                    }
                    for (id, number) in numbers.iter().enumerate() {
                        let rows = connection
                            .query_raw(
                                &format!("SELECT id FROM `{table}` WHERE value = ? ORDER BY id"),
                                &[parameter(Some(*number))],
                            )
                            .await?;
                        assert_eq!(rows.len(), 1, "BIT({width}) {number}, boolean={boolean}");
                        assert_eq!(rows.first().unwrap()[0].as_i32(), Some(id as i32));
                    }
                    let rows = connection
                        .query_raw(
                            &format!("SELECT id FROM `{table}` WHERE value IN (?, ?) ORDER BY id"),
                            &[parameter(Some(0)), parameter(Some(maximum))],
                        )
                        .await?;
                    assert_eq!(rows.len(), 2);
                    assert_eq!(rows.first().unwrap()[0].as_i32(), Some(0));
                    assert_eq!(
                        rows.into_iter().last().unwrap()[0].as_i32(),
                        Some(numbers.len() as i32 - 1)
                    );
                    let rows = connection
                        .query_raw(
                            &format!("SELECT id FROM `{table}` WHERE value <> ?"),
                            &[parameter(Some(0))],
                        )
                        .await?;
                    assert_eq!(rows.len(), numbers.len() - 1);
                    connection
                        .execute_raw(
                            &format!("UPDATE `{table}` SET value = ? WHERE value = ?"),
                            &[parameter(Some(maximum)), parameter(Some(0))],
                        )
                        .await?;
                    let rows = connection
                        .query_raw(
                            &format!("SELECT id FROM `{table}` WHERE value = ? ORDER BY id"),
                            &[parameter(Some(maximum))],
                        )
                        .await?;
                    assert_eq!(rows.len(), 2);
                    connection
                        .execute_raw(&format!("INSERT INTO `{table}` VALUES (999, ?)"), &[parameter(None)])
                        .await?;
                    let rows = connection
                        .query_raw(&format!("SELECT id FROM `{table}` WHERE value IS NULL"), &[])
                        .await?;
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows.first().unwrap()[0].as_i32(), Some(999));
                    connection.raw_cmd(&format!("DELETE FROM `{table}`")).await?;
                }
            }
            Ok::<(), Error>(())
        }
        .await;
        connection.raw_cmd("ROLLBACK").await.unwrap();
        outcome.unwrap();
    }

    #[tokio::test]
    async fn logical_index_names_survive_unique_errors_and_transaction_rollback() {
        let namespace = format!("kb_error_{}", uuid::Uuid::new_v4().simple());
        let mut url: url::Url = CONN_STR.parse().unwrap();
        url.query_pairs_mut().append_pair("schema", &namespace);
        let connection = KingbaseMysql::new(KingbaseMysqlUrl::new(url).unwrap()).await.unwrap();
        connection
            .raw_cmd(&format!("CREATE SCHEMA `{namespace}`"))
            .await
            .unwrap();
        let outcome: crate::Result<_> = async {
            connection
                .raw_cmd(
                    "CREATE TABLE logical_error_names(id INT PRIMARY KEY, value INT); \
                CREATE UNIQUE INDEX `_prisma_idx_error_probe` ON logical_error_names(value);\n\
                COMMENT ON INDEX `_prisma_idx_error_probe` IS 'prisma:logical-index:custom''unique'; \
                INSERT INTO logical_error_names VALUES(1,1)",
                )
                .await?;
            let mut errors = Vec::new();
            for transactional in [false, true] {
                let transaction = if transactional {
                    Some(connection.start_transaction(None).await?)
                } else {
                    None
                };
                let client: &dyn Queryable = transaction.as_ref().map(|t| t.as_queryable()).unwrap_or(&connection);
                if transactional {
                    client
                        .execute_raw("INSERT INTO logical_error_names VALUES(3,3)", &[])
                        .await?;
                }
                errors.push(
                    client
                        .query_raw("INSERT INTO logical_error_names VALUES(2,1)", &[])
                        .await
                        .unwrap_err(),
                );
                if let Some(transaction) = transaction {
                    transaction.rollback().await?;
                }
            }
            let count = connection
                .query_raw("SELECT COUNT(*)::INT FROM logical_error_names", &[])
                .await?
                .first()
                .unwrap()[0]
                .as_integer();
            Ok((errors, count))
        }
        .await;
        connection
            .raw_cmd(&format!("DROP SCHEMA `{namespace}` CASCADE"))
            .await
            .unwrap();
        let (errors, count) = outcome.unwrap();
        for error in errors {
            assert!(
                matches!(error.kind(), ErrorKind::UniqueConstraintViolation { constraint: crate::error::DatabaseConstraint::Index(name) } if name == "custom'unique"),
                "{error:?}"
            );
        }
        assert_eq!(count, Some(1));
    }

    #[tokio::test]
    async fn sql_arrays_are_rejected_but_json_arrays_and_in_queries_work() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        for value in [
            Value::array([1, 2]),
            Value::array(Vec::<i32>::new()),
            Value::null_array(),
            Value::null_enum_array(),
        ] {
            let params = [value];
            // Invalid SQL ensures unsupported arguments are rejected before prepare.
            assert!(connection
                .query_raw("not SQL", &params)
                .await
                .unwrap_err()
                .to_string()
                .contains("Arrays are not supported"));
            assert!(connection
                .query_raw_typed("not SQL", &params)
                .await
                .unwrap_err()
                .to_string()
                .contains("Arrays are not supported"));
            assert!(connection
                .execute_raw("not SQL", &params)
                .await
                .unwrap_err()
                .to_string()
                .contains("Arrays are not supported"));
            assert!(connection
                .execute_raw_typed("not SQL", &params)
                .await
                .unwrap_err()
                .to_string()
                .contains("Arrays are not supported"));
        }
        for sql in [
            "SELECT ARRAY[1,2] AS value",
            "SELECT NULL::integer[] AS value",
            "SELECT ARRAY[1] AS value WHERE false",
        ] {
            assert!(matches!(
                connection.query_raw(sql, &[]).await.unwrap_err().kind(),
                ErrorKind::UnsupportedColumnType { .. }
            ));
            assert!(connection.describe_query(sql).await.is_err());
        }
        let json = serde_json::json!([1, "123", null]);
        let result = connection
            .query_raw("SELECT CAST(? AS JSON) AS value", &[Value::json(json.clone())])
            .await
            .unwrap();
        assert_eq!(result.first().unwrap()[0].as_json(), Some(&json));
        let result = connection
            .query_raw("SELECT 2 IN (?,?) AS value", &[Value::int32(1), Value::int32(2)])
            .await
            .unwrap();
        assert_eq!(result.first().unwrap()[0].as_bool(), Some(true));
    }

    #[tokio::test]
    async fn r3_mysql_json_typed_parameters_and_results_roundtrip() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let table = format!("r3_json_{}", uuid::Uuid::new_v4().simple());
        connection.raw_cmd("BEGIN").await.unwrap();
        let outcome = async {
            connection
                .raw_cmd(&format!(
                    "CREATE TEMPORARY TABLE `{table}` (id INTEGER PRIMARY KEY, value JSON)"
                ))
                .await?;
            let values = [
                serde_json::json!({"n": "123"}),
                serde_json::json!([1, "123", null]),
                serde_json::json!("null"),
                serde_json::json!("123"),
                serde_json::json!(123),
                serde_json::json!(u64::MAX),
                serde_json::json!(true),
                serde_json::json!(false),
                serde_json::Value::Null,
            ];
            for (index, value) in values.iter().enumerate() {
                let parameter = Value::json(value.clone());
                let result = connection
                    .query_raw_typed("SELECT CAST(? AS JSON) AS value", &[parameter.clone()])
                    .await?;
                assert_eq!(result.types(), &[ColumnType::Json]);
                assert_eq!(result.first().unwrap()[0].as_json(), Some(value));
                connection
                    .execute_raw_typed(
                        &format!("INSERT INTO `{table}` VALUES (?,?)"),
                        &[Value::int32(index as i32), parameter],
                    )
                    .await?;
            }
            let rows = connection
                .query_raw(&format!("SELECT value FROM `{table}` ORDER BY id"), &[])
                .await?;
            assert_eq!(rows.types(), &[ColumnType::Json]);
            assert_eq!(rows.len(), values.len());
            for (row, value) in rows.into_iter().zip(&values) {
                assert_eq!(row[0].as_json(), Some(value));
            }
            for (expression, expected) in [
                ("JSON_EXTRACT(value, '$.n')", serde_json::json!("123")),
                ("JSON_ARRAYAGG(value)", serde_json::json!([{"n": "123"}])),
                ("JSON_OBJECTAGG('n', value)", serde_json::json!({"n": {"n": "123"}})),
            ] {
                let result = connection
                    .query_raw(&format!("SELECT {expression} AS value FROM `{table}` WHERE id=0"), &[])
                    .await?;
                assert_eq!(result.types(), &[ColumnType::Json]);
                assert_eq!(result.first().unwrap()[0].as_json(), Some(&expected));
            }
            let sql_null = connection.query_raw("SELECT CAST(NULL AS JSON) AS value", &[]).await?;
            assert_eq!(sql_null.types(), &[ColumnType::Json]);
            assert!(sql_null.first().unwrap()[0].is_null());
            let empty = connection
                .query_raw("SELECT CAST('null' AS JSON) AS value WHERE false", &[])
                .await?;
            assert_eq!(empty.types(), &[ColumnType::Json]);
            assert!(empty.is_empty());
            let described = connection
                .describe_query("SELECT CAST('null' AS JSON) AS value")
                .await?;
            assert_eq!(described.columns[0].typ, ColumnType::Json);
            for sql in [
                "SELECT ARRAY['null'::sys.mysql_json] AS value",
                "SELECT NULL::sys.mysql_json[] AS value",
                "SELECT ARRAY['null'::sys.mysql_json] AS value WHERE false",
            ] {
                assert!(matches!(
                    connection.query_raw(sql, &[]).await.unwrap_err().kind(),
                    ErrorKind::UnsupportedColumnType { .. }
                ));
            }
            Ok::<_, Error>(())
        }
        .await;
        connection.raw_cmd("ROLLBACK").await.unwrap();
        outcome.unwrap();
    }

    #[tokio::test]
    async fn decimal_sum_without_cast_uses_the_inferred_text_parameter() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let described = connection.describe_query("SELECT SUM(?)").await.unwrap();
        assert_eq!(described.parameters.len(), 1);
        assert_eq!(described.parameters[0].typ, ColumnType::Text);

        for (parameter, expected) in [
            (Value::numeric("1.25".parse().unwrap()), Some(1.25)),
            (Value::numeric("-1.25".parse().unwrap()), Some(-1.25)),
            (Value::numeric("1E-31".parse().unwrap()), Some(1e-31)),
            (Value::null_numeric(), None),
        ] {
            let result = connection.query_raw("SELECT SUM(?)", &[parameter]).await.unwrap();
            assert_eq!(result.types(), &[ColumnType::Double]);
            let row = result.first().unwrap();
            assert_eq!(row[0].as_f64(), expected);
            assert_eq!(row[0].is_null(), expected.is_none());
        }
    }

    #[tokio::test]
    async fn issue_7_failed_datetime_prepare_keeps_transaction_usable() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let tx = connection.start_transaction(None).await.unwrap();
        let error = tx
            .query_raw_typed(
                "SELECT ? FROM `v5_missing_datetime_prepare_table`",
                &[Value::datetime(chrono::Utc::now())],
            )
            .await
            .unwrap_err();
        assert_eq!(error.original_code(), Some("42P01"));
        assert_eq!(tx.query_raw("SELECT 1", &[]).await.unwrap().len(), 1);
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn issue_7_refined_datetime_prepare_keeps_transaction_usable() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        connection
            .raw_cmd("CREATE TEMPORARY TABLE v5_prepare_schema (id INT)")
            .await
            .unwrap();
        connection
            .raw_cmd("CREATE FUNCTION pg_temp.v5_int_only(value INTEGER) RETURNS INTEGER AS 'SELECT $1' LANGUAGE sql")
            .await
            .unwrap();
        let tx = connection.start_transaction(None).await.unwrap();
        let error = tx
            .query_raw_typed("SELECT pg_temp.v5_int_only(?)", &[Value::datetime(chrono::Utc::now())])
            .await
            .unwrap_err();
        assert_eq!(error.original_code(), Some("42883"));
        assert_eq!(tx.query_raw("SELECT 1", &[]).await.unwrap().len(), 1);
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn issue_7_multiple_unresolved_datetime_parameters_are_inferred() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        let tx = connection.start_transaction(None).await.unwrap();
        let datetime = chrono::Utc::now();
        let result = tx
            .query_raw_typed(
                "SELECT pg_typeof(?)::text, pg_typeof(?)::text",
                &[Value::datetime(datetime), Value::datetime(datetime)],
            )
            .await
            .unwrap();
        let row = result.first().unwrap();
        assert_eq!(row[0].as_str(), Some("datetime"));
        assert_eq!(row[1].as_str(), Some("datetime"));
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn typed_datetime_parameters_follow_temporal_columns_and_keep_datetime_fallback() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();
        connection
            .raw_cmd("CREATE TEMPORARY TABLE `typed_sql_temporal` (id INT, t TIME(6), d DATE, dt DATETIME(6))")
            .await
            .unwrap();
        connection
            .raw_cmd("INSERT INTO `typed_sql_temporal` VALUES (1, '14:37:36.123456', '2024-07-31', '2024-07-31 14:37:36.123456')")
            .await
            .unwrap();

        let datetime = chrono::DateTime::parse_from_rfc3339("2024-07-31T14:37:36.123456Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let time = chrono::DateTime::parse_from_rfc3339("1970-01-01T14:37:36.123456Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        for (column, value) in [("t", time), ("d", datetime), ("dt", datetime)] {
            let rows = connection
                .query_raw_typed(
                    &format!("SELECT id FROM `typed_sql_temporal` WHERE `{column}` = ?"),
                    &[Value::datetime(value)],
                )
                .await
                .unwrap();
            assert_eq!(rows.len(), 1, "{column} parameter did not match its column");
            assert_eq!(rows.first().unwrap()[0].as_i32(), Some(1));
        }

        let rows = connection
            .query_raw_typed("SELECT ? AS value", &[Value::datetime(datetime)])
            .await
            .unwrap();
        assert_eq!(rows.first().unwrap()[0].as_datetime(), Some(datetime));

        // Refining the unconstrained first parameter must preserve the inferred TIME type.
        let rows = connection
            .query_raw_typed(
                "SELECT ? AS value FROM `typed_sql_temporal` WHERE t = ? AND d = ? AND dt = ? AND id = ?",
                &[
                    Value::datetime(datetime),
                    Value::datetime(time),
                    Value::datetime(datetime),
                    Value::datetime(datetime),
                    Value::int32(1),
                ],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.first().unwrap()[0].as_datetime(), Some(datetime));

        let rows = connection
            .query_raw_typed("SELECT ? + INTERVAL 1 DAY AS value", &[Value::datetime(datetime)])
            .await
            .unwrap();
        assert_eq!(
            rows.first().unwrap()[0].as_datetime(),
            Some(datetime + chrono::Duration::days(1))
        );

        let sql = "SELECT pg_typeof(?)::text AS value FROM `typed_sql_temporal` WHERE t = ?";
        let parameters = [Value::datetime(datetime), Value::datetime(time)];
        let rows = connection.query_raw_typed(sql, &parameters).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("datetime"));

        let tx = connection.start_transaction(None).await.unwrap();
        let rows = tx.query_raw_typed(sql, &parameters).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.first().unwrap()[0].as_str(), Some("datetime"));
        assert_eq!(tx.query_raw("SELECT 1", &[]).await.unwrap().len(), 1);
        tx.commit().await.unwrap();

        let rows = connection
            .query_raw_typed("SELECT CAST(? AS TIME) AS value", &[Value::null_datetime()])
            .await
            .unwrap();
        assert!(rows.first().unwrap()[0].is_null());
    }

    #[tokio::test]
    async fn describe_query_infers_a_double_parameter_from_the_column() {
        let connection = Quaint::new(CONN_STR.as_str()).await.unwrap();

        connection
            .raw_cmd("CREATE TEMPORARY TABLE `typed_sql_double` (`value` DOUBLE)")
            .await
            .unwrap();

        let described = connection
            .describe_query("SELECT `value` FROM `typed_sql_double` WHERE `value` < ?")
            .await
            .unwrap();

        assert_eq!(described.parameters.len(), 1);
        // Unlike an unconstrained `SELECT ?`, the comparison supplies enough
        // context for R3 to infer DOUBLE in prepared-statement metadata.
        assert_eq!(described.parameters[0].typ, ColumnType::Double);
    }
}

impl_default_TransactionCapable!(KingbaseMysql);

#[async_trait]
impl Queryable for KingbaseMysql {
    async fn query(&self, query: Query<'_>) -> crate::Result<ResultSet> {
        let (sql, params) = KingbaseMysqlVisitor::build(query)?;
        metrics::query("kingbase.query", DB_SYSTEM_NAME, &sql, &params, || async {
            self.query_raw_impl(&sql, &params, None).await
        })
        .await
    }

    async fn query_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet> {
        metrics::query("kingbase.query", DB_SYSTEM_NAME, sql, params, move || async move {
            self.query_raw_impl(sql, params, Some(&[])).await
        })
        .await
    }

    async fn query_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet> {
        metrics::query("kingbase.query", DB_SYSTEM_NAME, sql, params, move || async move {
            self.query_raw_impl(sql, params, Some(&conversion::params_to_types(params)))
                .await
        })
        .await
    }

    async fn execute(&self, query: Query<'_>) -> crate::Result<u64> {
        let (sql, params) = KingbaseMysqlVisitor::build(query)?;
        metrics::query("kingbase.query", DB_SYSTEM_NAME, &sql, &params, || async {
            self.execute_raw_with_types(&sql, &params, None).await
        })
        .await
    }

    async fn execute_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64> {
        metrics::query("kingbase.query", DB_SYSTEM_NAME, sql, params, move || async move {
            self.execute_raw_with_types(sql, params, Some(&[])).await
        })
        .await
    }

    async fn execute_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64> {
        metrics::query("kingbase.query", DB_SYSTEM_NAME, sql, params, move || async move {
            self.execute_raw_with_types(sql, params, Some(&conversion::params_to_types(params)))
                .await
        })
        .await
    }

    async fn raw_cmd(&self, cmd: &str) -> crate::Result<()> {
        metrics::query("kingbase.query", DB_SYSTEM_NAME, cmd, &[], move || async move {
            let _operation = self.operation.lock().await;
            let transitions = transaction::statement_transitions(cmd, *self.backslash_escapes.read().unwrap());
            if transitions.contains(&Some(true)) {
                // Read before BEGIN: after a constraint error this session cannot
                // run catalog queries until the caller rolls the transaction back.
                self.refresh_index_names().await;
            }
            let names = super::error::index_names_from_sql(cmd);
            let has_index_comments = !names.is_empty();
            let result = self
                .perform_io(async {
                    let mut messages = Box::pin(self.client.simple_query_raw(cmd).await?);
                    let mut command = 0;
                    while let Some(message) = messages.next().await {
                        if matches!(
                            message?,
                            kingbase_tokio_postgres::SimpleQueryMessage::CommandComplete(_)
                        ) {
                            // Only completed statements changed the session state.
                            // A later command in the same batch may still fail.
                            if let Some(Some(active)) = transitions.get(command) {
                                self.transaction_active.store(*active, Ordering::SeqCst);
                            }
                            command += 1;
                        }
                    }
                    Ok::<_, kingbase_tokio_postgres::Error>(())
                })
                .await;
            if let Err(error) = result {
                if let Some(logical) = match error.kind() {
                    ErrorKind::UniqueConstraintViolation {
                        constraint: crate::error::DatabaseConstraint::Index(physical),
                    } => names
                        .iter()
                        .find(|(name, _)| name == physical)
                        .map(|(_, logical)| logical),
                    _ => None,
                } {
                    let mut mapped = Error::builder(ErrorKind::UniqueConstraintViolation {
                        constraint: crate::error::DatabaseConstraint::Index(logical.clone()),
                    });
                    if let Some(code) = error.original_code() {
                        mapped.set_original_code(code);
                    }
                    if let Some(message) = error.original_message() {
                        mapped.set_original_message(message);
                    }
                    return Err(mapped.build());
                }
                return Err(error);
            }
            if has_index_comments {
                self.refresh_index_names().await;
            }
            Ok(())
        })
        .await
    }

    async fn version(&self) -> crate::Result<Option<String>> {
        let result = self.query_raw("SELECT version()", &[]).await?;
        Ok(result
            .first()
            .and_then(|row| row.get("version").and_then(|value| value.to_string())))
    }

    async fn describe_query(&self, sql: &str) -> crate::Result<DescribedQuery> {
        let _operation = self.operation.lock().await;
        let statement = self.perform_io(self.client.prepare_typed(sql, &[])).await?;
        for typ in statement
            .params()
            .iter()
            .chain(statement.columns().iter().map(|column| column.type_()))
        {
            column_type::ensure_supported_type(typ)?;
        }
        let columns = statement
            .columns()
            .iter()
            .map(|column| DescribedColumn::new_named(column.name(), column_type_from_column(column)).is_nullable(true))
            .collect();
        let parameters = statement
            .params()
            .iter()
            .enumerate()
            .map(|(idx, typ)| DescribedParameter::new_unnamed(idx, ColumnType::from(typ)))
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

    async fn server_reset_query(&self, tx: &dyn Transaction) -> crate::Result<()> {
        if self.pg_bouncer {
            tx.raw_cmd("DEALLOCATE ALL").await
        } else {
            Ok(())
        }
    }

    async fn set_tx_isolation_level(&self, isolation_level: IsolationLevel) -> crate::Result<()> {
        if matches!(isolation_level, IsolationLevel::Snapshot) {
            return Err(Error::builder(ErrorKind::invalid_isolation_level(&isolation_level)).build());
        }

        self.raw_cmd(&format!("SET TRANSACTION ISOLATION LEVEL {isolation_level}"))
            .await
    }

    fn requires_isolation_first(&self) -> bool {
        false
    }
}

impl KingbaseMysql {
    async fn execute_raw_with_types(
        &self,
        sql: &str,
        params: &[Value<'_>],
        types: Option<&[Type]>,
    ) -> crate::Result<u64> {
        let _operation = self.operation.lock().await;
        self.check_bind_variables_len(params)?;
        let converted_params = conversion::conv_params(params)?;
        let statement = self.prepare_statement(sql, params, types).await?;

        self.perform_io(self.client.execute(&statement, converted_params.as_slice()))
            .await
    }
}

#[cfg(test)]
mod remaining_issue_tests {
    use crate::{prelude::Queryable, single::Quaint, tests::test_api::kingbase_mysql::CONN_STR, Value};
    #[tokio::test]
    async fn issue_34_unsigned_small_integers_roundtrip_with_metadata() {
        let conn = Quaint::new(CONN_STR.as_str()).await.unwrap();
        for (native, max) in [
            ("TINYINT UNSIGNED", 255),
            ("SMALLINT UNSIGNED", 65535),
            ("MEDIUMINT UNSIGNED", 16777215),
        ] {
            conn.raw_cmd(&format!("CREATE TEMPORARY TABLE issue34(value {native})"))
                .await
                .unwrap();
            for value in [0, 1, max] {
                conn.execute_raw("INSERT INTO issue34(value) VALUES (?)", &[Value::int64(value)])
                    .await
                    .unwrap();
            }
            conn.execute_raw("INSERT INTO issue34(value) VALUES (?)", &[Value::null_int64()])
                .await
                .unwrap();
            let rows = conn
                .query_raw("SELECT value FROM issue34 ORDER BY value NULLS LAST", &[])
                .await
                .unwrap();
            assert_eq!(rows.types(), vec![crate::connector::ColumnType::Int32]);
            for (row, expected) in rows.iter().take(3).zip([0, 1, max]) {
                assert_eq!(row[0].as_integer(), Some(expected));
            }
            assert!(rows.iter().last().unwrap()[0].is_null());
            assert_eq!(
                conn.query_raw("SELECT value FROM issue34 WHERE 1=0", &[])
                    .await
                    .unwrap()
                    .types(),
                rows.types()
            );
            conn.raw_cmd("DROP TABLE issue34").await.unwrap();
        }
    }
}

#[cfg(all(test, feature = "kingbase-oracle-native"))]
mod compatibility_mode_regressions {
    #[tokio::test]
    async fn issue_45_provider_must_match_the_detected_compatibility_mode() {
        use crate::{
            single::Quaint,
            tests::test_api::{kingbase_mysql, kingbase_oracle},
        };
        for (connection, from, to) in [
            (kingbase_mysql::CONN_STR.as_str(), "kingbase-mysql", "kingbase-oracle"),
            (kingbase_oracle::CONN_STR.as_str(), "kingbase-oracle", "kingbase-mysql"),
        ] {
            let url = connection.replacen(from, to, 1);
            let error = match Quaint::new(&url).await {
                Ok(_) => panic!("mismatched provider must fail"),
                Err(error) => error,
            };
            assert!(error.to_string().contains("compatibility mode"), "{error:?}");
        }
    }
}

#[cfg(test)]
mod review_regressions {
    use super::*;
    use crate::tests::test_api::kingbase_mysql::CONN_STR;

    #[tokio::test]
    async fn review_failed_batch_keeps_only_executed_transaction_transitions() {
        let conn = KingbaseMysql::new(KingbaseMysqlUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap())
            .await
            .unwrap();
        conn.raw_cmd("BEGIN").await.unwrap();
        assert!(conn
            .raw_cmd("COMMIT; SELECT * FROM __v5_review_missing_relation; BEGIN")
            .await
            .is_err());
        assert!(!conn.transaction_active.load(Ordering::SeqCst));
        assert!(conn
            .raw_cmd("BEGIN; SELECT * FROM __v5_review_missing_relation; COMMIT")
            .await
            .is_err());
        assert!(conn.transaction_active.load(Ordering::SeqCst));
        conn.raw_cmd("ROLLBACK").await.unwrap();
        conn.close().await;
    }

    #[tokio::test]
    async fn review_escaped_string_content_does_not_end_a_transaction() {
        let conn = KingbaseMysql::new(KingbaseMysqlUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap())
            .await
            .unwrap();
        conn.raw_cmd("SET standard_conforming_strings = off").await.unwrap();
        conn.raw_cmd("BEGIN").await.unwrap();
        conn.raw_cmd(r"SELECT 'it\'s; COMMIT; still a string'").await.unwrap();
        assert!(conn.transaction_active.load(Ordering::SeqCst));
        conn.raw_cmd("ROLLBACK").await.unwrap();
        conn.close().await;
    }
}

#[cfg(test)]
mod review_parameter_regressions {
    use super::*;
    use crate::tests::test_api::kingbase_mysql::CONN_STR;
    #[tokio::test]
    async fn review_standard_strings_preserve_parameters_after_a_trailing_backslash() {
        let conn = KingbaseMysql::new(KingbaseMysqlUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap())
            .await
            .unwrap();
        conn.raw_cmd("SET standard_conforming_strings = on").await.unwrap();
        let sql = r"SELECT 'C:\' AS path, $1::integer AS n";
        let direct = conn.client.query(sql, &[&7_i32]).await.unwrap();
        assert_eq!(direct[0].get::<_, i32>(1), 7);
        let rows = conn.query_raw(sql, &[Value::int32(7)]).await.unwrap();
        assert_eq!(rows.first().unwrap()[1].as_integer(), Some(7));
        conn.close().await;
    }
}

#[cfg(all(test, feature = "kingbase-oracle-native"))]
mod review_session_regressions {
    use crate::{
        prelude::Queryable,
        single::Quaint,
        tests::test_api::{kingbase_mysql, kingbase_oracle},
        Value,
    };

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn review_session_string_changes_are_observed_on_both_connectors() {
        for url in [kingbase_mysql::CONN_STR.as_str(), kingbase_oracle::CONN_STR.as_str()] {
            let conn = Quaint::new(url).await.unwrap();
            for escapes in [false, true, false, true] {
                conn.raw_cmd(if escapes {
                    "SET standard_conforming_strings = off"
                } else {
                    "SET standard_conforming_strings = on"
                })
                .await
                .unwrap();
                let (sql, expected) = if escapes {
                    (r"SELECT 'it\'s ?' AS text, $1::BIGINT AS n", "it's ?")
                } else {
                    (r"SELECT 'C:\' AS text, $1::BIGINT AS n", r"C:\")
                };
                let rows = conn.query_raw_typed(sql, &[Value::int32(7)]).await.unwrap();
                let row = rows.first().unwrap();
                assert_eq!(row[0].as_str(), Some(expected));
                assert_eq!(row[1].as_integer(), Some(7));
            }
        }
    }
}
