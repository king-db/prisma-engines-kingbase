//! SQL visitor for KingbaseES running in Oracle-compatible mode.
//!
//! Kingbase Oracle mode uses the PostgreSQL wire protocol, but its SQL dialect
//! and default scalar types are Oracle-oriented. Keep the renderer independent
//! from [`super::Postgres`]: a wire-protocol match must not silently select
//! PostgreSQL syntax for Oracle-mode schemas.

use crate::{
    ast::*,
    error::{Error, ErrorKind},
    visitor::{self, Visitor},
};
use std::{
    borrow::Cow,
    fmt::{self, Write},
};

/// A visitor to generate SQL accepted by KingbaseES Oracle-compatible mode.
pub struct KingbaseOracle<'a> {
    query: String,
    parameters: Vec<Value<'a>>,
}

impl<'a> KingbaseOracle<'a> {
    fn as_column<'b, 'c>(expression: &'b Expression<'c>) -> Option<&'b Column<'c>> {
        match expression.kind() {
            ExpressionKind::Column(column) => Some(column),
            _ => None,
        }
    }

    fn unsupported(feature: &'static str) -> Error {
        Error::builder(ErrorKind::QueryInvalidInput(format!(
            "Kingbase Oracle does not support {feature} queries."
        )))
        .build()
    }

    fn write_quoted_string(&mut self, value: &str) -> visitor::Result {
        self.write("'")?;
        self.write(value.replace('\'', "''"))?;
        self.write("'")
    }

    fn visit_returning(&mut self, returning: Option<Vec<Column<'a>>>) -> visitor::Result {
        if let Some(returning) = returning.filter(|returning| !returning.is_empty()) {
            self.write(" RETURNING ")?;
            self.visit_columns(returning.into_iter().map(Into::into).collect())?;
        }

        Ok(())
    }

    fn visit_insert_values(&mut self, columns: Vec<Column<'a>>, values: Expression<'a>) -> visitor::Result {
        match values {
            Expression {
                kind: ExpressionKind::Row(row),
                ..
            } => {
                if row.values.is_empty() {
                    self.write(" DEFAULT VALUES")?;
                } else {
                    self.visit_insert_columns(columns)?;
                    self.write(" VALUES ")?;
                    self.visit_row(row)?;
                }
            }
            Expression {
                kind: ExpressionKind::Values(values),
                ..
            } => {
                self.visit_insert_columns(columns)?;
                self.write(" VALUES ")?;

                let values_len = values.len();
                for (index, row) in values.into_iter().enumerate() {
                    self.visit_row(row)?;

                    if index < values_len - 1 {
                        self.write(", ")?;
                    }
                }
            }
            expression => self.surround_with("(", ")", |visitor| visitor.visit_expression(expression))?,
        }

        Ok(())
    }

    fn visit_insert_columns(&mut self, columns: Vec<Column<'a>>) -> visitor::Result {
        self.write(" (")?;
        let len = columns.len();

        for (index, column) in columns.into_iter().enumerate() {
            self.visit_column(column.into_bare())?;

            if index < len - 1 {
                self.write(",")?;
            }
        }

        self.write(")")
    }

    /// KES JSON operators and array-path functions require JSONB.
    fn visit_json_as_jsonb(&mut self, expression: Expression<'a>) -> visitor::Result {
        self.write("CAST(")?;
        self.visit_expression(expression)?;
        self.write(" AS JSONB)")
    }

    fn visit_json_type(&mut self, expression: Expression<'a>) -> visitor::Result {
        self.write("JSON_VALUE(")?;
        self.visit_expression(expression)?;
        self.write(", '$.type()')")
    }

    fn visit_json_aware_comparison(
        &mut self,
        left: Expression<'a>,
        operator: &str,
        right: Expression<'a>,
    ) -> visitor::Result {
        let is_json = |expression: &Expression<'_>| {
            expression.is_json_value()
                || Self::as_column(expression)
                    .and_then(|column| column.native_type.as_deref())
                    .is_some_and(|native_type| matches!(native_type, "JSON" | "JSONB"))
        };

        if is_json(&left) || is_json(&right) {
            self.visit_json_as_jsonb(left)?;
            self.write(operator)?;
            self.visit_json_as_jsonb(right)
        } else {
            self.visit_expression(left)?;
            self.write(operator)?;
            self.visit_expression(right)
        }
    }

    /// JSON string filters without a path still need an unquoted scalar.
    fn visit_string_match_operand(&mut self, expression: Expression<'a>) -> visitor::Result {
        let is_json = expression.is_json_value()
            || Self::as_column(&expression)
                .and_then(|column| column.native_type.as_deref())
                .is_some_and(|native_type| matches!(native_type, "JSON" | "JSONB"));
        if is_json {
            self.write("JSON_VALUE(")?;
            self.visit_expression(expression)?;
            self.write(", '$' RETURNING CLOB)")
        } else if let ExpressionKind::Function(function) = expression.kind() {
            match &function.typ_ {
                FunctionType::Lower(lower) => {
                    self.write("LOWER(")?;
                    self.visit_string_match_operand(*lower.expression.clone())?;
                    self.write(")")
                }
                _ => self.visit_expression(expression),
            }
        } else {
            self.visit_expression(expression)
        }
    }
}

