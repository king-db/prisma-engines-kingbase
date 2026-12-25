use kingbase_tokio_postgres::error::DbError;

use crate::{
    connector::kingbase_oracle::KingbaseOracleError,
    error::{Error, ErrorKind, NativeErrorKind},
};

impl From<&DbError> for KingbaseOracleError {
    fn from(value: &DbError) -> Self {
        KingbaseOracleError {
            code: value.code().code().to_owned(),
            severity: value.severity().to_owned(),
            message: value.message().to_owned(),
            detail: value.detail().map(ToOwned::to_owned),
            column: value.column().map(ToOwned::to_owned),
            constraint: value.constraint().map(ToOwned::to_owned),
            hint: value.hint().map(ToOwned::to_owned),
        }
    }
}

/// Converts PostgreSQL-wire driver errors without defining the global
/// `From<kingbase_tokio_postgres::Error> for quaint::Error` implementation a
/// second time when both Kingbase modes are enabled.
pub(crate) fn convert_driver_error(error: kingbase_tokio_postgres::Error) -> Error {
    if error.is_closed() {
        return Error::builder(ErrorKind::Native(NativeErrorKind::ConnectionClosed)).build();
    }

    if let Some(db_error) = error.as_db_error() {
        return KingbaseOracleError::from(db_error).into();
    }

    // ToSql errors wrap the original Quaint error. Recover ownership rather
    // than rebuilding it, preserving its complete classification and metadata.
    if std::error::Error::source(&error).is_some_and(|source| source.is::<Error>()) {
        return *error.into_source().unwrap().downcast::<Error>().unwrap();
    }

    if let Some(tls_error) = try_extracting_tls_error(&error) {
        return tls_error;
    }

    if let Some(io_error) = try_extracting_io_error(&error) {
        return io_error;
    }

    if let Some(uuid_error) = try_extracting_uuid_error(&error) {
        return uuid_error;
    }

    let reason = error.to_string();
    let code = error.code().map(|code| code.code().to_owned());

    if reason == "error connecting to server: timed out" {
        let mut builder = Error::builder(ErrorKind::Native(NativeErrorKind::ConnectTimeout));
        if let Some(code) = code {
            builder.set_original_code(code);
        }
        builder.set_original_message(reason);
        return builder.build();
    }

    if reason.starts_with("error performing TLS handshake") {
        use std::error::Error as _;

        let message = error
            .source()
            .map(|source| format!("{reason}: {source}"))
            .unwrap_or_else(|| reason.clone());
        let mut builder = Error::builder(ErrorKind::Native(NativeErrorKind::TlsError { message }));
        if let Some(code) = code {
            builder.set_original_code(code);
        }
        builder.set_original_message(reason);
        return builder.build();
    }

    let mut builder = Error::builder(ErrorKind::QueryError(error.into()));
    if let Some(code) = code {
        builder.set_original_code(code);
    }
    builder.set_original_message(reason);
    builder.build()
}

fn try_extracting_uuid_error(error: &kingbase_tokio_postgres::Error) -> Option<Error> {
    use std::error::Error as _;

    error
        .source()
        .and_then(|source| source.downcast_ref::<uuid::Error>())
        .map(|error| ErrorKind::UUIDError(error.to_string()))
        .map(|kind| Error::builder(kind).build())
}

fn try_extracting_tls_error(error: &kingbase_tokio_postgres::Error) -> Option<Error> {
    use std::error::Error as _;

    error
        .source()
        .and_then(|source| source.downcast_ref::<native_tls::Error>())
        .map(|error| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: error.to_string(),
            }))
            .build()
        })
}

fn try_extracting_io_error(error: &kingbase_tokio_postgres::Error) -> Option<Error> {
    use std::error::Error as _;

    error
        .source()
        .and_then(|source| source.downcast_ref::<std::io::Error>())
        .map(|error| {
            ErrorKind::Native(NativeErrorKind::ConnectionError(Box::new(std::io::Error::new(
                error.kind(),
                error.to_string(),
            ))))
        })
        .map(|kind| Error::builder(kind).build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::BytesMut;
    use kingbase_postgres_types::{IsNull, ToSql, Type};

    #[derive(Debug)]
    struct InvalidParameter(u8);

    impl ToSql for InvalidParameter {
        fn to_sql(&self, _: &Type, _: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
            let kind = match self.0 {
                0 => ErrorKind::QueryInvalidInput("invalid test parameter".into()),
                1 => ErrorKind::conversion("invalid test encoding"),
                _ => ErrorKind::value_out_of_range("test parameter out of range"),
            };
            let mut error = Error::builder(kind);
            error.set_original_code("test-code");
            error.set_original_message("test-message");
            Err(Box::new(error.build()))
        }

        fn accepts(_: &Type) -> bool {
            true
        }
        kingbase_postgres_types::to_sql_checked!();
    }

    #[tokio::test]
    async fn oracle_parameter_errors_keep_their_kind_and_metadata() {
        use crate::{connector::KingbaseOracleUrl, tests::test_api::kingbase_oracle::CONN_STR};
        let connection = super::super::KingbaseOracle::new(
            KingbaseOracleUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap(),
        )
        .await
        .unwrap();
        for tag in 0..3 {
            let error = connection
                .client
                .query("SELECT $1::text", &[&InvalidParameter(tag)])
                .await
                .unwrap_err();
            let error = convert_driver_error(error);
            assert!(
                matches!(
                    (tag, error.kind()),
                    (0, ErrorKind::QueryInvalidInput(_))
                        | (1, ErrorKind::ConversionError(_))
                        | (2, ErrorKind::ValueOutOfRange { .. })
                ),
                "{error:?}"
            );
            assert_eq!(error.original_code(), Some("test-code"));
            assert_eq!(error.original_message(), Some("test-message"));
        }
        connection.close().await;
    }
}
