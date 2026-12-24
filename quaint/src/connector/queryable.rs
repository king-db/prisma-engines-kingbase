use super::{DescribedQuery, IsolationLevel, ResultSet, Transaction};
use crate::ast::*;
use async_trait::async_trait;

pub trait GetRow {
    fn get_result_row(&self) -> crate::Result<Vec<Value<'static>>>;
}

pub trait TakeRow {
    fn take_result_row(&mut self) -> crate::Result<Vec<Value<'static>>>;
}

pub trait ToColumnNames {
    fn to_column_names(&self) -> Vec<String>;
}

/// Represents a connection or a transaction that can be queried.
#[async_trait]
pub trait Queryable: Send + Sync {
    /// Execute the given query.
    async fn query(&self, q: Query<'_>) -> crate::Result<ResultSet>;

    /// Execute a query given as SQL, interpolating the given parameters.
    async fn query_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet>;

    /// Execute a query given as SQL, interpolating the given parameters.
    ///
    /// On Postgres, query parameters types will be inferred from the values
    /// instead of letting Postgres infer them based on their usage in the SQL query.
    ///
    /// NOTE: This method will eventually be removed & merged into Queryable::query_raw().
    async fn query_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<ResultSet>;

    /// Execute the given query, returning the number of affected rows.
    async fn execute(&self, q: Query<'_>) -> crate::Result<u64>;

    /// Execute a query given as SQL, interpolating the given parameters and
    /// returning the number of affected rows.
    async fn execute_raw(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64>;

    /// Execute a query given as SQL, interpolating the given parameters and
    /// returning the number of affected rows.
    ///
    /// On Postgres, query parameters types will be inferred from the values
    /// instead of letting Postgres infer them based on their usage in the SQL query.
    ///
    /// NOTE: This method will eventually be removed & merged into Queryable::query_raw().
    async fn execute_raw_typed(&self, sql: &str, params: &[Value<'_>]) -> crate::Result<u64>;

    /// Run a command in the database, for queries that can't be run using
    /// prepared statements.
    async fn raw_cmd(&self, cmd: &str) -> crate::Result<()>;

    /// Return the version of the underlying database, queried directly from the
    /// source. This corresponds to the `version()` function on PostgreSQL for
    /// example. The version string is returned directly without any form of
    /// parsing or normalization.
    async fn version(&self) -> crate::Result<Option<String>>;

    /// Prepares a statement and returns type information.
    async fn describe_query(&self, sql: &str) -> crate::Result<DescribedQuery>;

    /// Returns false, if connection is considered to not be in a working state.
    fn is_healthy(&self) -> bool;

    /// Execute a `SELECT` query.
    async fn select(&self, q: Select<'_>) -> crate::Result<ResultSet> {
        self.query(q.into()).await
    }

    /// Execute an `INSERT` query.
    async fn insert(&self, q: Insert<'_>) -> crate::Result<ResultSet> {
        self.query(q.into()).await
    }

    /// Execute an `UPDATE` query, returning the number of affected rows.
    async fn update(&self, q: Update<'_>) -> crate::Result<u64> {
        self.execute(q.into()).await
    }

    /// Execute a `DELETE` query.
    async fn delete(&self, q: Delete<'_>) -> crate::Result<()> {
        self.query(q.into()).await?;
        Ok(())
    }

    /// Execute an arbitrary function in the beginning of each transaction.
    async fn server_reset_query(&self, _: &dyn Transaction) -> crate::Result<()> {
        Ok(())
    }

    /// Statement to begin a transaction
    fn begin_statement(&self) -> &'static str {
        "BEGIN"
    }

    /// Sets the transaction isolation level to given value.
    /// Implementers have to make sure that the passed isolation level is valid for the underlying database.
    async fn set_tx_isolation_level(&self, isolation_level: IsolationLevel) -> crate::Result<()>;

    /// Signals if the isolation level SET needs to happen before or after the tx BEGIN.
    fn requires_isolation_first(&self) -> bool;
}

/// A thing that can start a new transaction.
#[async_trait]
pub trait TransactionCapable: Queryable {
    /// Starts a new transaction
    async fn start_transaction<'a>(
        &'a self,
        isolation: Option<IsolationLevel>,
    ) -> crate::Result<Box<dyn Transaction + 'a>>;
}

macro_rules! impl_default_TransactionCapable {
    ($t:ty) => {
        #[async_trait]
        impl TransactionCapable for $t {
            async fn start_transaction<'a>(
                &'a self,
                isolation: Option<IsolationLevel>,
            ) -> crate::Result<Box<dyn crate::connector::Transaction + 'a>> {
                let opts = crate::connector::TransactionOptions::new(isolation, self.requires_isolation_first());

                Ok(Box::new(
                    crate::connector::DefaultTransaction::new(self, self.begin_statement(), opts).await?,
                ))
            }
        }
    };
}

pub(crate) use impl_default_TransactionCapable;

/// Validate KES placeholders before typed preparation. Declaring types for
/// unused values can otherwise make the server report those as parameters too.
#[cfg(all(test, any(feature = "kingbase-mysql-native", feature = "kingbase-oracle-native")))]
pub(crate) fn check_kingbase_parameter_count(sql: &str, actual: usize, mysql_mode: bool) -> crate::Result<()> {
    check_kingbase_parameter_count_with_string_mode(sql, actual, mysql_mode, mysql_mode)
}

#[cfg(any(feature = "kingbase-mysql-native", feature = "kingbase-oracle-native"))]
pub(crate) fn check_kingbase_parameter_count_with_string_mode(
    sql: &str,
    actual: usize,
    mysql_mode: bool,
    backslash_escapes: bool,
) -> crate::Result<()> {
    use crate::error::{Error, ErrorKind};
    use std::collections::{HashMap, HashSet};

    fn identifier(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
    }

    fn quoted_end(bytes: &[u8], start: usize, quote: u8, escaped: bool) -> usize {
        let mut pos = start + 1;
        while pos < bytes.len() {
            if escaped && bytes[pos] == b'\\' {
                pos = (pos + 2).min(bytes.len());
            } else if bytes[pos] == quote {
                if bytes.get(pos + 1) == Some(&quote) {
                    pos += 2;
                } else {
                    return pos + 1;
                }
            } else {
                pos += 1;
            }
        }
        bytes.len()
    }

    let bytes = sql.as_bytes();
    let mut pos = 0;
    let mut explicit = HashSet::new();
    let mut bindings = Vec::new();
    let mut first_word = None;
    let mut subscripts = Vec::new();
    while pos < bytes.len() {
        // Oracle alternative literals can contain ordinary apostrophes.
        if !mysql_mode {
            let q = if matches!(bytes[pos], b'q' | b'Q') {
                Some(pos)
            } else if matches!(bytes[pos], b'n' | b'N')
                && bytes.get(pos + 1).is_some_and(|byte| matches!(byte, b'q' | b'Q'))
            {
                Some(pos + 1)
            } else {
                None
            };
            if let Some(q) = q.filter(|q| bytes.get(q + 1) == Some(&b'\'')) {
                if let Some(open) = sql.get(q + 2..).and_then(|tail| tail.chars().next()) {
                    let close = match open {
                        '[' => ']',
                        '{' => '}',
                        '(' => ')',
                        '<' => '>',
                        other => other,
                    };
                    let content = q + 2 + open.len_utf8();
                    let delimiter = format!("{close}'");
                    pos = sql[content..]
                        .find(&delimiter)
                        .map_or(bytes.len(), |end| content + end + delimiter.len());
                    continue;
                }
            }
        }
        if matches!(bytes[pos], b'e' | b'E') && bytes.get(pos + 1) == Some(&b'\'') {
            pos = quoted_end(bytes, pos + 1, b'\'', true);
            continue;
        }
        match bytes[pos] {
            b'\'' | b'"' | b'`' => {
                pos = quoted_end(bytes, pos, bytes[pos], backslash_escapes && bytes[pos] == b'\'');
            }
            b'-' if bytes.get(pos + 1) == Some(&b'-') => {
                pos = sql[pos..].find('\n').map_or(bytes.len(), |end| pos + end + 1);
            }
            b'#' if mysql_mode => {
                let operator = ["#>>", "#>", "#-", "#="].into_iter().find(|operator| {
                    sql[pos..].starts_with(operator)
                        && !bytes
                            .get(pos + operator.len())
                            .is_some_and(|byte| b"+-*/<>=~!@#%^&|?".contains(byte))
                });
                pos = if let Some(operator) = operator {
                    pos + operator.len()
                } else {
                    sql[pos..].find('\n').map_or(bytes.len(), |end| pos + end + 1)
                };
            }
            b'/' if bytes.get(pos + 1) == Some(&b'*') => {
                let mut depth = 1;
                pos += 2;
                while pos < bytes.len() && depth > 0 {
                    if bytes[pos..].starts_with(b"/*") {
                        depth += 1;
                        pos += 2;
                    } else if bytes[pos..].starts_with(b"*/") {
                        depth -= 1;
                        pos += 2;
                    } else {
                        pos += 1;
                    }
                }
            }
            b'$' => {
                let start = pos;
                let mut end = pos + 1;
                if bytes
                    .get(end)
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                {
                    while bytes
                        .get(end)
                        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                    {
                        end += 1;
                    }
                }
                if bytes.get(end) == Some(&b'$') {
                    let tag = &sql[start..=end];
                    pos = sql[end + 1..]
                        .find(tag)
                        .map_or(bytes.len(), |close| end + 1 + close + tag.len());
                    continue;
                }
                end = start + 1;
                while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                    end += 1;
                }
                if end > start + 1 {
                    let index = sql[start + 1..end].parse::<usize>().map_err(|_| {
                        Error::builder(ErrorKind::QueryInvalidInput("parameter index overflow".into())).build()
                    })?;
                    if index > 0 {
                        explicit.insert(index);
                    }
                    pos = end;
                } else {
                    pos += 1;
                }
            }
            b'?' if mysql_mode => {
                if bytes
                    .get(pos + 1)
                    .is_some_and(|next| matches!(next, b'?' | b'|' | b'&'))
                {
                    pos += 2;
                } else {
                    bindings.push(None);
                    pos += 1;
                }
            }
            b':' if !mysql_mode => {
                if bytes.get(pos + 1) == Some(&b':') {
                    pos += 2;
                    continue;
                }
                let start = pos + 1;
                pos = start;
                while bytes.get(pos).is_some_and(|byte| identifier(*byte)) {
                    pos += 1;
                }
                let name = &sql[start..pos];
                if !name.is_empty()
                    && !(subscripts.last() == Some(&true) && name.bytes().all(|byte| byte.is_ascii_digit()))
                    && !(bytes.get(pos) == Some(&b'.')
                        && (name.eq_ignore_ascii_case("new") || name.eq_ignore_ascii_case("old")))
                {
                    bindings.push(Some(name));
                }
            }
            b'[' if !mysql_mode => {
                // ARRAY[:1] contains a bind; arr[1:2] contains a slice bound.
                let prefix = sql[..pos].trim_end();
                let preceding_word = prefix.rsplit(|ch: char| !ch.is_alphanumeric() && ch != '_').next();
                let nested_array = subscripts.last() == Some(&false)
                    && prefix.chars().last().is_some_and(|ch| matches!(ch, '[' | ','));
                subscripts
                    .push(!nested_array && !preceding_word.is_some_and(|word| word.eq_ignore_ascii_case("array")));
                pos += 1;
            }
            b']' if !mysql_mode => {
                subscripts.pop();
                pos += 1;
            }
            byte if byte.is_ascii_alphabetic() || byte == b'_' || !byte.is_ascii() => {
                let start = pos;
                pos += 1;
                while bytes.get(pos).is_some_and(|byte| identifier(*byte)) {
                    pos += 1;
                }
                first_word.get_or_insert(&sql[start..pos]);
            }
            _ => pos += 1,
        }
    }