impl<'a> Visitor<'a> for KingbaseOracle<'a> {
    const C_BACKTICK_OPEN: &'static str = "\"";
    const C_BACKTICK_CLOSE: &'static str = "\"";
    const C_WILDCARD: &'static str = "%";

    fn build<Q: Into<Query<'a>>>(query: Q) -> crate::Result<(String, Vec<Value<'a>>)> {
        let mut visitor = Self {
            query: String::with_capacity(4096),
            parameters: Vec::with_capacity(128),
        };
        visitor.visit_query(query.into())?;
        Ok((visitor.query, visitor.parameters))
    }

    fn write<D: fmt::Display>(&mut self, value: D) -> visitor::Result {
        write!(&mut self.query, "{value}")?;
        Ok(())
    }

    fn surround_with_backticks(&mut self, part: &str) -> visitor::Result {
        self.write("\"")?;
        self.write(part.replace('"', "\"\""))?;
        self.write("\"")
    }

    fn add_parameter(&mut self, value: Value<'a>) {
        self.parameters.push(value);
    }

    fn parameter_substitution(&mut self) -> visitor::Result {
        self.write("$")?;
        self.write(self.parameters.len())
    }

    fn visit_parameterized_enum_array(
        &mut self,
        _variants: Vec<EnumVariant<'a>>,
        _name: Option<EnumName<'a>>,
    ) -> visitor::Result {
        Err(Self::unsupported("array bind parameter"))
    }

    fn visit_limit_and_offset(&mut self, limit: Option<Value<'a>>, offset: Option<Value<'a>>) -> visitor::Result {
        // The v5 query builder supplies OFFSET 0 even when pagination was not
        // requested. It is a no-op and must not consume a bind parameter.
        let offset =
            offset.filter(|value| !matches!(&value.typed, ValueType::Int32(Some(0)) | ValueType::Int64(Some(0))));

        match (limit, offset) {
            (Some(limit), Some(offset)) => {
                self.write(" OFFSET ")?;
                self.visit_parameterized(offset)?;
                self.write(" ROWS FETCH NEXT ")?;
                self.visit_parameterized(limit)?;
                self.write(" ROWS ONLY")
            }
            (None, Some(offset)) => {
                self.write(" OFFSET ")?;
                self.visit_parameterized(offset)?;
                self.write(" ROWS")
            }
            (Some(limit), None) => {
                self.write(" FETCH FIRST ")?;
                self.visit_parameterized(limit)?;
                self.write(" ROWS ONLY")
            }
            (None, None) => Ok(()),
        }
    }

    fn visit_ordering(&mut self, ordering: Ordering<'a>) -> visitor::Result {
        let len = ordering.0.len();

        for (index, (value, ordering)) in ordering.0.into_iter().enumerate() {
            let direction = ordering.map(|direction| match direction {
                Order::Asc => " ASC",
                Order::Desc => " DESC",
                Order::AscNullsFirst => " ASC NULLS FIRST",
                Order::AscNullsLast => " ASC NULLS LAST",
                Order::DescNullsFirst => " DESC NULLS FIRST",
                Order::DescNullsLast => " DESC NULLS LAST",
            });

            self.visit_expression(value)?;
            self.write(direction.unwrap_or(""))?;

            if index < len - 1 {
                self.write(", ")?;
            }
        }

        Ok(())
    }

    fn visit_concat(&mut self, concat: Concat<'a>) -> visitor::Result {
        let len = concat.exprs.len();

        self.surround_with("(", ")", |visitor| {
            for (index, expression) in concat.exprs.into_iter().enumerate() {
                visitor.visit_expression(expression)?;

                if index < len - 1 {
                    visitor.write(" || ")?;
                }
            }

            Ok(())
        })
    }

    fn visit_like(&mut self, left: Expression<'a>, right: Expression<'a>) -> visitor::Result {
        self.visit_string_match_operand(left)?;
        self.write(" LIKE ")?;
        self.visit_expression(right)
    }

    fn visit_not_like(&mut self, left: Expression<'a>, right: Expression<'a>) -> visitor::Result {
        self.visit_string_match_operand(left)?;
        self.write(" NOT LIKE ")?;
        self.visit_expression(right)
    }

    fn visit_equals(&mut self, left: Expression<'a>, right: Expression<'a>) -> visitor::Result {
        self.visit_json_aware_comparison(left, " = ", right)
    }

    fn visit_not_equals(&mut self, left: Expression<'a>, right: Expression<'a>) -> visitor::Result {
        self.visit_json_aware_comparison(left, " != ", right)
    }

    fn visit_insert(&mut self, insert: Insert<'a>) -> visitor::Result {
        self.write("INSERT ")?;

        if let Some(table) = insert.table {
            self.write("INTO ")?;
            self.visit_table(table, true)?;
        }

        self.visit_insert_values(insert.columns, insert.values)?;

        match insert.on_conflict {
            Some(OnConflict::DoNothing) => self.write(" ON CONFLICT DO NOTHING")?,
            Some(OnConflict::Update(update, constraints)) => {
                if constraints.is_empty() {
                    return Err(Error::builder(ErrorKind::conversion(
                        "An Oracle upsert needs at least one conflict constraint.",
                    ))
                    .build());
                }
                self.write(" ON CONFLICT")?;
                self.columns_to_bracket_list(constraints)?;
                if update.columns.is_empty() {
                    self.write(" DO NOTHING")?;
                } else {
                    self.write(" DO ")?;
                    self.visit_upsert(update)?;
                }
            }
            None => (),
        }

        self.visit_returning(insert.returning)?;

        if let Some(comment) = insert.comment {
            self.write(" ")?;
            self.visit_comment(comment)?;
        }

        Ok(())
    }

    fn visit_merge(&mut self, merge: Merge<'a>) -> visitor::Result {
        if merge.returning.is_some() {
            return Err(Self::unsupported("MERGE upsert with RETURNING"));
        }

        self.write("MERGE INTO ")?;
        self.visit_table(merge.table, true)?;
        self.write(" USING ")?;
        self.surround_with("(", ")", |visitor| visitor.visit_query(merge.using.base_query))?;
        self.write(" ")?;
        self.visit_table(merge.using.as_table, false)?;
        self.write(" ")?;
        self.visit_row(Row::from(merge.using.columns))?;
        self.write(" ON (")?;
        self.visit_conditions(merge.using.on_conditions)?;
        self.write(")")?;

        if let Some(query) = merge.when_not_matched {
            self.write(" WHEN NOT MATCHED THEN ")?;
            self.visit_query(query)?;
        }

        Ok(())
    }

    fn visit_delete(&mut self, delete: Delete<'a>) -> visitor::Result {
        self.write("DELETE FROM ")?;
        self.visit_table(delete.table, true)?;

        if let Some(conditions) = delete.conditions {
            self.write(" WHERE ")?;
            self.visit_conditions(conditions)?;
        }

        self.visit_returning(delete.returning)?;

        if let Some(comment) = delete.comment {
            self.write(" ")?;
            self.visit_comment(comment)?;
        }

        Ok(())
    }

    fn visit_aggregate_to_string(&mut self, value: Expression<'a>) -> visitor::Result {
        // The AST does not specify ordering, so omit WITHIN GROUP and ORDER BY.
        self.write("LISTAGG")?;
        self.surround_with("(", ", ',')", |visitor| visitor.visit_expression(value))
    }

    fn visit_raw_value(&mut self, value: Value<'a>) -> visitor::Result {
        let result = match &value.typed {
            ValueType::Int32(value) => value.map(|value| self.write(value)),
            ValueType::Int64(value) => value.map(|value| self.write(value)),
            ValueType::Numeric(value) => value.as_ref().map(|value| self.write(value)),
            ValueType::Float(value) => value.map(|value| match value {
                value if value.is_nan() => self.write("'NaN'"),
                value if value == f32::INFINITY => self.write("'Infinity'"),
                value if value == f32::NEG_INFINITY => self.write("'-Infinity'"),
                value => self.write(format!("{value:?}")),
            }),
            ValueType::Double(value) => value.map(|value| match value {
                value if value.is_nan() => self.write("'NaN'"),
                value if value == f64::INFINITY => self.write("'Infinity'"),
                value if value == f64::NEG_INFINITY => self.write("'-Infinity'"),
                value => self.write(format!("{value:?}")),
            }),
            ValueType::Boolean(value) => value.map(|value| self.write(if value { "1" } else { "0" })),
            ValueType::Text(value) => value.as_deref().map(|value| self.write_quoted_string(value)),
            ValueType::Enum(value, _) => value.as_deref().map(|value| self.write_quoted_string(value)),
            ValueType::Char(value) => value.map(|value| self.write_quoted_string(&value.to_string())),
            ValueType::Bytes(value) => value
                .as_deref()
                .map(|value| self.write(format!("decoding('{}', 'hex')", hex::encode(value)))),
            ValueType::Json(value) => value.as_ref().map(|value| {
                let json = serde_json::to_string(value)?;
                self.write_quoted_string(&json)
            }),
            ValueType::Xml(value) => value.as_deref().map(|value| self.write_quoted_string(value)),
            ValueType::Uuid(value) => value.map(|value| self.write_quoted_string(&value.hyphenated().to_string())),
            ValueType::DateTime(value) => value.map(|value| {
                self.write(format!(
                    "TIMESTAMP '{}'",
                    value.naive_utc().format("%Y-%m-%d %H:%M:%S%.f")
                ))
            }),
            ValueType::Date(value) => value.map(|value| self.write(format!("DATE '{value}'"))),
            ValueType::Time(value) => value.map(|value| self.write_quoted_string(&value.to_string())),
            ValueType::Array(_) | ValueType::EnumArray(_, _) => return Err(Self::unsupported("array literal")),
        };

        result.unwrap_or_else(|| self.write("NULL"))
    }

    fn visit_json_extract(&mut self, json_extract: JsonExtract<'a>) -> visitor::Result {
        match json_extract.path {
            JsonPath::Array(path) => {
                // KES interprets each text segment against the actual JSON value:
                // "0" selects an object key or an array index as appropriate.
                self.write(if json_extract.extract_as_string {
                    "jsonb_extract_path_text("
                } else {
                    "jsonb_extract_path("
                })?;
                self.visit_json_as_jsonb(*json_extract.column)?;
                self.write(", VARIADIC CAST(")?;
                // Bind the complete array input as text. Binding individual empty
                // segments would turn them into NULL in Oracle mode. Quoting every
                // element also preserves literal NULL, delimiters and backslashes.
                let mut array_input = String::from("{");
                for (index, segment) in path.into_iter().enumerate() {
                    if index > 0 {
                        array_input.push(',');
                    }
                    array_input.push('"');
                    for character in segment.chars() {
                        if matches!(character, '\\' | '"') {
                            array_input.push('\\');
                        }
                        array_input.push(character);
                    }
                    array_input.push('"');
                }
                array_input.push('}');
                self.visit_parameterized(Value::text(array_input))?;
                self.write(" AS text[]))")
            }
            JsonPath::String(path) => {
                self.write(if json_extract.extract_as_string {
                    "JSON_VALUE("
                } else {
                    "JSON_QUERY("
                })?;
                self.visit_expression(*json_extract.column)?;
                self.write(", ")?;
                self.visit_parameterized(Value::text(path))?;
                self.write(if json_extract.extract_as_string {
                    ")"
                } else {
                    " RETURNING JSON)"
                })
            }
        }
    }

    fn visit_json_extract_last_array_item(&mut self, extract: JsonExtractLastArrayElem<'a>) -> visitor::Result {
        self.write("JSON_QUERY(")?;
        self.visit_expression(*extract.expr)?;
        self.write(", '$[last]' RETURNING JSON)")
    }

    fn visit_json_extract_first_array_item(&mut self, extract: JsonExtractFirstArrayElem<'a>) -> visitor::Result {
        self.write("JSON_QUERY(")?;
        self.visit_expression(*extract.expr)?;
        self.write(", '$[0]' RETURNING JSON)")
    }

    fn visit_json_array_contains(&mut self, left: Expression<'a>, right: Expression<'a>, not: bool) -> visitor::Result {
        if not {
            self.write("(NOT ")?;
        }

        self.visit_json_as_jsonb(left)?;
        self.write(" @> ")?;
        self.visit_json_as_jsonb(right)?;

        if not {
            self.write(")")?;
        }

        Ok(())
    }

    fn visit_json_type_equals(&mut self, left: Expression<'a>, right: JsonType<'a>, not: bool) -> visitor::Result {
        self.visit_json_type(left)?;
        self.write(if not { " != " } else { " = " })?;

        match right {
            JsonType::Array => self.write("'array'"),
            JsonType::Boolean => self.write("'boolean'"),
            JsonType::Number => self.write("'number'"),
            JsonType::Object => self.write("'object'"),
            JsonType::String => self.write("'string'"),
            JsonType::Null => self.write("'null'"),
            JsonType::ColumnRef(column) => self.visit_json_type((*column).into()),
        }
    }

    fn visit_json_unquote(&mut self, json_unquote: JsonUnquote<'a>) -> visitor::Result {
        // `JSON_VALUE` only returns JSON scalars. `#>> ARRAY[]::text[]` returns the
        // textual representation for objects and arrays as well, while unquoting a
        // JSON string, which is the semantics expected by `JsonUnquote`.
        self.write("(")?;
        self.visit_json_as_jsonb(*json_unquote.expr)?;
        self.write("#>>ARRAY[]::text[])")
    }

    fn visit_json_array_agg(&mut self, array_agg: JsonArrayAgg<'a>) -> visitor::Result {
        self.write("JSON_ARRAYAGG(")?;
        self.visit_expression(*array_agg.expr)?;
        self.write(" RETURNING JSON)")
    }

    fn visit_json_build_object(&mut self, build_obj: JsonBuildObject<'a>) -> visitor::Result {
        self.write("JSON_OBJECT")?;
        self.surround_with("(", " RETURNING JSON)", |visitor| {
            let len = build_obj.exprs.len();

            for (index, (name, expression)) in build_obj.exprs.into_iter().enumerate() {
                visitor.visit_raw_value(Value::text(name))?;
                visitor.write(" VALUE ")?;
                // v5 decodes integer JSON numbers directly in Rust. Only decimals
                // need text to avoid a floating-point round trip. Encode JSON as
                // text too, so SQL NULL and JSON null remain distinguishable.
                let column = Self::as_column(&expression);
                let is_json = column
                    .and_then(|column| column.native_type.as_deref())
                    .is_some_and(|native_type| matches!(native_type, "JSON" | "JSONB"));
                let exact_decimal =
                    column.is_some_and(|column| matches!(column.type_family, Some(TypeFamily::Decimal(_))));
                if is_json {
                    visitor.write("CAST(")?;
                    visitor.visit_expression(expression)?;
                    visitor.write(" AS CLOB)")?;
                } else if exact_decimal {
                    visitor.write("TO_CLOB(")?;
                    visitor.visit_expression(expression)?;
                    visitor.write(")")?;
                } else {
                    visitor.visit_expression(expression)?;
                }

                if index < len - 1 {
                    visitor.write(", ")?;
                }
            }

            Ok(())
        })
    }

    fn visit_text_search(&mut self, text_search: TextSearch<'a>) -> visitor::Result {
        let len = text_search.exprs.len();
        self.surround_with("to_tsvector(concat_ws(' ', ", "))", |visitor| {
            for (index, expression) in text_search.exprs.into_iter().enumerate() {
                visitor.visit_expression(expression)?;

                if index < len - 1 {
                    visitor.write(",")?;
                }
            }

            Ok(())
        })
    }

    fn visit_matches(&mut self, left: Expression<'a>, right: Cow<'a, str>, not: bool) -> visitor::Result {
        if not {
            self.write("(NOT ")?;
        }

        self.visit_expression(left)?;
        self.write(" @@ ")?;
        self.surround_with("to_tsquery(", ")", |visitor| {
            visitor.visit_parameterized(Value::text(right))
        })?;

        if not {
            self.write(")")?;
        }

        Ok(())
    }

    fn visit_text_search_relevance(&mut self, relevance: TextSearchRelevance<'a>) -> visitor::Result {
        let len = relevance.exprs.len();
        let exprs = relevance.exprs;
        let query = relevance.query;

        self.write("ts_rank(")?;
        self.surround_with("to_tsvector(concat_ws(' ', ", "))", |visitor| {
            for (index, expression) in exprs.into_iter().enumerate() {
                visitor.visit_expression(expression)?;

                if index < len - 1 {
                    visitor.write(",")?;
                }
            }

            Ok(())
        })?;
        self.write(", ")?;
        self.surround_with("to_tsquery(", ")", |visitor| {
            visitor.visit_parameterized(Value::text(query))
        })?;
        self.write(")")
    }
}

