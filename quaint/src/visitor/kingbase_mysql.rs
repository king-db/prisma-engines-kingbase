use crate::{
    ast::{Expression, ExpressionKind, Query, TypeFamily, Value, ValueType},
    error::{Error, ErrorKind},
    visitor::{self, mysql::MysqlVisitorHooks, Mysql, Visitor},
};

/// MySQL SQL generation with Kingbase-specific full-text search, JSON literals and identifier escaping.
pub struct KingbaseMysql;
impl KingbaseMysql {
    pub fn build<'a, Q: Into<Query<'a>>>(query: Q) -> crate::Result<(String, Vec<Value<'a>>)> {
        let (sql, parameters) = Mysql::build_with_hooks(
            query,
            true,
            MysqlVisitorHooks {
                json_build_obj_expr: Some(visit_json_build_obj_expr),
                raw_json: Some(visit_raw_json),
            },
        )?;
        let count = parameter_positions(&sql).len();
        let sql = rewrite_full_text_search(sql, &parameters)?;
        let sql = rewrite_integer_coalesce_parameters(sql, &parameters);
        if parameter_positions(&sql).len() != count {
            return Err(fulltext_conversion_error(
                "Kingbase SQL rewrite changed the parameter count",
            ));
        }
        Ok((sql, parameters))
    }
}

/// KES can infer a text operand for COALESCE(COUNT(...), ?) even when
/// the protocol declares an integer. Cast direct integer arguments explicitly.
fn rewrite_integer_coalesce_parameters(sql: String, parameters: &[Value<'_>]) -> String {
    if parameters.is_empty() {
        return sql;
    }
    let positions = parameter_positions(&sql);
    let mut edits = Vec::new();
    let mut search_start = 0;
    while let Some((_, open)) = find_function(&sql, search_start, "COALESCE") {
        let close = match matching_parenthesis(&sql, open) {
            Some(close) => close,
            None => break,
        };
        let mut argument_start = open + 1;
        let mut cursor = argument_start;
        while cursor <= close {
            if cursor == close || sql.as_bytes()[cursor] == b',' {
                let argument = &sql[argument_start..cursor];
                if argument.trim() == "?" {
                    let position = argument_start + argument.find('?').unwrap();
                    if let Ok(index) = positions.binary_search(&position) {
                        let cast = match parameters.get(index).map(|value| &value.typed) {
                            Some(ValueType::Int32(_)) => Some("INTEGER"),
                            Some(ValueType::Int64(_)) => Some("BIGINT"),
                            _ => None,
                        };
                        if let Some(cast) = cast {
                            edits.push((position, cast));
                        }
                    }
                }
                argument_start = cursor + 1;
            } else if let Some(end) = non_code_end(&sql, cursor) {
                cursor = end;
                continue;
            } else if sql.as_bytes()[cursor] == b'(' {
                if let Some(end) = matching_parenthesis(&sql, cursor) {
                    cursor = end + 1;
                    continue;
                }
            }
            cursor += 1;
        }
        // Inspect nested COALESCE expressions as well; edits are disjoint.
        search_start = open + 1;
    }
    if edits.is_empty() {
        return sql;
    }
    edits.sort_unstable_by_key(|(position, _)| *position);
    let mut result = String::with_capacity(sql.len() + edits.len() * 16);
    let mut cursor = 0;
    for (position, cast) in edits {
        result.push_str(&sql[cursor..position]);
        result.push_str("CAST(? AS ");
        result.push_str(cast);
        result.push(')');
        cursor = position + 1;
    }
    result.push_str(&sql[cursor..]);
    result
}

fn visit_json_build_obj_expr<'a>(visitor: &mut Mysql<'a>, expr: Expression<'a>) -> visitor::Result {
    if let ExpressionKind::Column(column) = expr.kind() {
        match (column.type_family.as_ref(), column.native_type.as_deref()) {
            (
                Some(TypeFamily::Text(_)),
                Some("LONGBLOB" | "BLOB" | "MEDIUMBLOB" | "SMALLBLOB" | "TINYBLOB" | "VARBINARY" | "BINARY" | "BIT"),
            ) => {
                return visitor.surround_with("to_base64(CAST(", " AS VARBINARY))", |visitor| {
                    visitor.visit_expression(expr)
                });
            }
            (_, Some("FLOAT")) => {
                return visitor.surround_with("CAST(", " AS CHAR)", |visitor| visitor.visit_expression(expr));
            }
            (Some(TypeFamily::DateTime), Some("TIMESTAMP")) => {
                // KES renders TIMESTAMP JSON in the session zone, while Prisma parses
                // relation DateTime text as UTC. Normalize this value without changing
                // the caller's session zone. DATETIME already contains UTC wall time.
                return visitor.surround_with(
                    "to_char(CAST(",
                    " AS pg_catalog.timestamptz) AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS.US')",
                    |visitor| visitor.visit_expression(expr),
                );
            }
            _ => {}
        }
    }
    visitor.visit_expression(expr)
}

