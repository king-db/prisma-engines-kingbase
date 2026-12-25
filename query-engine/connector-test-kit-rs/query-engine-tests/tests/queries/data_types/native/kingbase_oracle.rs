use query_engine_tests::*;

#[test_suite(only(KingbaseOracle), schema(schema))]
mod kingbase_oracle {
    use serde_json::{json, Value};

    fn schema() -> String {
        r#"
        model Parent {
            #id(id, Int, @id)
            child Child?
        }
        model Child {
            #id(id, Int, @id)
            parentId Int @unique
            parent Parent @relation(fields: [parentId], references: [id])
            numberInt Int? @test.Number(10, 0)
            numberBig BigInt? @test.Number(19, 0)
            numberDecimal Decimal? @test.Number(20, 4)
            numberFloat Float? @test.Number(12, 4)
            tiny Int? @test.TinyInt
            integer Int? @test.BinaryInteger
            floatValue Float? @test.Float(24)
            binaryFloat Float? @test.BinaryFloat
            binaryDouble Float? @test.BinaryDouble
            fixed String? @test.Char(4)
            variable String? @test.VarChar2(32)
            fixedByte String? @test.CharByte(8)
            variableByte String? @test.VarChar2Byte(8)
            national String? @test.NChar(4)
            nationalVariable String? @test.NVarChar2(32)
            clob String? @test.Clob
            nclob String? @test.NClob
            rowidValue String? @test.RowId
            urowidValue String? @test.URowId(4000)
            blob Bytes? @test.Blob
            dateValue DateTime? @test.Date
            timestampValue DateTime? @test.Timestamp(3)
            zoned DateTime? @test.TimestampTz(3)
            localZoned DateTime? @test.TimestampLocalTz(3)
            booleanValue Boolean? @test.Boolean
            jsonValue Json? @test.Json
            uuidValue String? @test.Uuid
            xmlValue String? @test.Xml
        }
        "#
        .to_owned()
    }