#[cfg(test)]
mod tests {
    use super::KingbaseOracle;
    use crate::{ast::*, visitor::Visitor};

    #[test]
    fn relation_json_encodes_json_columns_as_text_without_changing_other_columns() {
        let query = Select::default().value(json_build_object(vec![
            (
                "json".into(),
                Column::from("payload").native_column_type(Some("JSON")).into(),
            ),
            (
                "text".into(),
                Column::from("name").native_column_type(Some("VARCHAR2")).into(),
            ),
        ]));
        let (sql, params) = KingbaseOracle::build(query).unwrap();
        assert_eq!(
            "SELECT JSON_OBJECT('json' VALUE CAST(\"payload\" AS CLOB), 'text' VALUE \"name\" RETURNING JSON)",
            sql
        );
        assert!(params.is_empty());
    }

    #[test]
    fn string_matches_extract_json_roots_and_preserve_bind_parameters() {
        for native_type in ["JSON", "JSONB"] {
            for negated in [false, true] {
                let column = Column::from("payload").native_column_type(Some(native_type));
                let condition = if negated {
                    column.not_like("%q'\"\\%")
                } else {
                    column.like("%q'\"\\%")
                };
                let (sql, params) = KingbaseOracle::build(Select::from_table("documents").so_that(condition)).unwrap();
                let operator = if negated { "NOT LIKE" } else { "LIKE" };
                assert_eq!(format!("SELECT \"documents\".* FROM \"documents\" WHERE JSON_VALUE(\"payload\", '$' RETURNING CLOB) {operator} $1"), sql);
                assert_eq!(vec![Value::text("%q'\"\\%")], params);
            }
        }
    }