    let reuse_names =
        first_word.is_some_and(|word| word.eq_ignore_ascii_case("begin") || word.eq_ignore_ascii_case("declare"));
    let mut names = HashMap::new();
    let mut expected = explicit.iter().copied().max().unwrap_or(0);
    let mut next = 1;
    for name in bindings {
        if reuse_names && name.is_some_and(|name| names.contains_key(name)) {
            continue;
        }
        while explicit.contains(&next) {
            next += 1;
        }
        expected = expected.max(next);
        if reuse_names {
            if let Some(name) = name {
                names.insert(name, next);
            }
        }
        next += 1;
    }
    if expected != actual {
        return Err(Error::builder(ErrorKind::IncorrectNumberOfParameters { expected, actual }).build());
    }
    Ok(())
}

#[cfg(all(test, any(feature = "kingbase-mysql-native", feature = "kingbase-oracle-native")))]
mod kingbase_parameter_validation_tests {
    use super::check_kingbase_parameter_count;
    use crate::error::ErrorKind;

    #[test]
    fn mysql_escaped_strings_do_not_add_parameters() {
        assert!(check_kingbase_parameter_count(r"SELECT 'it\'s ? ?' WHERE id = ?", 1, true).is_ok());
    }

    #[test]
    fn mysql_hash_comments_do_not_add_parameters() {
        for sql in ["## TODO: why?\nSELECT 1", "#--- ?\nSELECT 1", "#?\nSELECT 1"] {
            assert!(check_kingbase_parameter_count(sql, 0, true).is_ok(), "{sql}");
        }
    }