    fn low_precision_datetime_id() -> String {
        r#"model TestModel {
            reference Int
            at DateTime @default(now()) @test.TimestampTz(1)
            @@id([reference, at])
        }"#
        .to_owned()
    }

    #[connector_test(schema(low_precision_datetime_id))]
    async fn low_precision_datetime_default_in_compound_id(runner: Runner) -> TestResult<()> {
        run_query!(
            &runner,
            "mutation { createOneTestModel(data: { reference: 3 }) { reference at } }"
        );
        Ok(())
    }

    // Read through both strategies so native types are checked inside JSON relation results too.
    async fn roundtrip(runner: &Runner, strategy: &str, data: &str, expected: Value) -> TestResult<()> {
        run_query!(
            runner,
            format!(
                "mutation {{ createOneParent(data: {{ id: 1, child: {{ create: {{ id: 1, {data} }} }} }}) {{ id }} }}"
            )
        );
        let fields = expected
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        {
            let response: Value = serde_json::from_str(&run_query!(runner, format!(
                "{{ findUniqueParent(where: {{ id: 1 }}, relationLoadStrategy: {strategy}) {{ child {{ {fields} }} }} }}"
            ))).unwrap();
            assert_eq!(response["data"]["findUniqueParent"]["child"], expected, "{strategy}");
        }
        let nulls = expected
            .as_object()
            .unwrap()
            .keys()
            .map(|field| {
                if field == "jsonValue" {
                    "jsonValue: DbNull".to_owned()
                } else {
                    format!("{field}: null")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        run_query!(
            runner,
            format!("mutation {{ updateOneChild(where: {{ id: 1 }}, data: {{ {nulls} }}) {{ id }} }}")
        );
        {
            let response: Value = serde_json::from_str(&run_query!(runner, format!(
                "{{ findUniqueParent(where: {{ id: 1 }}, relationLoadStrategy: {strategy}) {{ child {{ {fields} }} }} }}"
            ))).unwrap();
            let actual = response["data"]["findUniqueParent"]["child"].as_object().unwrap();
            assert_eq!(actual.len(), expected.as_object().unwrap().len());
            assert!(actual.values().all(Value::is_null), "{strategy}: {response}");
        }
        Ok(())
    }

    async fn integer_lower_bounds(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(
            runner,
            strategy,
            r#"numberInt: -2147483648, numberBig: "-9223372036854775808", tiny: -128, integer: -2147483648"#,
            json!({"numberInt":-2147483648i64,"numberBig":"-9223372036854775808","tiny":-128,"integer":-2147483648i64}),
        )
        .await
    }

    async fn integer_upper_bounds(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(
            runner,
            strategy,
            r#"numberInt: 2147483647, numberBig: "9223372036854775807", tiny: 127, integer: 2147483647"#,
            json!({"numberInt":2147483647,"numberBig":"9223372036854775807","tiny":127,"integer":2147483647}),
        )
        .await
    }

    async fn decimal_and_floating_types(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(runner, strategy,
            r#"numberDecimal: "1234567890123456.7891", numberFloat: 1.25, floatValue: 1.25, binaryFloat: 1.25, binaryDouble: 1.25"#,
            json!({"numberDecimal":"1234567890123456.7891","numberFloat":1.25,"floatValue":1.25,"binaryFloat":1.25,"binaryDouble":1.25})
        ).await
    }

    async fn character_types_and_byte_lengths(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(runner, strategy,
            r#"fixed: "abcd", variable: "中文 O'Reilly", fixedByte: "中文ab", variableByte: "中文ab", national: "abcd", nationalVariable: "中文""#,
            json!({"fixed":"abcd","variable":"中文 O'Reilly","fixedByte":"中文ab","variableByte":"中文ab","national":"abcd","nationalVariable":"中文"})
        ).await
    }

    async fn lob_types(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(
            runner,
            strategy,
            r#"clob: "中文 O'Reilly", nclob: "中文 O'Reilly", blob: "AAEC/w==""#,
            json!({"clob":"中文 O'Reilly","nclob":"中文 O'Reilly","blob":"AAEC/w=="}),
        )
        .await
    }

    async fn row_identifiers(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(
            runner,
            strategy,
            r#"rowidValue: "AAAAAAAAAAABAAAAAAAAAAA", urowidValue: "AAAAAAAAAAABAAAAAAAAAAA""#,
            json!({"rowidValue":"AAAAAAAAAAABAAAAAAAAAAA","urowidValue":"AAAAAAAAAAABAAAAAAAAAAA"}),
        )
        .await
    }

    async fn date_and_timestamp_types(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(runner, strategy,
            r#"dateValue: "2024-01-02T00:00:00.000Z", timestampValue: "2024-01-02T00:00:00.123Z", zoned: "2024-01-02T08:00:00.123+08:00", localZoned: "2024-01-02T08:00:00.123+08:00""#,
            json!({"dateValue":"2024-01-02T00:00:00.000Z","timestampValue":"2024-01-02T00:00:00.123Z","zoned":"2024-01-02T00:00:00.123Z","localZoned":"2024-01-02T00:00:00.123Z"})
        ).await
    }

    async fn boolean_json_uuid_and_xml(runner: &Runner, strategy: &str) -> TestResult<()> {
        roundtrip(runner, strategy,
            r#"booleanValue: true, jsonValue: "{\"a\":1}", uuidValue: "123e4567-e89b-12d3-a456-426614174000", xmlValue: "<kingbase>oracle</kingbase>""#,
            json!({"booleanValue":true,"jsonValue":"{\"a\":1}","uuidValue":"123e4567-e89b-12d3-a456-426614174000","xmlValue":"<kingbase>oracle</kingbase>"})
        ).await
    }

    #[connector_test]
    async fn integer_lower_bounds_query(runner: Runner) -> TestResult<()> {
        integer_lower_bounds(&runner, "query").await
    }

    #[connector_test]
    async fn integer_lower_bounds_join(runner: Runner) -> TestResult<()> {
        integer_lower_bounds(&runner, "join").await
    }

    #[connector_test]
    async fn integer_upper_bounds_query(runner: Runner) -> TestResult<()> {
        integer_upper_bounds(&runner, "query").await
    }

    #[connector_test]
    async fn integer_upper_bounds_join(runner: Runner) -> TestResult<()> {
        integer_upper_bounds(&runner, "join").await
    }

    #[connector_test]
    async fn decimal_and_floating_types_query(runner: Runner) -> TestResult<()> {
        decimal_and_floating_types(&runner, "query").await
    }

    #[connector_test]
    async fn decimal_and_floating_types_join(runner: Runner) -> TestResult<()> {
        decimal_and_floating_types(&runner, "join").await
    }

    #[connector_test]
    async fn character_types_and_byte_lengths_query(runner: Runner) -> TestResult<()> {
        character_types_and_byte_lengths(&runner, "query").await
    }

    #[connector_test]
    async fn character_types_and_byte_lengths_join(runner: Runner) -> TestResult<()> {
        character_types_and_byte_lengths(&runner, "join").await
    }

    #[connector_test]
    async fn lob_types_query(runner: Runner) -> TestResult<()> {
        lob_types(&runner, "query").await
    }

    #[connector_test]
    async fn lob_types_join(runner: Runner) -> TestResult<()> {
        lob_types(&runner, "join").await
    }

    #[connector_test]
    async fn row_identifiers_query(runner: Runner) -> TestResult<()> {
        row_identifiers(&runner, "query").await
    }

    #[connector_test]
    async fn row_identifiers_join(runner: Runner) -> TestResult<()> {
        row_identifiers(&runner, "join").await
    }

    #[connector_test]
    async fn date_and_timestamp_types_query(runner: Runner) -> TestResult<()> {
        date_and_timestamp_types(&runner, "query").await
    }

    #[connector_test]
    async fn date_and_timestamp_types_join(runner: Runner) -> TestResult<()> {
        date_and_timestamp_types(&runner, "join").await
    }

    #[connector_test]
    async fn boolean_json_uuid_and_xml_query(runner: Runner) -> TestResult<()> {
        boolean_json_uuid_and_xml(&runner, "query").await
    }

    #[connector_test]
    async fn boolean_json_uuid_and_xml_join(runner: Runner) -> TestResult<()> {
        boolean_json_uuid_and_xml(&runner, "join").await
    }
    #[connector_test]
    async fn json_values_and_database_nulls_agree_between_relation_strategies(runner: Runner) -> TestResult<()> {
        let values = [
            json!(null),
            json!("null"),
            json!(""),
            json!("123"),
            json!("true"),
            json!("\"quoted\""),
            json!(123),
            json!(1.25),
            json!(true),
            json!(false),
            json!([1, null, "x"]),
            json!({"a": 1}),
        ];
        for (index, value) in values.iter().enumerate() {
            let id = index + 1;
            let encoded = serde_json::to_string(&value.to_string()).unwrap();
            run_query!(&runner, format!("mutation {{ createOneParent(data: {{ id: {id}, child: {{ create: {{ id: {id}, jsonValue: {encoded} }} }} }}) {{ id }} }}"));
        }
        let null_id = values.len() + 1;
        run_query!(&runner, format!("mutation {{ createOneParent(data: {{ id: {null_id}, child: {{ create: {{ id: {null_id}, jsonValue: DbNull }} }} }}) {{ id }} }}"));
        for strategy in ["query", "join"] {
            let response: Value = serde_json::from_str(&run_query!(&runner, format!("{{ findManyParent(orderBy: {{ id: asc }}, relationLoadStrategy: {strategy}) {{ child {{ jsonValue }} }} }}"))).unwrap();
            let rows = response["data"]["findManyParent"].as_array().unwrap();
            assert_eq!(rows.len(), values.len() + 1);
            for (index, expected) in values.iter().enumerate() {
                let encoded = rows[index]["child"]["jsonValue"].as_str().unwrap();
                let actual: Value = serde_json::from_str(encoded).unwrap();
                assert_eq!(&actual, expected, "{strategy} / {index}");
            }
            assert!(rows.last().unwrap()["child"]["jsonValue"].is_null(), "{strategy}");
        }
        Ok(())
    }
}