    #[test]
    fn case_insensitive_json_matches_unquote_before_lowering() {
        for negated in [false, true] {
            let expression: Expression<'_> = lower(Column::from("payload").native_column_type(Some("JSON"))).into();
            let pattern = lower(Value::text("%FoO%"));
            let condition = if negated {
                expression.not_like(pattern)
            } else {
                expression.like(pattern)
            };
            let (sql, params) = KingbaseOracle::build(Select::from_table("documents").so_that(condition)).unwrap();
            let operator = if negated { "NOT LIKE" } else { "LIKE" };
            assert_eq!(format!("SELECT \"documents\".* FROM \"documents\" WHERE LOWER(JSON_VALUE(\"payload\", '$' RETURNING CLOB)) {operator} LOWER($1)"), sql);
            assert_eq!(vec![Value::text("%FoO%")], params);
        }
    }

    #[test]
    fn string_matches_preserve_text_columns_and_extracted_json_paths() {
        let text = Column::from("name").native_column_type(Some("VARCHAR2"));
        let (sql, params) = KingbaseOracle::build(Select::from_table("documents").so_that(text.like("%foo%"))).unwrap();
        assert_eq!("SELECT \"documents\".* FROM \"documents\" WHERE \"name\" LIKE $1", sql);
        assert_eq!(vec![Value::text("%foo%")], params);

        let text = Column::from("name").native_column_type(Some("VARCHAR2"));
        let (sql, params) = KingbaseOracle::build(
            Select::from_table("documents").so_that(Expression::from(lower(text)).like(lower(Value::text("%foo%")))),
        )
        .unwrap();
        assert_eq!(
            "SELECT \"documents\".* FROM \"documents\" WHERE LOWER(\"name\") LIKE LOWER($1)",
            sql
        );
        assert_eq!(vec![Value::text("%foo%")], params);

        let path: Expression<'_> = json_extract(
            Column::from("payload").native_column_type(Some("JSON")),
            JsonPath::array(["name"]),
            true,
        )
        .into();
        let (sql, params) = KingbaseOracle::build(Select::from_table("documents").so_that(path.like("%foo%"))).unwrap();
        assert_eq!("SELECT \"documents\".* FROM \"documents\" WHERE jsonb_extract_path_text(CAST(\"payload\" AS JSONB), VARIADIC CAST($1 AS text[])) LIKE $2", sql);
        assert_eq!(vec![Value::text(r#"{"name"}"#), Value::text("%foo%")], params);
    }

    #[test]
    fn renders_oracle_insert_returning_and_default_values() {
        let insert = Insert::single_into("users").value("name", "金仓");
        let (sql, params) = KingbaseOracle::build(Insert::from(insert).returning(vec!["id"])).unwrap();

        assert_eq!("INSERT INTO \"users\" (\"name\") VALUES ($1) RETURNING \"id\"", sql);
        assert_eq!(vec![Value::text("金仓")], params);

        let (sql, params) = KingbaseOracle::build(Insert::single_into("users")).unwrap();
        assert_eq!("INSERT INTO \"users\" DEFAULT VALUES", sql);
        assert!(params.is_empty());
    }

    #[test]
    fn renders_oracle_offset_fetch_pagination() {
        let query = Select::from_table("users")
            .column("id")
            .order_by("id")
            .limit(10)
            .offset(2);
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT \"id\" FROM \"users\" ORDER BY \"id\" OFFSET $1 ROWS FETCH NEXT $2 ROWS ONLY",
            sql
        );
        assert_eq!(vec![Value::int64(2), Value::int64(10)], params);
    }

    #[test]
    fn omits_zero_offset_without_changing_filter_parameters() {
        for offset in [None, Some(0)] {
            let mut query = Select::from_table("users").column("id").so_that("id".equals(7));
            if let Some(offset) = offset {
                query = query.offset(offset);
            }
            let (sql, params) = KingbaseOracle::build(query).unwrap();

            assert_eq!("SELECT \"id\" FROM \"users\" WHERE \"id\" = $1", sql);
            assert_eq!(vec![Value::int32(7)], params);
        }
    }

    #[test]
    fn preserves_fetch_when_zero_offset_is_omitted() {
        for limit in [0, 10] {
            let query = Select::from_table("users")
                .column("id")
                .so_that("id".equals(7))
                .order_by("id")
                .limit(limit)
                .offset(0);
            let (sql, params) = KingbaseOracle::build(query).unwrap();

            assert_eq!(
                "SELECT \"id\" FROM \"users\" WHERE \"id\" = $1 ORDER BY \"id\" FETCH FIRST $2 ROWS ONLY",
                sql
            );
            assert_eq!(vec![Value::int32(7), Value::int64(limit as i64)], params);
        }
    }

    #[test]
    fn preserves_offset_only_pagination_and_parameter_order() {
        let query = Select::from_table("users")
            .column("id")
            .so_that("id".equals(7))
            .order_by("id")
            .offset(2);
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT \"id\" FROM \"users\" WHERE \"id\" = $1 ORDER BY \"id\" OFFSET $2 ROWS",
            sql
        );
        assert_eq!(vec![Value::int32(7), Value::int64(2)], params);
    }