fn visit_raw_json(visitor: &mut Mysql<'_>, value: &serde_json::Value) -> visitor::Result {
    let json = serde_json::to_string(value)?.replace('\'', "''");
    visitor.write(format!("CAST('{json}' AS JSON)"))
}

/// Rewrites MySQL MATCH SQL to Kingbase full-text functions while preserving
/// search parameters verbatim. Both Kingbase providers accept native tsquery
/// expressions. The fixed `simple` configuration matches MySQL-mode GIN indexes.
fn rewrite_full_text_search(sql: String, parameters: &[Value<'_>]) -> crate::Result<String> {
    const MATCH: &str = "MATCH";
    const AGAINST: &str = "AGAINST";
    const BOOLEAN_MODE: &str = "IN BOOLEAN MODE";

    let mut output = String::with_capacity(sql.len());
    let mut cursor = 0;
    let mut search_start = 0;

    while let Some((match_start, match_open)) = find_function(&sql, search_start, MATCH) {
        if sql.as_bytes().get(match_open) != Some(&b'(') {
            search_start = match_start + MATCH.len();
            continue;
        }

        let Some(columns_end) = matching_parenthesis(&sql, match_open) else {
            break;
        };

        let against_start = skip_whitespace(&sql, columns_end + 1);
        if !sql[against_start..].starts_with(AGAINST) {
            search_start = columns_end + 1;
            continue;
        }

        let against_open = skip_whitespace(&sql, against_start + AGAINST.len());
        if sql.as_bytes().get(against_open) != Some(&b'(') {
            search_start = against_start + AGAINST.len();
            continue;
        }

        let Some(against_end) = matching_parenthesis(&sql, against_open) else {
            break;
        };

        let Some(mode_start) = sql[against_open + 1..against_end]
            .rfind(BOOLEAN_MODE)
            .map(|offset| against_open + 1 + offset)
        else {
            search_start = against_end + 1;
            continue;
        };

        if !sql[mode_start + BOOLEAN_MODE.len()..against_end].trim().is_empty() {
            search_start = against_end + 1;
            continue;
        }

        let document = fulltext_document(&sql[match_open + 1..columns_end]);
        let query = sql[against_open + 1..mode_start].trim();
        let query_parameter_index = fulltext_query_parameter_index(query, &sql)?;
        // Validate the parameter shape without interpreting its search language.
        // Bound search strings reach to_tsquery unchanged.
        validate_fulltext_query_parameter(parameters, query_parameter_index)?;

        output.push_str(&sql[cursor..match_start]);

        if is_fulltext_relevance_expression(&sql, match_start, against_end) {
            output.push_str("ts_rank(to_tsvector('simple', ");
            output.push_str(&document);
            output.push_str("), to_tsquery('simple', ");
            output.push_str(query);
            output.push_str("))");
        } else {
            output.push_str("to_tsvector('simple', ");
            output.push_str(&document);
            output.push_str(") @@ to_tsquery('simple', ");
            output.push_str(query);
            output.push(')');
        }

        cursor = against_end + 1;
        search_start = cursor;
    }

    output.push_str(&sql[cursor..]);
    Ok(output)
}

fn fulltext_query_parameter_index(query: &str, sql: &str) -> crate::Result<usize> {
    if query != "?" {
        return Err(fulltext_conversion_error(
            "Kingbase MySQL full-text search requires a parameterized search string",
        ));
    }

    let query_position = query.as_ptr() as usize - sql.as_ptr() as usize;
    parameter_positions(sql)
        .binary_search(&query_position)
        .map_err(|_| fulltext_conversion_error("Kingbase MySQL full-text search parameter could not be located"))
}

fn validate_fulltext_query_parameter(parameters: &[Value<'_>], index: usize) -> crate::Result<()> {
    match parameters.get(index).map(|parameter| &parameter.typed) {
        Some(ValueType::Text(Some(_))) => Ok(()),
        _ => Err(fulltext_conversion_error(
            "Kingbase MySQL full-text search requires a non-null string search value",
        )),
    }
}

fn fulltext_conversion_error(message: impl Into<String>) -> Error {
    let message = message.into();
    let mut builder = Error::builder(ErrorKind::conversion(message.clone()));
    builder.set_original_message(message);
    builder.build()
}

fn fulltext_document(columns: &str) -> String {
    // Commas inside quoted identifiers or nested expressions are not column
    // separators. Use the same SQL scanner as MATCH/AGAINST rewriting.
    let mut parts = Vec::new();
    let mut start = 0;
    let mut index = 0;
    let mut depth = 0;
    while index < columns.len() {
        if let Some(end) = non_code_end(columns, index) {
            index = end;
            continue;
        }
        match columns.as_bytes()[index] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&columns[start..index]);
                start = index + 1;
            }
            _ => (),
        }
        index += 1;
    }
    parts.push(&columns[start..]);
    parts
        .into_iter()
        .map(|column| format!("COALESCE({}, '')", column.trim()))
        .reduce(|document, column| format!("textcat({document}, textcat(' ', {column}))"))
        .expect("a MySQL MATCH expression must contain at least one column")
}