    #[test]
    fn mysql_json_operators_do_not_add_parameters() {
        for operator in ["?|", "?&", "??", "#>", "#>>", "#-", "#="] {
            let sql = format!("SELECT data {operator} array['a', 'b'] FROM t WHERE id = ?");
            assert!(check_kingbase_parameter_count(&sql, 1, true).is_ok(), "{sql}");
        }
    }

    #[test]
    fn oracle_array_slices_preserve_numeric_and_named_parameters() {
        for (sql, count) in [
            ("SELECT arr[1:2] FROM t WHERE id = $1", 1),
            ("SELECT arr[:2], arr[1:], arr[1:2][3:4] FROM t WHERE id = :id", 1),
            ("SELECT arr[:end], arr[:2] FROM t WHERE id = :1", 2),
            ("SELECT :1, :2, :name", 3),
            ("SELECT ARRAY[:1, :2], arr[1:2] FROM t WHERE id = $3", 3),
            ("SELECT ARRAY[[:1, :2], [:3, :4]], arr[1:2] FROM t", 4),
        ] {
            assert!(check_kingbase_parameter_count(sql, count, false).is_ok(), "{sql}");
        }
    }

    #[test]
    fn detects_missing_and_surplus_values_in_both_modes() {
        for (mysql, sql, expected) in [
            (true, "SELECT ?", 1),
            (false, "SELECT $1", 1),
            (true, "SELECT 1", 0),
            (false, "SELECT 1", 0),
        ] {
            assert!(check_kingbase_parameter_count(sql, expected, mysql).is_ok());
            for actual in [expected + 1, expected + 2] {
                let error = check_kingbase_parameter_count(sql, actual, mysql).unwrap_err();
                assert!(
                    matches!(error.kind(), ErrorKind::IncorrectNumberOfParameters { expected: n, actual: m } if *n == expected && *m == actual)
                );
            }
            if expected > 0 {
                assert!(check_kingbase_parameter_count(sql, 0, mysql).is_err());
            }
        }
    }