    #[test]
    fn renders_multi_expression_concat_with_oracle_operator() {
        let query = Select::default().value(
            concat::<'_, Expression<'_>>(vec![
                Column::from("first_name").into(),
                " ".into(),
                Column::from("last_name").into(),
            ])
            .alias("full_name"),
        );
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!("SELECT (\"first_name\" || $1 || \"last_name\") AS \"full_name\"", sql);
        assert_eq!(vec![Value::text(" ")], params);
    }

    #[test]
    fn issue_46_renders_oracle_native_upserts() {
        let insert: Insert<'_> = Insert::single_into("users")
            .value("id", 1)
            .value("name", "created")
            .into();
        let (sql, params) = KingbaseOracle::build(insert.on_conflict(OnConflict::DoNothing)).unwrap();
        assert_eq!(
            sql,
            r#"INSERT INTO "users" ("id","name") VALUES ($1,$2) ON CONFLICT DO NOTHING"#
        );
        assert_eq!(params, vec![Value::int32(1), Value::text("created")]);

        let update = Update::table("users")
            .set("name", "updated")
            .so_that(("users", "id").equals(1));
        let insert: Insert<'_> = Insert::single_into("users")
            .value("id", 1)
            .value("name", "created")
            .into();
        let (sql, params) = KingbaseOracle::build(
            insert
                .on_conflict(OnConflict::Update(update, vec!["id".into()]))
                .returning(["id", "name"]),
        )
        .unwrap();
        assert_eq!(
            sql,
            r#"INSERT INTO "users" ("id","name") VALUES ($1,$2) ON CONFLICT ("id") DO UPDATE SET "name" = $3 WHERE "users"."id" = $4 RETURNING "id", "name""#
        );
        assert_eq!(
            params,
            vec![
                Value::int32(1),
                Value::text("created"),
                Value::text("updated"),
                Value::int32(1)
            ]
        );
    }