fn is_fulltext_relevance_expression(sql: &str, match_start: usize, against_end: usize) -> bool {
    let bytes = sql.as_bytes();
    let mut relevance = false;
    let mut scopes = Vec::new();
    let mut index = 0;

    // Cursor scores are selected in nested queries. Track each scope so an
    // outer FROM/WHERE or an inner ORDER BY cannot change another query's role.
    while index < match_start {
        if let Some(end) = non_code_end(sql, index) {
            index = end;
            continue;
        }

        match bytes[index] {
            b'(' => scopes.push(relevance),
            b')' => relevance = scopes.pop().unwrap_or(false),
            byte if is_identifier_byte(byte) => {
                let start = index;
                while index < match_start && is_identifier_byte(bytes[index]) {
                    index += 1;
                }
                match &sql[start..index] {
                    "SELECT" => relevance = true,
                    "FROM" | "WHERE" | "HAVING" | "ON" => relevance = false,
                    "ORDER" if sql[skip_whitespace(sql, index)..].starts_with("BY ") => relevance = true,
                    _ => {}
                }
                continue;
            }
            _ => {}
        }
        index += 1;
    }

    relevance
        || matches!(
            sql[against_end + 1..].trim_start().as_bytes().first(),
            Some(b'>' | b'<' | b'=')
        )
        || previous_non_whitespace(bytes, match_start).is_some_and(|pos| matches!(bytes[pos], b'>' | b'<' | b'='))
}

fn parameter_positions(sql: &str) -> Vec<usize> {
    let bytes = sql.as_bytes();
    let mut positions = Vec::new();
    let mut index = 0;

    while index < bytes.len() {
        let byte = bytes[index];

        if let Some(end) = non_code_end(sql, index) {
            index = end;
            continue;
        }

        if byte == b'?' {
            positions.push(index);
        }

        index += 1;
    }

    positions
}

fn previous_non_whitespace(bytes: &[u8], start: usize) -> Option<usize> {
    (0..start).rev().find(|index| !bytes[*index].is_ascii_whitespace())
}