    #[test]
    fn ignores_literals_identifiers_and_comments() {
        for (mysql, sql, count) in [
            (
                true,
                "SELECT '?', \"alias?\", `name?`, $$? $9$$, $tag$? $8$tag$, ? /* ? /* $9 */ ? */ -- ?\n # ?\n",
                1,
            ),
            (true, "SELECT E'it\\'s ? $9', 'it''s ? $8', ?", 1),
            (
                false,
                "SELECT '$8', \"$9\", $$:x $7$$, $tag$:y $6$tag$, $1 /* $5 /* $4 */ */ -- $3\n",
                1,
            ),
            (false, "SELECT q'[it's $9 :x]', nq'{it's $8 :y}', Q'!it's $7!', $1", 1),
            (false, "SELECT q'界it's $9 :x界', $1", 1),
            (true, "SELECT field$9, ?", 1),
        ] {
            assert!(check_kingbase_parameter_count(sql, count, mysql).is_ok(), "{sql}");
        }
    }

    #[test]
    fn preserves_numbered_slots_and_mysql_operator_boundaries() {
        for (mysql, sql, count) in [
            (false, "SELECT $2, $1, $1", 2),
            (false, "SELECT $3", 3),
            (true, "SELECT ?, $1", 2),
            (true, "SELECT $3, ?", 3),
            (true, "SELECT $1, ?, $3, ?", 4),
            (true, "SELECT '{}'::jsonb ?? 'key', ?", 1),
            (true, "SELECT '{}'::jsonb #>> ?::text[]", 1),
            (true, "SELECT '{}'::jsonb #- ?::text[]", 1),
            (false, "SELECT $1::text, :name, :name", 3),
            (false, "BEGIN :name := :name; END;", 1),
            (false, "BEGIN :new.name := :old.name; :value := :value; END;", 1),
        ] {
            assert!(check_kingbase_parameter_count(sql, count, mysql).is_ok(), "{sql}");
        }
        assert!(check_kingbase_parameter_count("SELECT $99999999999999999999999999999999", 1, false).is_err());
    }
}