    #[test]
    fn issue_32_empty_native_upserts_do_nothing_and_support_returning() {
        for table in ["users", "source", "_prisma_source"] {
            let insert: Insert<'_> = Insert::single_into(table).value("id", 1).value("name", "kept").into();
            let (sql, params) = KingbaseOracle::build(
                insert
                    .on_conflict(OnConflict::Update(Update::table(table), vec!["id".into()]))
                    .returning(["id"]),
            )
            .unwrap();
            assert_eq!(
                sql,
                format!(
                    r#"INSERT INTO "{table}" ("id","name") VALUES ($1,$2) ON CONFLICT ("id") DO NOTHING RETURNING "id""#
                )
            );
            assert_eq!(params, vec![Value::int32(1), Value::text("kept")]);
        }
    }

    #[test]
    fn refuses_sql_array_literals() {
        let query = Select::default().value(Value::array(vec![Value::int32(1)]).raw());
        let error = KingbaseOracle::build(query).unwrap_err();

        assert!(error.to_string().contains("array literal"));
    }

    #[test]
    fn refuses_sql_array_bind_parameters() {
        let values = Value::enum_array_with_name(
            vec![EnumVariant::new("A"), EnumVariant::new("B")],
            EnumName::new("Alphabet", Option::<String>::None),
        );
        let error = KingbaseOracle::build(Select::default().value(values)).unwrap_err();

        assert!(error.to_string().contains("array bind parameter"));
    }