/// Find an unqualified function token in SQL code, never inside a quoted
/// identifier, literal or comment. Callers resume after a complete function.
fn find_function(sql: &str, start: usize, name: &str) -> Option<(usize, usize)> {
    let bytes = sql.as_bytes();
    let mut index = start;
    while index < bytes.len() {
        if let Some(end) = non_code_end(sql, index) {
            index = end;
        } else if is_identifier_byte(bytes[index]) {
            let token_start = index;
            while index < bytes.len() && is_identifier_byte(bytes[index]) {
                index += 1;
            }
            if sql[token_start..index].eq_ignore_ascii_case(name)
                && !previous_non_whitespace(bytes, token_start).is_some_and(|pos| bytes[pos] == b'.')
            {
                let open = skip_whitespace(sql, index);
                if bytes.get(open) == Some(&b'(') {
                    return Some((token_start, open));
                }
            }
        } else {
            index += 1;
        }
    }
    None
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

/// Return the first byte after a quoted/commented region. Handle both MySQL
/// quoting and the dollar strings accepted by Kingbase MySQL mode.
fn non_code_end(sql: &str, start: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let first = *bytes.get(start)?;
    if matches!(first, b'\'' | b'"' | b'`') {
        let mut index = start + 1;
        while index < bytes.len() {
            if first != b'`' && bytes[index] == b'\\' {
                index = (index + 2).min(bytes.len());
            } else if bytes[index] == first {
                if bytes.get(index + 1) == Some(&first) {
                    index += 2;
                } else {
                    return Some(index + 1);
                }
            } else {
                index += 1;
            }
        }
        return Some(bytes.len());
    }
    if first == b'#' || bytes[start..].starts_with(b"--") {
        return Some(sql[start..].find('\n').map_or(bytes.len(), |offset| start + offset + 1));
    }
    if bytes[start..].starts_with(b"/*") {
        let mut index = start + 2;
        let mut depth = 1;
        while index + 1 < bytes.len() {
            if bytes[index..].starts_with(b"/*") {
                depth += 1;
                index += 2;
            } else if bytes[index..].starts_with(b"*/") {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return Some(index);
                }
            } else {
                index += 1;
            }
        }
        return Some(bytes.len());
    }
    if first == b'$' {
        let mut end = start + 1;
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
            return Some(
                sql[end + 1..]
                    .find(tag)
                    .map_or(bytes.len(), |offset| end + 1 + offset + tag.len()),
            );
        }
    }
    None
}

fn skip_whitespace(sql: &str, mut index: usize) -> usize {
    while sql.as_bytes().get(index).is_some_and(u8::is_ascii_whitespace) {
        index += 1;
    }

    index
}

