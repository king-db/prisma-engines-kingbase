use crate::{common, query_engine, KnownError};
use indoc::formatdoc;
use quaint::{error::ErrorKind, prelude::ConnectionInfo};

#[cfg(any(
    feature = "mssql-native",
    feature = "mysql-native",
    feature = "postgresql-native",
    feature = "sqlite-native"
))]
use quaint::{connector::NativeConnectionInfo, error::NativeErrorKind};

impl From<&quaint::error::DatabaseConstraint> for query_engine::DatabaseConstraint {
    fn from(other: &quaint::error::DatabaseConstraint) -> Self {
        match other {
            quaint::error::DatabaseConstraint::Fields(fields) => Self::Fields(fields.to_vec()),
            quaint::error::DatabaseConstraint::Index(index) => Self::Index(index.to_string()),
            quaint::error::DatabaseConstraint::ForeignKey => Self::ForeignKey,
            quaint::error::DatabaseConstraint::CannotParse => Self::CannotParse,
        }
    }
}

impl From<quaint::error::DatabaseConstraint> for query_engine::DatabaseConstraint {
    fn from(other: quaint::error::DatabaseConstraint) -> Self {
        match other {
            quaint::error::DatabaseConstraint::Fields(fields) => Self::Fields(fields.to_vec()),
            quaint::error::DatabaseConstraint::Index(index) => Self::Index(index),
            quaint::error::DatabaseConstraint::ForeignKey => Self::ForeignKey,
            quaint::error::DatabaseConstraint::CannotParse => Self::CannotParse,
        }
    }
}