    #[test]
    fn renders_delete_returning() {
        let query = Delete::from_table("users")
            .so_that("id".equals(1))
            .returning(vec!["id"]);
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!("DELETE FROM \"users\" WHERE \"id\" = $1 RETURNING \"id\"", sql);
        assert_eq!(vec![Value::int32(1)], params);
    }

    #[test]
    fn renders_special_float_literals_as_kingbase_constants() {
        let query = Select::default()
            .value(Value::float(f32::NAN).raw())
            .value(Value::double(f64::INFINITY).raw())
            .value(Value::double(f64::NEG_INFINITY).raw());
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!("SELECT 'NaN', 'Infinity', '-Infinity'", sql);
        assert!(params.is_empty());
    }

    #[test]
    fn renders_raw_bytes_with_the_kingbase_hex_decoder() {
        let (sql, params) =
            KingbaseOracle::build(Select::default().value(Value::bytes(vec![0xab, 0xcd]).raw())).unwrap();

        assert_eq!("SELECT decoding('abcd', 'hex')", sql);
        assert!(params.is_empty());
    }

    #[test]
    fn renders_oracle_json_functions_with_jsonb_inputs() {
        let extract: Expression<'_> =
            json_extract(Column::from("payload"), JsonPath::array(["items", "0"]), false).into();
        let query = Select::from_table("documents")
            .value(extract)
            .so_that("payload".json_array_contains(serde_json::json!([1, 2])));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT jsonb_extract_path(CAST(\"payload\" AS JSONB), VARIADIC CAST($1 AS text[])) FROM \"documents\" WHERE CAST(\"payload\" AS JSONB) @> CAST($2 AS JSONB)",
            sql
        );
        assert_eq!(
            vec![Value::text(r#"{"items","0"}"#), Value::json(serde_json::json!([1, 2]))],
            params
        );

        let query =
            Select::from_table("documents").so_that(Column::from("payload").equals(serde_json::json!({ "id": 1 })));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT \"documents\".* FROM \"documents\" WHERE CAST(\"payload\" AS JSONB) = CAST($1 AS JSONB)",
            sql
        );
        assert_eq!(vec![Value::json(serde_json::json!({ "id": 1 }))], params);

        let left = Column::from("left_payload").native_column_type(Some("JSON"));
        let right = Column::from("right_payload").native_column_type(Some("JSON"));
        let query = Select::from_table("documents").so_that(left.equals(right));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT \"documents\".* FROM \"documents\" WHERE CAST(\"left_payload\" AS JSONB) = CAST(\"right_payload\" AS JSONB)",
            sql
        );
        assert!(params.is_empty());

        let query = Select::from_table("documents").value(json_unquote(Column::from("payload")));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT (CAST(\"payload\" AS JSONB)#>>ARRAY[]::text[]) FROM \"documents\"",
            sql
        );
        assert!(params.is_empty());

        let query = Select::from_table("documents")
            .value(json_array_agg(Column::from("payload")))
            .value(json_build_object(vec![(
                "payload".into(),
                Column::from("payload").into(),
            )]))
            .so_that("payload".json_type_equals(JsonType::Array));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT JSON_ARRAYAGG(\"payload\" RETURNING JSON), JSON_OBJECT('payload' VALUE \"payload\" RETURNING JSON) FROM \"documents\" WHERE JSON_VALUE(\"payload\", '$.type()') = 'array'",
            sql
        );
        assert!(params.is_empty());
    }

    #[test]
    fn preserves_exact_numeric_columns_in_relation_json() {
        let query = Select::default().value(json_build_object(vec![
            ("integer".into(), Column::from("id").type_family(TypeFamily::Int).into()),
            (
                "decimal".into(),
                Column::from("amount").type_family(TypeFamily::Decimal(None)).into(),
            ),
            (
                "float".into(),
                Column::from("measure").type_family(TypeFamily::Double).into(),
            ),
            (
                "text".into(),
                Column::from("name").type_family(TypeFamily::Text(None)).into(),
            ),
        ]));
        let (sql, params) = KingbaseOracle::build(query).unwrap();
        assert_eq!(
            "SELECT JSON_OBJECT('integer' VALUE \"id\", 'decimal' VALUE TO_CLOB(\"amount\"), 'float' VALUE \"measure\", 'text' VALUE \"name\" RETURNING JSON)",
            sql
        );
        assert!(params.is_empty());
    }

    #[test]
    fn binds_json_path_segments_without_guessing_object_or_array_structure() {
        let query = Select::default()
            .value(json_extract(
                Column::from("payload"),
                JsonPath::array(["map", "0", "q\"\\k", "", "NULL", "{a,b}"]),
                true,
            ))
            .value(json_extract(
                Column::from("payload"),
                JsonPath::array(Vec::<String>::new()),
                false,
            ))
            .value(json_extract(
                Column::from("payload"),
                JsonPath::string("$.items[0]"),
                false,
            ));
        let (sql, params) = KingbaseOracle::build(query).unwrap();
        assert_eq!(
            "SELECT jsonb_extract_path_text(CAST(\"payload\" AS JSONB), VARIADIC CAST($1 AS text[])), jsonb_extract_path(CAST(\"payload\" AS JSONB), VARIADIC CAST($2 AS text[])), JSON_QUERY(\"payload\", $3 RETURNING JSON)",
            sql
        );
        assert_eq!(
            vec![
                Value::text(r#"{"map","0","q\"\\k","","NULL","{a,b}"}"#),
                Value::text("{}"),
                Value::text("$.items[0]")
            ],
            params
        );
    }

    #[test]
    fn renders_oracle_full_text_search() {
        let search: Expression = text_search(&[Column::from("title"), Column::from("body")]).into();
        let query = Select::from_table("documents").so_that(search.matches("prisma & compiler"));
        let (sql, params) = KingbaseOracle::build(query).unwrap();

        assert_eq!(
            "SELECT \"documents\".* FROM \"documents\" WHERE to_tsvector(concat_ws(' ', \"title\",\"body\")) @@ to_tsquery($1)",
            sql
        );
        assert_eq!(vec![Value::text("prisma & compiler")], params);

        let relevance: Expression = text_search_relevance(&[Column::from("title")], "prisma").into();
        let (sql, params) = KingbaseOracle::build(Select::from_table("documents").value(relevance)).unwrap();

        assert_eq!(
            "SELECT ts_rank(to_tsvector(concat_ws(' ', \"title\")), to_tsquery($1)) FROM \"documents\"",
            sql
        );
        assert_eq!(vec![Value::text("prisma")], params);
    }
    #[test]
    fn quotes_embedded_identifier_quotes_without_changing_column_identity() {
        let query = Select::from_table("Odd\"Name").column("va\"l");
        let (sql, _) = KingbaseOracle::build(query).unwrap();
        assert_eq!(sql, "SELECT \"va\"\"l\" FROM \"Odd\"\"Name\"");
    }
}