fn matching_parenthesis(sql: &str, open_paren: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 0;
    let mut index = open_paren;

    while index < bytes.len() {
        let byte = bytes[index];

        if let Some(end) = non_code_end(sql, index) {
            index = end;
            continue;
        }

        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }

        index += 1;
    }

    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn issue_45_fulltext_columns_preserve_quoted_commas_and_nested_expressions() {
        for (input, expected) in [
            ("`title,main`", "COALESCE(`title,main`, '')"),
            (
                "`a,b`, `c``d,e`",
                "textcat(COALESCE(`a,b`, ''), textcat(' ', COALESCE(`c``d,e`, '')))",
            ),
            (
                "COALESCE(`a,b`, ''), `c`",
                "textcat(COALESCE(COALESCE(`a,b`, ''), ''), textcat(' ', COALESCE(`c`, '')))",
            ),
        ] {
            assert_eq!(super::fulltext_document(input), expected);
        }
    }

    use super::*;
    use crate::ast::Order;
    use crate::{ast::*, visitor::Visitor};

    #[test]
    fn backslash_in_backtick_identifier_does_not_hide_parameters() {
        let sql = r"SELECT `path\` FROM `t` WHERE `id` = ?";
        assert_eq!(non_code_end(sql, 7), Some(14));
        assert_eq!(parameter_positions(sql), vec![sql.rfind('?').unwrap()]);

        let sql = r"SELECT `path\`, COALESCE(`n`, ?) FROM `t` WHERE `id` = ?";
        assert_eq!(
            rewrite_integer_coalesce_parameters(sql.into(), &[Value::int64(0), Value::int32(1)]),
            sql.replace("COALESCE(`n`, ?)", "COALESCE(`n`, CAST(? AS BIGINT))")
        );
        assert_eq!(parameter_positions(r"SELECT `a``?\`, ?"), vec![16]);
    }

    #[test]
    fn coalesce_integer_parameters_use_explicit_types_and_keep_bind_order() {
        let nested = coalesce::<Expression, _>(vec![Column::from("count").into(), Value::int32(0).into()]);
        let query = Select::default()
            .value(Value::int64(7))
            .value(coalesce::<Expression, _>(vec![nested.into(), Value::int64(1).into()]))
            .value(Value::text("COALESCE(?, ?)"));
        let (sql, params) = KingbaseMysql::build(query.clone()).unwrap();
        assert_eq!(
            sql,
            "SELECT ?, COALESCE(COALESCE(`count`, CAST(? AS INTEGER)), CAST(? AS BIGINT)), ?"
        );
        assert_eq!(
            params,
            vec![
                Value::int64(7),
                Value::int32(0),
                Value::int64(1),
                Value::text("COALESCE(?, ?)")
            ]
        );
        let (sql, mysql_params) = Mysql::build(query).unwrap();
        assert_eq!(sql, "SELECT ?, COALESCE(COALESCE(`count`, ?), ?), ?");
        assert_eq!(mysql_params, params);
    }

    #[test]
    fn coalesce_rewrite_ignores_quoted_commented_and_qualified_functions() {
        let sql = "SELECT 'COALESCE(?, ?)', `COALESCE(?)`, custom.COALESCE(?, ?), /* COALESCE(?, ?) */ COALESCE(`n`, ?) -- COALESCE(?, ?)";
        let params = vec![Value::int64(1), Value::int64(2), Value::int64(0)];
        assert_eq!(
            rewrite_integer_coalesce_parameters(sql.into(), &params),
            sql.replace("COALESCE(`n`, ?)", "COALESCE(`n`, CAST(? AS BIGINT))")
        );
    }

    #[test]
    fn coalesce_rewrite_preserves_other_parameter_types_and_compound_expressions() {
        let sql = "SELECT COALESCE(?, ?), COALESCE(NULL, ? + 1)";
        let params = vec![
            Value::text("text"),
            Value::numeric("1.25".parse().unwrap()),
            Value::int64(0),
        ];
        assert_eq!(rewrite_integer_coalesce_parameters(sql.into(), &params), sql);
    }

    #[test]
    fn json_float_cast_is_scoped_to_kingbase() {
        let column = Column::from("value").native_column_type(Some("FLOAT"));
        let query = Select::default().value(json_build_object(vec![("value".into(), column.into())]));
        let (sql, params) = KingbaseMysql::build(query.clone()).unwrap();
        assert_eq!(sql, "SELECT JSON_OBJECT('value', CAST(`value` AS CHAR))");
        assert!(params.is_empty());
        let (sql, params) = Mysql::build(query).unwrap();
        assert_eq!(sql, "SELECT JSON_OBJECT('value', CONVERT(`value`, CHAR))");
        assert!(params.is_empty());
    }

    #[test]
    fn json_binary_cast_preserves_width_without_changing_mysql() {
        for native_type in [
            "BIT",
            "BINARY",
            "VARBINARY",
            "TINYBLOB",
            "SMALLBLOB",
            "MEDIUMBLOB",
            "BLOB",
            "LONGBLOB",
        ] {
            let column = Column::from("value")
                .native_column_type(Some(native_type))
                .type_family(TypeFamily::Text(None));
            let query = Select::default().value(json_build_object(vec![("value".into(), column.into())]));
            let (sql, params) = KingbaseMysql::build(query.clone()).unwrap();
            assert_eq!(
                sql,
                "SELECT JSON_OBJECT('value', to_base64(CAST(`value` AS VARBINARY)))"
            );
            assert!(params.is_empty());
            let (sql, params) = Mysql::build(query).unwrap();
            assert_eq!(sql, "SELECT JSON_OBJECT('value', to_base64(`value`))");
            assert!(params.is_empty());
        }
    }

    #[test]
    fn raw_json_literals_use_native_cast_and_keep_mysql_output_unchanged() {
        use crate::ast::*;
        for json in [
            serde_json::json!([]),
            serde_json::json!({"text": "it's fine", "values": [null, true, 1]}),
        ] {
            let query = Select::default().value(Value::json(json.clone()).raw());
            let literal = serde_json::to_string(&json).unwrap();
            let (sql, params) = KingbaseMysql::build(query.clone()).unwrap();
            assert_eq!(sql, format!("SELECT CAST('{}' AS JSON)", literal.replace('\'', "''")));
            assert!(params.is_empty());
            let (sql, params) = Mysql::build(query).unwrap();
            assert_eq!(sql, format!("SELECT CONVERT('{literal}', JSON)"));
            assert!(params.is_empty());
        }
    }

    #[test]
    fn json_path_parameters_keep_mysql_sql_and_bind_order() {
        for path in ["$.a", "$.\"汉字\"", "$[1]", "$.\"a\\\":{\""] {
            for extract_as_string in [false, true] {
                let query = Select::from_table("data")
                    .value(Value::text("before"))
                    .value(json_extract(
                        Column::from("json"),
                        JsonPath::string(path),
                        extract_as_string,
                    ))
                    .value(Value::int32(42));
                let mysql = Mysql::build(query.clone()).unwrap();
                let kingbase = KingbaseMysql::build(query).unwrap();
                assert_eq!(kingbase, mysql);
                assert_eq!(
                    kingbase.1,
                    vec![Value::text("before"), Value::text(path), Value::int32(42)]
                );
            }
        }
    }

    #[test]
    fn identifier_escaping_is_scoped_to_kingbase_without_changing_values() {
        let value = "a`b 'literal'";
        let query = Select::from_table(Table::from("ta`ble").alias("al`ias"))
            .column(Column::from(("al`ias", "co`l")).alias("out`put"))
            .so_that(Column::from(("al`ias", "co`l")).equals(value));

        let (kingbase, parameters) = KingbaseMysql::build(query.clone()).unwrap();
        assert_eq!(
            kingbase,
            "SELECT `al``ias`.`co``l` AS `out``put` FROM `ta``ble` AS `al``ias` WHERE `al``ias`.`co``l` = ?"
        );
        assert_eq!(parameters, vec![Value::text(value)]);

        // Preserve the upstream MySQL visitor's output even for embedded quote
        // characters: Kingbase fixes must not silently change native MySQL.
        let (mysql, native_parameters) = Mysql::build(query).unwrap();
        assert_eq!(
            mysql,
            "SELECT `al`ias`.`co`l` AS `out`put` FROM `ta`ble` AS `al`ias` WHERE `al`ias`.`co`l` = ?"
        );
        assert_eq!(native_parameters, parameters);
    }
    #[test]
    fn sum_parameters_use_mysql_sql_and_keep_their_types() {
        for parameter in [
            Value::int32(1),
            Value::int64(2147483648_i64),
            Value::float(0.1),
            Value::double(0.1),
            Value::numeric("1.5".parse().unwrap()),
            Value::null_int32(),
            Value::null_int64(),
            Value::null_float(),
            Value::null_double(),
            Value::null_numeric(),
        ] {
            let query = Select::default().value(crate::ast::sum(parameter.clone()));
            let (actual, params) = KingbaseMysql::build(query.clone()).unwrap();
            let (mysql, mysql_params) = Mysql::build(query).unwrap();
            assert_eq!(actual, "SELECT SUM(?)");
            assert_eq!(actual, mysql);
            assert_eq!(params, mysql_params);
            assert_eq!(params, vec![parameter]);
        }
    }
    #[test]
    fn decimal_sum_matches_mysql_without_coercing_parameters_or_columns() {
        for parameter in [
            Value::numeric("1.25".parse().unwrap()),
            Value::numeric("-1.25".parse().unwrap()),
            Value::numeric("1E-31".parse().unwrap()),
            Value::numeric("123456789012345678901234567890.123456789".parse().unwrap()),
            Value::null_numeric(),
        ] {
            let query = Select::from_table("Product")
                .value(crate::ast::sum(parameter.clone()))
                .value(crate::ast::sum(Column::from("price")));
            let (actual, parameters) = KingbaseMysql::build(query.clone()).unwrap();
            let (mysql, mysql_parameters) = Mysql::build(query).unwrap();

            assert_eq!(actual, mysql);
            assert_eq!(parameters, mysql_parameters);
            assert_eq!(parameters, vec![parameter]);
        }
    }
    #[test]
    fn function_shaped_identifiers_are_preserved() {
        for name in [
            "uuid()",
            "JSON_UNQUOTE(v)",
            "JSON_CONTAINS(a,b)",
            "JSON_EXTRACT(v,CONCAT(a,b))",
            "SUM(?)",
            "MATCH(a) AGAINST (? IN BOOLEAN MODE)",
            "中文uuid()",
        ] {
            let (sql, params) = KingbaseMysql::build(Select::default().column(Column::from(name))).unwrap();
            assert_eq!(sql, format!("SELECT `{name}`"));
            assert!(params.is_empty());
        }
    }
    #[test]
    fn json_unquote_uses_mysql_for_columns_parameters_and_nested_calls() {
        for query in [
            Select::default().value(json_unquote(col!("json"))),
            Select::default().value(json_unquote(Value::text("hello"))),
            Select::default().value(json_unquote(Value::json(serde_json::json!({"a": 1})))),
            Select::default().value(json_unquote(Value::null_text())),
            Select::default().value(json_unquote(json_unquote(Value::text("\"hello\"")))),
        ] {
            let (sql, params) = KingbaseMysql::build(query.clone()).unwrap();
            let (mysql, mysql_params) = Mysql::build(query).unwrap();
            assert_eq!(sql, mysql);
            assert_eq!(params, mysql_params);
            assert!(sql.contains("JSON_UNQUOTE("), "{sql}");
            assert!(!sql.contains(" AS jsonb") && !sql.contains("JSONPATH"), "{sql}");
        }
    }
    #[test]
    fn json_contains_and_dynamic_paths_use_mysql_sql_and_parameters() {
        let document: Expression = col!("json").into();
        for condition in [
            document.clone().json_array_contains(serde_json::json!([1, null])),
            document.clone().json_array_not_contains(serde_json::json!(["a"])),
            document.clone().json_array_begins_with(serde_json::json!(1)),
            document.clone().json_array_not_begins_with(serde_json::json!(1)),
            document.clone().json_array_ends_into(serde_json::json!(2)),
            document.json_array_not_ends_into(serde_json::json!(2)),
        ] {
            let query = Select::from_table("data")
                .value(Value::text("before"))
                .so_that(condition);
            let (mysql, mysql_parameters) = Mysql::build(query.clone()).unwrap();
            let (sql, parameters) = KingbaseMysql::build(query).unwrap();
            assert_eq!(sql, mysql);
            assert_eq!(parameters, mysql_parameters);
            assert!(!sql.contains("JSONPATH") && !sql.contains("sys.JSON_CONTAINS"), "{sql}");
        }
    }
    #[test]
    fn json_comparisons_use_mysql_sql_and_scalar_parameters() {
        for (value, parameter) in [
            (serde_json::json!(1), Value::int64(1)),
            (serde_json::json!(1.25), Value::double(1.25)),
            (serde_json::json!("alice"), Value::text("alice")),
        ] {
            let path: Expression = json_extract(col!("json"), JsonPath::string("$.a"), false).into();
            let scalar: Expression = Value::json(value.clone()).into();
            for (condition, sign, reversed) in [
                (path.clone().greater_than(scalar.clone()), ">", false),
                (path.clone().greater_than_or_equals(scalar.clone()), ">=", false),
                (path.clone().less_than(scalar.clone()), "<", false),
                (path.clone().less_than_or_equals(scalar.clone()), "<=", false),
                (scalar.clone().greater_than(path.clone()), ">", true),
                (scalar.clone().greater_than_or_equals(path.clone()), ">=", true),
                (scalar.clone().less_than(path.clone()), "<", true),
                (scalar.less_than_or_equals(path), "<=", true),
            ] {
                let query = Select::from_table("data")
                    .value(Value::text("before"))
                    .so_that(condition);
                let (mysql, mysql_parameters) = Mysql::build(query.clone()).unwrap();
                let (sql, parameters) = KingbaseMysql::build(query).unwrap();
                assert_eq!(sql, mysql);
                assert_eq!(parameters, mysql_parameters);
                let extract = "JSON_EXTRACT(`json`, ?)";
                let (comparison, expected_parameters) = if reversed {
                    (
                        format!("? {sign} {extract}"),
                        vec![Value::text("before"), parameter.clone(), Value::text("$.a")],
                    )
                } else {
                    (
                        format!("{extract} {sign} ?"),
                        vec![Value::text("before"), Value::text("$.a"), parameter.clone()],
                    )
                };
                assert_eq!(sql, format!("SELECT ? FROM `data` WHERE {comparison}"));
                assert_eq!(parameters, expected_parameters);
            }
        }
    }
    #[test]
    fn full_text_filters_use_kingbase_syntax() {
        let search: Expression = text_search(&[Column::from("name"), Column::from("email")]).into();
        let query = Select::from_table("User").so_that(search.matches("John & Smith"));
        let (sql, params) = KingbaseMysql::build(query).unwrap();

        assert_eq!(
            "SELECT `User`.* FROM `User` WHERE to_tsvector('simple', textcat(COALESCE(`name`, ''), textcat(' ', COALESCE(`email`, '')))) @@ to_tsquery('simple', ?)",
            sql
        );
        assert_eq!(params, vec![Value::text("John & Smith")]);
    }
    #[test]
    fn full_text_filters_preserve_native_tsquery_parameters() {
        let search: Expression = text_search(&[Column::from("name")]).into();

        for query in [
            "John & Smith",
            "John | Smith",
            "John & !Smith",
            "!Smith",
            "John:*",
            "John <-> Smith",
            "John <2> Smith",
            "(John | April) & !Smith",
            "'John':A",
        ] {
            let (_, params) =
                KingbaseMysql::build(Select::from_table("User").so_that(search.clone().matches(query))).unwrap();
            assert_eq!(params, vec![Value::text(query)]);
        }
    }
    #[test]
    fn full_text_query_syntax_is_validated_by_the_database() {
        let search: Expression = text_search(&[Column::from("name")]).into();
        for query in ["John Smith", "+John +Smith", "(John", ""] {
            let (_, params) =
                KingbaseMysql::build(Select::from_table("User").so_that(search.clone().matches(query))).unwrap();
            assert_eq!(params, vec![Value::text(query)]);
        }
    }

    #[test]
    fn full_text_cursor_subquery_preserves_scores_and_parameters() {
        let relevance: Expression = text_search_relevance(&[Column::from("name")], "John").into();
        let cursor = Select::from_table("User")
            .value(relevance.clone())
            .so_that(Column::from("id").equals(7));
        let query = Select::from_table("User")
            .column("id")
            .so_that(relevance.clone().less_than_or_equals(cursor))
            .order_by((relevance, Some(Order::Desc)));
        let (sql, params) = KingbaseMysql::build(query).unwrap();
        let score = "ts_rank(to_tsvector('simple', COALESCE(`name`, '')), to_tsquery('simple', ?))";
        assert_eq!(
            sql,
            format!("SELECT `id` FROM `User` WHERE {score} <= (SELECT {score} FROM `User` WHERE `id` = ?) ORDER BY {score} DESC")
        );
        assert_eq!(
            params,
            vec![
                Value::text("John"),
                Value::text("John"),
                Value::int32(7),
                Value::text("John")
            ]
        );
    }

    #[test]
    fn full_text_rewrite_keeps_nested_query_roles_separate() {
        let source = "MATCH(`name`)AGAINST (? IN BOOLEAN MODE)";
        let score = "ts_rank(to_tsvector('simple', COALESCE(`name`, '')), to_tsquery('simple', ?))";
        let filter = "to_tsvector('simple', COALESCE(`name`, '')) @@ to_tsquery('simple', ?)";
        for query in [
            "SELECT `id` FROM `User` WHERE SCORE <= (SELECT SCORE FROM `User` WHERE `id` = 1) ORDER BY SCORE DESC",
            "SELECT (SELECT SCORE FROM `User` WHERE FILTER) FROM `User` WHERE FILTER ORDER BY SCORE DESC",
            "SELECT `id` FROM `User` WHERE EXISTS (SELECT `id` FROM `User` ORDER BY SCORE) AND FILTER",
            "SELECT `id` FROM `User` ORDER BY (SELECT SCORE FROM `User` WHERE FILTER), SCORE DESC",
            "SELECT `id` FROM (SELECT `id` FROM `User` WHERE FILTER) AS `sub` WHERE FILTER ORDER BY SCORE DESC",
            "SELECT ` WHERE `, ' FROM ', (SELECT SCORE FROM `User` /* WHERE */) FROM `User` WHERE FILTER ORDER BY SCORE",
            "SELECT `id` FROM `User` WHERE 0 < SCORE AND FILTER",
        ] {
            let sql = query.replace("SCORE", source).replace("FILTER", source);
            let params = vec![Value::text("John"); super::parameter_positions(&sql).len()];
            let actual = super::rewrite_full_text_search(sql, &params).unwrap();
            let expected = query.replace("SCORE", score).replace("FILTER", filter);
            assert_eq!(actual, expected, "{query}");
        }
    }

    #[test]
    fn full_text_relevance_uses_kingbase_syntax() {
        let relevance: Expression = text_search_relevance(&[Column::from("name")], "John & Smith").into();
        let (sql, params) = KingbaseMysql::build(Select::from_table("User").value(relevance)).unwrap();

        assert_eq!(
            "SELECT ts_rank(to_tsvector('simple', COALESCE(`name`, '')), to_tsquery('simple', ?)) FROM `User`",
            sql
        );
        assert_eq!(params, vec![Value::text("John & Smith")]);
    }
}
