use query_engine_tests::*;

#[test_suite(schema(common_nullable_types), only(Postgres, KingbaseOracle))]
mod input_coercion {
    use query_engine_tests::fmt_execute_raw;

    // Checks that query raw inputs are coerced to the correct types
    #[connector_test(only(Postgres, KingbaseOracle))]
    async fn scalar_input_correctly_coerced(runner: Runner) -> TestResult<()> {
        run_query!(
            &runner,
            fmt_execute_raw(
                r#"INSERT INTO "TestModel" ("id", "string", "int", "bInt", "float", "bytes", "bool", "dt") VALUES ($1, $2, $3, $4, $5, $6, $7, $8);"#,
                vec![
                    RawParam::from(1),
                    RawParam::from("str"),
                    RawParam::from(42),
                    RawParam::bigint(9223372036854775807),
                    RawParam::from(1.5432),
                    RawParam::bytes(&[1, 2, 3]),
                    RawParam::from(true),
                    RawParam::try_datetime("1900-10-10T01:10:10.001Z")?
                ],
            )
        );

        insta::assert_snapshot!(
          run_query!(&runner, "{ findManyTestModel { id, string, int, bInt, float, bool, dt } }"),
          @r###"{"data":{"findManyTestModel":[{"id":1,"string":"str","int":42,"bInt":"9223372036854775807","float":1.5432,"bool":true,"dt":"1900-10-10T01:10:10.001Z"}]}}"###
        );

        Ok(())
    }

    fn decimal() -> String {
        let schema = indoc! {
            r#"model TestModel {
                #id(id, Int, @id)
                decimal Decimal?
            }"#
        };

        schema.to_owned()
    }

    // Checks that query raw inputs are coerced to the correct types
    #[connector_test(schema(decimal))]
    async fn decimal_input_correctly_coerced(runner: Runner) -> TestResult<()> {
        run_query!(
            &runner,
            fmt_execute_raw(
                r#"INSERT INTO "TestModel" ("id", "decimal") VALUES ($1, $2);"#,
                vec![RawParam::from(1), RawParam::decimal("123.456789")],
            )
        );

        insta::assert_snapshot!(
          run_query!(&runner, r#"{ findManyTestModel { id decimal } }"#),
          @r###"{"data":{"findManyTestModel":[{"id":1,"decimal":"123.456789"}]}}"###
        );

        Ok(())
    }
}

#[test_suite(only(KingbaseOracle), schema(schema))]
mod oracle_raw_datetime {
    use query_engine_tests::{fmt_execute_raw, fmt_query_raw};
    use serde_json::{json, Value};

    fn schema() -> String {
        r#"model TestModel {
            #id(id, Int, @id)
            dateValue DateTime @test.Date
            plain DateTime @test.Timestamp(3)
            zoned DateTime @test.TimestampTz(3)
            localZoned DateTime @test.TimestampLocalTz(3)
        }"#
        .to_owned()
    }

    async fn check(mut runner: Runner, returning: bool) -> TestResult<()> {
        for (zone_index, timezone) in ["UTC", "Asia/Shanghai", "America/New_York"].into_iter().enumerate() {
            let tx = runner.start_tx(5000, 30000, None).await?;
            runner.set_active_tx(tx.clone());
            run_query!(
                &runner,
                fmt_execute_raw(&format!("SET LOCAL TIME ZONE '{timezone}'"), vec![])
            );
            let timezone_query = fmt_query_raw("SELECT current_setting('TimeZone') AS tz", vec![]);
            let before: Value = serde_json::from_str(&run_query!(&runner, timezone_query.clone())).unwrap();
            assert_eq!(before["data"]["queryRaw"]["rows"][0][0], timezone);
            for (input_index, (input, expected, date)) in [
                (
                    "1900-10-10T01:10:10.001Z",
                    "1900-10-10T01:10:10.001Z",
                    "1900-10-10T01:10:10.000Z",
                ),
                (
                    "2026-07-02T08:00:00.123+08:00",
                    "2026-07-02T00:00:00.123Z",
                    "2026-07-02T00:00:00.000Z",
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let id = (zone_index * 2 + input_index + 1) as i64;
                let sql = r#"INSERT INTO "TestModel" ("id", "dateValue", "plain", "zoned", "localZoned") VALUES ($1, $2, $3, $4, $5)"#;
                let parameters = vec![
                    RawParam::from(id),
                    RawParam::try_datetime(input)?,
                    RawParam::try_datetime(input)?,
                    RawParam::try_datetime(input)?,
                    RawParam::try_datetime(input)?,
                ];
                if returning {
                    run_query!(&runner, fmt_query_raw(&format!("{sql} RETURNING \"id\""), parameters));
                } else {
                    run_query!(&runner, fmt_execute_raw(sql, parameters));
                }
                let result: Value = serde_json::from_str(&run_query!(
                    &runner,
                    format!("{{ findUniqueTestModel(where: {{ id: {id} }}) {{ dateValue plain zoned localZoned }} }}")
                ))
                .unwrap();
                assert_eq!(
                    result["data"]["findUniqueTestModel"],
                    json!({"dateValue":date,"plain":expected,"zoned":expected,"localZoned":expected}),
                    "{timezone} / {input}"
                );
            }
            let after: Value = serde_json::from_str(&run_query!(&runner, timezone_query)).unwrap();
            assert_eq!(after, before, "raw binding must preserve the session time zone");
            runner.commit_tx(tx).await?.unwrap();
            runner.clear_active_tx();
        }
        Ok(())
    }

    #[connector_test]
    async fn execute_raw_dates_preserve_session_timezone(runner: Runner) -> TestResult<()> {
        check(runner, false).await
    }

    #[connector_test]
    async fn query_raw_dates_preserve_session_timezone(runner: Runner) -> TestResult<()> {
        check(runner, true).await
    }
}