pub fn invalid_connection_string_description(error_details: &str) -> String {
    let docs = r#"https://www.prisma.io/docs/reference/database-reference/connection-urls"#;

    let details = formatdoc! {r#"
            {} in database URL. Please refer to the documentation in {} for constructing a correct
            connection string. In some cases, certain characters must be escaped. Please
            check the string for any illegal characters."#, error_details, docs};

    details.replace('\n', " ")
}

pub fn render_quaint_error(kind: &ErrorKind, connection_info: &ConnectionInfo) -> Option<KnownError> {
    #[cfg(any(feature = "kingbase-mysql-native", feature = "kingbase-oracle-native"))]
    if connection_info.is_kingbase_mysql() || connection_info.is_kingbase_oracle() {
        if let Some(error) = render_kingbase_error(kind, connection_info) {
            return Some(error);
        }
    }
    let default_value: Option<KnownError> = None;

    match (kind, connection_info) {
        (ErrorKind::DatabaseDoesNotExist { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mssql-native", feature = "mysql-native", feature = "postgresql-native"))]
        #[allow(unused_variables)]
        (ErrorKind::DatabaseDoesNotExist { db_name }, _) => match connection_info {
            #[cfg(feature = "postgresql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(url)) => {
                Some(KnownError::new(common::DatabaseDoesNotExist::Postgres {
                    database_name: db_name.to_string(),
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            #[cfg(feature = "mysql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(url)) => {
                Some(KnownError::new(common::DatabaseDoesNotExist::Mysql {
                    database_name: url.dbname().to_owned(),
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            #[cfg(feature = "mssql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Mssql(url)) => {
                Some(KnownError::new(common::DatabaseDoesNotExist::Mssql {
                    database_name: url.dbname().to_owned(),
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            _ => unreachable!(), // quaint implicitly creates sqlite databases
        },

        (ErrorKind::DatabaseAccessDenied { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mysql-native", feature = "postgresql-native"))]
        (ErrorKind::DatabaseAccessDenied { .. }, _) => match connection_info {
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(url)) => {
                Some(KnownError::new(common::DatabaseAccessDenied {
                    database_user: url.username().into_owned(),
                    database_name: format!("{}.{}", url.dbname(), url.schema()),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(url)) => {
                Some(KnownError::new(common::DatabaseAccessDenied {
                    database_user: url.username().into_owned(),
                    database_name: url.dbname().to_owned(),
                }))
            }
            _ => unreachable!(),
        },

        (ErrorKind::DatabaseAlreadyExists { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mysql-native", feature = "postgresql-native"))]
        (ErrorKind::DatabaseAlreadyExists { db_name }, _) => match connection_info {
            #[cfg(feature = "postgresql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(url)) => {
                Some(KnownError::new(common::DatabaseAlreadyExists {
                    database_name: format!("{db_name}"),
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            #[cfg(feature = "mysql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(url)) => {
                Some(KnownError::new(common::DatabaseAlreadyExists {
                    database_name: format!("{db_name}"),
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            _ => unreachable!(),
        },

        (ErrorKind::AuthenticationFailed { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mysql-native", feature = "postgresql-native", feature = "mssql-native"))]
        (ErrorKind::AuthenticationFailed { user }, _) => match connection_info {
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(url)) => {
                Some(KnownError::new(common::IncorrectDatabaseCredentials {
                    database_user: format!("{user}"),
                    database_host: url.host().to_owned(),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(url)) => {
                Some(KnownError::new(common::IncorrectDatabaseCredentials {
                    database_user: format!("{user}"),
                    database_host: url.host().to_owned(),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mssql(url)) => {
                Some(KnownError::new(common::IncorrectDatabaseCredentials {
                    database_user: format!("{user}"),
                    database_host: url.host().to_owned(),
                }))
            }
            _ => unreachable!(),
        },

        (ErrorKind::SocketTimeout { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mssql-native", feature = "mysql-native", feature = "postgresql-native", feature = "sqlite-native"))]
        (ErrorKind::SocketTimeout, _) => match connection_info {
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(url)) => {
                let time = match url.socket_timeout() {
                    Some(dur) => format!("{}s", dur.as_secs()),
                    None => String::from("N/A"),
                };

                Some(KnownError::new(common::DatabaseOperationTimeout {
                    time,
                    context: "Socket timeout (the database failed to respond to a query within the configured timeout — see https://pris.ly/d/mssql-connector for more details.)."
                        .into(),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(url)) => {
                let time = match url.socket_timeout() {
                    Some(dur) => format!("{}s", dur.as_secs()),
                    None => String::from("N/A"),
                };

                Some(KnownError::new(common::DatabaseOperationTimeout {
                    time,
                    context: "Socket timeout (the database failed to respond to a query within the configured timeout — see https://pris.ly/d/mysql-connector for more details.)."
                        .into(),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mssql(url)) => {
                let time = match url.socket_timeout() {
                    Some(dur) => format!("{}s", dur.as_secs()),
                    None => String::from("N/A"),
                };

                Some(KnownError::new(common::DatabaseOperationTimeout {
                    time,
                    context: "Socket timeout (the database failed to respond to a query within the configured timeout — see https://pris.ly/d/postgres-connector for more details.)."
                        .into(),
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Sqlite { file_path, db_name: _ }) => {
                Some(KnownError::new(common::DatabaseOperationTimeout {
                    time: "N/A".into(),
                    context: format!(
                        "The database failed to respond to a query within the configured timeout — see https://pris.ly/d/sqlite-connector for more details. Database: {}",
                        file_path
                    ),
                }))
            }
            _ => unreachable!(),
        },

        (ErrorKind::TableDoesNotExist { .. }, ConnectionInfo::External(_)) => default_value,
        #[cfg(any(feature = "mssql-native", feature = "mysql-native", feature = "postgresql-native"))]
        (ErrorKind::TableDoesNotExist { table: model }, _) => match connection_info {
            #[cfg(feature = "postgresql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Postgres(_)) => Some(KnownError::new(common::InvalidModel {
                model: format!("{model}"),
                kind: common::ModelKind::Table,
            })),
            #[cfg(feature = "postgresql-native")]
            ConnectionInfo::Native(NativeConnectionInfo::Mysql(_)) => Some(KnownError::new(common::InvalidModel {
                model: format!("{model}"),
                kind: common::ModelKind::Table,
            })),
            ConnectionInfo::Native(NativeConnectionInfo::Sqlite { .. }) => {
                Some(KnownError::new(common::InvalidModel {
                    model: format!("{model}"),
                    kind: common::ModelKind::Table,
                }))
            }
            ConnectionInfo::Native(NativeConnectionInfo::Mssql(_)) => Some(KnownError::new(common::InvalidModel {
                model: format!("{model}"),
                kind: common::ModelKind::Table,
            })),
            _ => unreachable!(),
        },

        (ErrorKind::UniqueConstraintViolation { constraint }, _) => {
            Some(KnownError::new(query_engine::UniqueKeyViolation {
                constraint: constraint.into(),
            }))
        }

        (ErrorKind::DatabaseUrlIsInvalid(details), _connection_info) => {
            Some(KnownError::new(common::InvalidConnectionString {
                details: details.to_owned(),
            }))
        }

        (ErrorKind::LengthMismatch { column }, _connection_info) => {
            Some(KnownError::new(query_engine::InputValueTooLong {
                column_name: format!("{column}"),
            }))
        }

        (ErrorKind::ValueOutOfRange { message }, _connection_info) => {
            Some(KnownError::new(query_engine::ValueOutOfRange {
                details: message.clone(),
            }))
        }

        #[cfg(any(
            feature = "mssql-native",
            feature = "mysql-native",
            feature = "postgresql-native",
            feature = "sqlite-native"
        ))]
        (ErrorKind::Native(native_error_kind), _) => match (native_error_kind, connection_info) {
            #[cfg(feature = "postgresql-native")]
            (NativeErrorKind::ConnectionError(_), ConnectionInfo::Native(NativeConnectionInfo::Postgres(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_port: url.port(),
                    database_host: url.host().to_owned(),
                }))
            }
            #[cfg(feature = "mysql-native")]
            (NativeErrorKind::ConnectionError(_), ConnectionInfo::Native(NativeConnectionInfo::Mysql(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_port: url.port(),
                    database_host: url.host().to_owned(),
                }))
            }
            #[cfg(feature = "mssql-native")]
            (NativeErrorKind::ConnectionError(_), ConnectionInfo::Native(NativeConnectionInfo::Mssql(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_port: url.port(),
                    database_host: url.host().to_owned(),
                }))
            }
            (NativeErrorKind::TlsError { message }, _) => Some(KnownError::new(common::TlsConnectionError {
                message: message.into(),
            })),
            #[cfg(feature = "postgresql-native")]
            (NativeErrorKind::ConnectTimeout, ConnectionInfo::Native(NativeConnectionInfo::Postgres(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            #[cfg(feature = "mysql-native")]
            (NativeErrorKind::ConnectTimeout, ConnectionInfo::Native(NativeConnectionInfo::Mysql(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            #[cfg(feature = "mssql-native")]
            (NativeErrorKind::ConnectTimeout, ConnectionInfo::Native(NativeConnectionInfo::Mssql(url))) => {
                Some(KnownError::new(common::DatabaseNotReachable {
                    database_host: url.host().to_owned(),
                    database_port: url.port(),
                }))
            }
            (NativeErrorKind::PoolTimeout { max_open, timeout, .. }, _) => {
                Some(KnownError::new(query_engine::PoolTimeout {
                    connection_limit: *max_open,
                    timeout: *timeout,
                }))
            }
            (NativeErrorKind::ConnectionClosed, _) => Some(KnownError::new(common::ConnectionClosed)),
            _ => unreachable!(),
        },

        _ => None,
    }
}

// KES keeps v5's public error shape while using its own native connection URLs.
#[cfg(any(feature = "kingbase-mysql-native", feature = "kingbase-oracle-native"))]
fn render_kingbase_error(kind: &ErrorKind, info: &ConnectionInfo) -> Option<KnownError> {
    use quaint::error::NativeErrorKind;
    let port = info.port().unwrap_or(54321);
    match kind {
        ErrorKind::DatabaseDoesNotExist { db_name } => Some(KnownError::new(common::DatabaseDoesNotExist::Postgres {
            database_name: db_name.to_string(),
            database_host: info.host().to_owned(),
            database_port: port,
        })),
        ErrorKind::DatabaseAccessDenied { .. } => Some(KnownError::new(common::DatabaseAccessDenied {
            database_user: info.username().unwrap_or_default().into_owned(),
            database_name: info.dbname().unwrap_or_default().to_owned(),
        })),
        ErrorKind::DatabaseAlreadyExists { db_name } => Some(KnownError::new(common::DatabaseAlreadyExists {
            database_name: db_name.to_string(),
            database_host: info.host().to_owned(),
            database_port: port,
        })),
        ErrorKind::AuthenticationFailed { user } => Some(KnownError::new(common::IncorrectDatabaseCredentials {
            database_user: user.to_string(),
            database_host: info.host().to_owned(),
        })),
        ErrorKind::TableDoesNotExist { table } => Some(KnownError::new(common::InvalidModel {
            model: table.to_string(),
            kind: common::ModelKind::Table,
        })),
        ErrorKind::SocketTimeout => {
            let timeout = match info {
                #[cfg(feature = "kingbase-mysql-native")]
                ConnectionInfo::Native(quaint::connector::NativeConnectionInfo::KingbaseMysql(url)) => {
                    url.socket_timeout()
                }
                #[cfg(feature = "kingbase-oracle-native")]
                ConnectionInfo::Native(quaint::connector::NativeConnectionInfo::KingbaseOracle(url)) => {
                    url.socket_timeout()
                }
                _ => None,
            };
            Some(KnownError::new(common::DatabaseOperationTimeout {
                time: timeout
                    .map(|timeout| format!("{}s", timeout.as_secs()))
                    .unwrap_or_else(|| "N/A".into()),
                context: "Socket timeout (the KES database failed to respond within the configured timeout).".into(),
            }))
        }
        ErrorKind::Native(NativeErrorKind::ConnectionError(_) | NativeErrorKind::ConnectTimeout) => {
            Some(KnownError::new(common::DatabaseNotReachable {
                database_host: info.host().to_owned(),
                database_port: port,
            }))
        }
        _ => None,
    }
}

#[cfg(all(test, feature = "kingbase-mysql-native", feature = "kingbase-oracle-native"))]
mod kingbase_tests {
    use super::*;
    use quaint::error::NativeErrorKind;

    #[test]
    fn native_kingbase_connections_render_errors_without_panicking() {
        for mode in ["mysql", "oracle"] {
            let info = ConnectionInfo::from_url(&format!(
                "kingbase-{mode}://user:password@db.test:54321/app?socket_timeout=3"
            ))
            .unwrap();
            for (kind, code) in [
                (
                    ErrorKind::DatabaseDoesNotExist {
                        db_name: Some("app").into(),
                    },
                    "P1003",
                ),
                (
                    ErrorKind::DatabaseAlreadyExists {
                        db_name: Some("app").into(),
                    },
                    "P1009",
                ),
                (
                    ErrorKind::DatabaseAccessDenied {
                        db_name: Some("app").into(),
                    },
                    "P1010",
                ),
                (
                    ErrorKind::AuthenticationFailed {
                        user: Some("user").into(),
                    },
                    "P1000",
                ),
                (
                    ErrorKind::TableDoesNotExist {
                        table: Some("_prisma_migrations").into(),
                    },
                    "P1014",
                ),
                (ErrorKind::SocketTimeout, "P1008"),
                (ErrorKind::Native(NativeErrorKind::ConnectTimeout), "P1001"),
            ] {
                let error = render_quaint_error(&kind, &info).unwrap();
                assert_eq!(error.error_code, code, "{mode}: {kind:?}");
                assert!(!error.message.contains("password"));
            }
        }
    }
}
