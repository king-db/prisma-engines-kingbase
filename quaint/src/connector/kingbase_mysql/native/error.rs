use kingbase_tokio_postgres::error::DbError;

use crate::{
    connector::kingbase_mysql::error::KingbaseError,
    error::{Error, ErrorKind, NativeErrorKind},
};

impl From<&DbError> for KingbaseError {
    fn from(value: &DbError) -> Self {
        KingbaseError {
            code: value.code().code().to_string(),
            severity: value.severity().to_string(),
            message: value.message().to_string(),
            detail: value.detail().map(ToString::to_string),
            column: value.column().map(ToString::to_string),
            constraint: value.constraint().map(ToString::to_string),
            hint: value.hint().map(ToString::to_string),
        }
    }
}

impl From<kingbase_tokio_postgres::error::Error> for Error {
    fn from(e: kingbase_tokio_postgres::error::Error) -> Error {
        if e.is_closed() {
            return Error::builder(ErrorKind::Native(NativeErrorKind::ConnectionClosed)).build();
        }

        if let Some(db_error) = e.as_db_error() {
            return KingbaseError::from(db_error).into();
        }

        if let Some(parameter_error) = try_extracting_parameter_error(&e) {
            return parameter_error;
        }

        if let Some(tls_error) = try_extracting_tls_error(&e) {
            return tls_error;
        }

        // Same for IO errors.
        if let Some(io_error) = try_extracting_io_error(&e) {
            return io_error;
        }

        if let Some(uuid_error) = try_extracting_uuid_error(&e) {
            return uuid_error;
        }

        let reason = format!("{e}");
        let code = e.code().map(|c| c.code());

        match reason.as_str() {
            "error connecting to server: timed out" => {
                let mut builder = Error::builder(ErrorKind::Native(NativeErrorKind::ConnectTimeout));

                if let Some(code) = code {
                    builder.set_original_code(code);
                };

                builder.set_original_message(reason);
                builder.build()
            } // sigh...
            // https://github.com/sfackler/rust-postgres/blob/0c84ed9f8201f4e5b4803199a24afa2c9f3723b2/tokio-postgres/src/connect_tls.rs#L37
            // `kingbase-tokio-postgres` may omit the detailed handshake reason from
            // the outer error (for example, it reports just
            // `error performing TLS handshake` when the server has TLS disabled).
            // Match the stable prefix so these failures are still exposed as TLS
            // errors instead of generic query errors.
            reason if reason.starts_with("error performing TLS handshake") => {
                use std::error::Error as _;

                let message = e
                    .source()
                    .map(|source| format!("{reason}: {source}"))
                    .unwrap_or_else(|| reason.to_owned());
                let mut builder = Error::builder(ErrorKind::Native(NativeErrorKind::TlsError { message }));

                if let Some(code) = code {
                    builder.set_original_code(code);
                };

                builder.set_original_message(reason);
                builder.build()
            } // double sigh
            _ => {
                let code = code.map(|c| c.to_string());
                let mut builder = Error::builder(ErrorKind::QueryError(e.into()));

                if let Some(code) = code {
                    builder.set_original_code(code);
                };

                builder.set_original_message(reason);
                builder.build()
            }
        }
    }
}

/// The driver wraps errors returned by parameter codecs. Preserve Quaint's
/// error classification so integer overflows retain their user-facing code.
fn try_extracting_parameter_error(err: &kingbase_tokio_postgres::error::Error) -> Option<Error> {
    use std::error::Error as _;

    let source = err.source()?;
    if source.is::<kingbase_postgres_types::kingbase::MySqlBitError>()
        || source.is::<kingbase_postgres_types::kingbase::MySqlDateError>()
        || source.is::<kingbase_postgres_types::kingbase::MySqlTimeError>()
    {
        return Some(Error::builder(ErrorKind::value_out_of_range(source.to_string())).build());
    }
    let source = source.downcast_ref::<Error>()?;
    let kind = match source.kind() {
        ErrorKind::ValueOutOfRange { message } => ErrorKind::value_out_of_range(message.clone()),
        ErrorKind::ConversionError(message) => ErrorKind::conversion(message.clone()),
        _ => return None,
    };
    let mut builder = Error::builder(kind);
    if let Some(code) = source.original_code() {
        builder.set_original_code(code);
    }
    if let Some(message) = source.original_message() {
        builder.set_original_message(message);
    }
    Some(builder.build())
}

fn try_extracting_uuid_error(err: &kingbase_tokio_postgres::error::Error) -> Option<Error> {
    use std::error::Error as _;

    err.source()
        .and_then(|err| err.downcast_ref::<uuid::Error>())
        .map(|err| ErrorKind::UUIDError(format!("{err}")))
        .map(|kind| Error::builder(kind).build())
}

fn try_extracting_tls_error(err: &kingbase_tokio_postgres::error::Error) -> Option<Error> {
    use std::error::Error as _;

    err.source()
        .and_then(|err| err.downcast_ref::<native_tls::Error>())
        .map(|err| {
            Error::builder(ErrorKind::Native(NativeErrorKind::TlsError {
                message: err.to_string(),
            }))
            .build()
        })
}

fn try_extracting_io_error(err: &kingbase_tokio_postgres::error::Error) -> Option<Error> {
    use std::error::Error as _;

    err.source()
        .and_then(|err| err.downcast_ref::<std::io::Error>())
        .map(|err| {
            ErrorKind::Native(NativeErrorKind::ConnectionError(Box::new(std::io::Error::new(
                err.kind(),
                format!("{err}"),
            ))))
        })
        .map(|kind| Error::builder(kind).build())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::BytesMut;
    use kingbase_postgres_types::kingbase::{MySqlBit, MySqlDate, MySqlTime};
    use kingbase_postgres_types::{IsNull, ToSql, Type};

    #[derive(Debug)]
    struct OutOfRangeParameter(u8);

    impl ToSql for OutOfRangeParameter {
        fn to_sql(&self, _: &Type, _: &mut BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
            let error: Box<dyn std::error::Error + Sync + Send> = match self.0 {
                0 => Box::new(MySqlBit::from_u64(7, 128).unwrap_err()),
                1 => Box::new(MySqlDate::from_ymd(10_000_000, 1, 1).unwrap_err()),
                _ => Box::new(MySqlTime::from_parts(false, u32::MAX, 0, 0, 0).unwrap_err()),
            };
            Err(error)
        }
        fn accepts(_: &Type) -> bool {
            true
        }
        kingbase_postgres_types::to_sql_checked!();
    }

    #[tokio::test]
    async fn issue_21_mysql_codec_range_errors_keep_value_out_of_range_classification() {
        use crate::{
            connector::{KingbaseMysql, KingbaseMysqlUrl},
            tests::test_api::kingbase_mysql::CONN_STR,
        };
        let connection =
            KingbaseMysql::new(KingbaseMysqlUrl::new(url::Url::parse(CONN_STR.as_str()).unwrap()).unwrap())
                .await
                .unwrap();
        for tag in 0..3 {
            let driver_error = connection
                .client
                .query("SELECT $1::text", &[&OutOfRangeParameter(tag)])
                .await
                .unwrap_err();
            let error: Error = driver_error.into();
            assert!(matches!(error.kind(), ErrorKind::ValueOutOfRange { .. }), "{error:?}");
        }
        connection.close().await;
    }
}
