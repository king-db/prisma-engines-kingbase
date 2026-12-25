use query_engine_tests::*;
use serde_json::{json, Value};

#[test_suite(
    schema(schema),
    only(KingbaseMysql, KingbaseOracle),
    exclude_features("relationJoins")
)]
mod kingbase {

    fn schema() -> String {
        MODELS.to_owned()
    }

    async fn query(runner: &Runner, model: &str, action: &str, arguments: Value, selection: Value) -> Value {
        runner
            .query_json(
                json!({"modelName":model,"action":action,"query":{"arguments":arguments,"selection":selection}}),
            )
            .await
            .unwrap()
            .to_json_value()
    }

    async fn create_user(runner: &Runner, email: &str) -> Value {
        success(
            query(
                runner,
                "User",
                "createOne",
                json!({"data":{"email":email}}),
                json!({"id":true,"email":true}),
            )
            .await,
            "createOneUser",
        )
    }

    fn success(response: Value, name: &str) -> Value {
        assert!(response.get("errors").is_none(), "{response}");
        response["data"][name].clone()
    }

    fn error_code(response: &Value) -> &str {
        response["errors"][0]["user_facing_error"]["error_code"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"))
    }

    #[connector_test]
    async fn crud_defaults_and_atomic_updates(runner: Runner) -> TestResult<()> {
        let created = success(
        query(&runner,
            "User",
            "createOne",
            json!({"data":{"email":"alice@test","name":"Alice"}}),
            json!({"id":true,"name":true,"score":true,"active":true,"status":true,"createdAt":true,"updatedAt":true}),
        )
        .await,
        "createOneUser",
    );
        assert!(created["id"].as_i64().unwrap() > 0);
        assert_eq!(created["score"], 0);
        assert_eq!(created["active"], true);
        assert_eq!(created["status"], "ACTIVE");
        assert_eq!(created["createdAt"]["$type"], "DateTime");
        let updated = success(
            query(
                &runner,
                "User",
                "updateOne",
                json!({"where":{"id":created["id"]},"data":{"score":{"increment":7},"name":null}}),
                json!({"score":true,"name":true}),
            )
            .await,
            "updateOneUser",
        );
        assert_eq!(updated, json!({"score":7,"name":null}));
        success(
            query(
                &runner,
                "User",
                "deleteOne",
                json!({"where":{"id":created["id"]}}),
                json!({"id":true}),
            )
            .await,
            "deleteOneUser",
        );
        assert_eq!(
            success(
                query(
                    &runner,
                    "User",
                    "findUnique",
                    json!({"where":{"id":created["id"]}}),
                    json!({"id":true})
                )
                .await,
                "findUniqueUser"
            ),
            json!(null)
        );
        Ok(())
    }

    #[connector_test]
    async fn scalar_values_and_nulls_roundtrip(runner: Runner) -> TestResult<()> {
        let data = json!({"id":1,"intValue":-2147483648i64,"bigValue":{"$type":"BigInt","value":"9223372036854775807"},"amount":{"$type":"Decimal","value":"12345.6789"},"floatValue":1.25,"enabled":true,"textValue":"中文 O'Reilly \\ path","at":{"$type":"DateTime","value":"2024-01-02T08:01:02.123Z"},"bytes":{"$type":"Bytes","value":"AAEC/w=="},"metadata":{"$type":"Json","value":"{\"a\":1,\"items\":[1,2]}"},"status":"DISABLED"});
        let selection = json!({"id":true,"intValue":true,"bigValue":true,"amount":true,"floatValue":true,"enabled":true,"textValue":true,"at":true,"bytes":true,"metadata":true,"status":true});
        let saved = success(
            query(&runner, "Scalar", "createOne", json!({"data":data}), selection.clone()).await,
            "createOneScalar",
        );
        let read = success(
            query(
                &runner,
                "Scalar",
                "findUnique",
                json!({"where":{"id":1}}),
                selection.clone(),
            )
            .await,
            "findUniqueScalar",
        );
        assert_eq!(saved, read);
        for field in [
            "id",
            "intValue",
            "bigValue",
            "amount",
            "floatValue",
            "enabled",
            "textValue",
            "at",
            "bytes",
            "status",
        ] {
            assert_eq!(read[field], data[field], "{field}");
        }
        let metadata: serde_json::Value = serde_json::from_str(read["metadata"]["value"].as_str().unwrap()).unwrap();
        assert_eq!(metadata, json!({"a":1,"items":[1,2]}));
        let nullable = success(
            query(&runner, "Scalar", "createOne", json!({"data":{"id":2}}), selection).await,
            "createOneScalar",
        );
        assert!(nullable
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k != "id")
            .all(|(_, v)| v.is_null()));
        Ok(())
    }

    #[connector_test]
    async fn filtering_ordering_pagination_and_aggregation(runner: Runner) -> TestResult<()> {
        success(
        query(&runner,
            "User",
            "createMany",
            json!({"data":[{"email":"a@test","score":1},{"email":"b@test","score":2},{"email":"c@test","score":3}]}),
            json!({"count":true}),
        )
        .await,
        "createManyUser",
    );
        let rows=success(query(&runner, "User","findMany",json!({"where":{"AND":[{"score":{"gte":1}},{"email":{"contains":"@test"}}]},"orderBy":[{"score":"desc"}],"skip":1,"take":1}),json!({"email":true,"score":true})).await,"findManyUser");
        assert_eq!(rows, json!([{"email":"b@test","score":2}]));
        let aggregate=success(query(&runner, "User","aggregate",json!({}),json!({"_sum":{"selection":{"score":true}},"_count":{"selection":{"_all":true}},"_avg":{"selection":{"score":true}}})).await,"aggregateUser");
        assert_eq!(aggregate["_sum"]["score"], 6);
        assert_eq!(aggregate["_count"]["_all"], 3);
        assert_eq!(aggregate["_avg"]["score"], 2.0);
        let groups = success(
            query(
                &runner,
                "User",
                "groupBy",
                json!({"by":["active"]}),
                json!({"active":true,"_count":{"selection":{"_all":true}}}),
            )
            .await,
            "groupByUser",
        );
        assert_eq!(groups, json!([{"active":true,"_count":{"_all":3}}]));
        Ok(())
    }

    #[connector_test]
    async fn bulk_writes_and_upsert(runner: Runner) -> TestResult<()> {
        let created = success(
            query(
                &runner,
                "User",
                "createMany",
                json!({"data":[{"email":"a@test"},{"email":"b@test"}]}),
                json!({"count":true}),
            )
            .await,
            "createManyUser",
        );
        assert_eq!(created["count"], 2);
        let updated = success(
            query(
                &runner,
                "User",
                "updateMany",
                json!({"where":{"active":true},"data":{"score":{"increment":2}}}),
                json!({"count":true}),
            )
            .await,
            "updateManyUser",
        );
        assert_eq!(updated["count"], 2);
        for expected in [3, 4] {
            let record=success(query(&runner, "User","upsertOne",json!({"where":{"email":"c@test"},"create":{"email":"c@test","score":3},"update":{"score":{"increment":1}}}),json!({"score":true})).await,"upsertOneUser");
            assert_eq!(record["score"], expected);
        }
        let deleted = success(
            query(
                &runner,
                "User",
                "deleteMany",
                json!({"where":{"score":{"gte":2}}}),
                json!({"count":true}),
            )
            .await,
            "deleteManyUser",
        );
        assert_eq!(deleted["count"], 3);
        Ok(())
    }

    #[connector_test]
    async fn nested_writes_relation_filters_and_cascade(runner: Runner) -> TestResult<()> {
        let user=success(query(&runner, "User","createOne",json!({"data":{"email":"parent@test","posts":{"create":[{"title":"draft"},{"title":"public","published":true}]},"profile":{"create":{"id":1,"bio":"hello"}}}}),json!({"id":true,"posts":{"selection":{"title":true},"arguments":{"orderBy":{"title":"asc"}}},"profile":{"selection":{"bio":true}}})).await,"createOneUser");
        assert_eq!(user["posts"], json!([{"title":"draft"},{"title":"public"}]));
        assert_eq!(user["profile"]["bio"], "hello");
        let parents = success(
            query(
                &runner,
                "User",
                "findMany",
                json!({"where":{"posts":{"some":{"published":true}}}}),
                json!({"email":true}),
            )
            .await,
            "findManyUser",
        );
        assert_eq!(parents, json!([{"email":"parent@test"}]));
        success(
            query(
                &runner,
                "User",
                "deleteOne",
                json!({"where":{"id":user["id"]}}),
                json!({"id":true}),
            )
            .await,
            "deleteOneUser",
        );
        assert_eq!(
            success(
                query(&runner, "Post", "findMany", json!({}), json!({"id":true})).await,
                "findManyPost"
            ),
            json!([])
        );
        assert_eq!(
            success(
                query(&runner, "Profile", "findMany", json!({}), json!({"id":true})).await,
                "findManyProfile"
            ),
            json!([])
        );
        Ok(())
    }

    #[connector_test]
    async fn many_to_many_connect_and_disconnect(runner: Runner) -> TestResult<()> {
        let user=success(query(&runner, "User","createOne",json!({"data":{"email":"tagged@test","tags":{"connectOrCreate":{"where":{"id":1},"create":{"id":1,"name":"one"}}}}}),json!({"id":true,"tags":{"selection":{"name":true}}})).await,"createOneUser");
        assert_eq!(user["tags"], json!([{"name":"one"}]));
        let updated = success(
            query(
                &runner,
                "User",
                "updateOne",
                json!({"where":{"id":user["id"]},"data":{"tags":{"disconnect":{"id":1}}}}),
                json!({"tags":{"selection":{"id":true}}}),
            )
            .await,
            "updateOneUser",
        );
        assert_eq!(updated["tags"], json!([]));
        Ok(())
    }

    #[connector_test(exclude_features())]
    async fn relation_load_strategies_agree(runner: Runner) -> TestResult<()> {
        success(
            query(
                &runner,
                "User",
                "createOne",
                json!({"data":{
                    "email":"joins@test", "score":7,
                    "posts":{"create":[{"title":"z","published":true},{"title":"a"}]},
                    "tags":{"create":{"id":1,"name":"joined"}},
                    "profile":{"create":{"id":1,"bio":"profile"}}
                }}),
                json!({"id":true}),
            )
            .await,
            "createOneUser",
        );
        let mut results = vec![];
        for strategy in ["query", "join"] {
            results.push(success(query(&runner, "User","findMany",json!({"relationLoadStrategy":strategy}),json!({"id":true,"email":true,"score":true,"active":true,"status":true,"createdAt":true,"posts":{"arguments":{"orderBy":{"title":"asc"}},"selection":{"title":true,"published":true,"author":{"selection":{"email":true}}}},"tags":{"selection":{"name":true}},"profile":{"selection":{"bio":true}}})).await,"findManyUser"));
        }
        assert_eq!(results[0], results[1]);
        Ok(())
    }

    #[connector_test]
    async fn unique_and_foreign_key_errors_are_mapped(runner: Runner) -> TestResult<()> {
        create_user(&runner, "unique@test").await;
        let duplicate = query(
            &runner,
            "User",
            "createOne",
            json!({"data":{"email":"unique@test"}}),
            json!({"id":true}),
        )
        .await;
        assert_eq!(error_code(&duplicate), "P2002");
        let foreign_key = query(
            &runner,
            "Post",
            "createOne",
            json!({"data":{"title":"orphan","authorId":99999}}),
            json!({"id":true}),
        )
        .await;
        assert_eq!(error_code(&foreign_key), "P2003");
        let missing = query(
            &runner,
            "User",
            "updateOne",
            json!({"where":{"id":99999},"data":{"score":1}}),
            json!({"id":true}),
        )
        .await;
        assert_eq!(error_code(&missing), "P2025");
        Ok(())
    }

    #[connector_test]
    async fn interactive_transactions_commit_and_rollback(mut runner: Runner) -> TestResult<()> {
        let tx = runner.start_tx(5000, 15000, Some("Serializable".into())).await?;
        runner.set_active_tx(tx.clone());
        success(
            query(
                &runner,
                "User",
                "createOne",
                json!({"data":{"email":"commit@test"}}),
                json!({"id":true}),
            )
            .await,
            "createOneUser",
        );
        runner.commit_tx(tx).await?.unwrap();
        runner.clear_active_tx();
        let tx = runner.start_tx(5000, 15000, Some("Serializable".into())).await?;
        runner.set_active_tx(tx.clone());
        success(
            query(
                &runner,
                "User",
                "createOne",
                json!({"data":{"email":"rollback@test"}}),
                json!({"id":true}),
            )
            .await,
            "createOneUser",
        );
        runner.rollback_tx(tx).await?.unwrap();
        runner.clear_active_tx();
        let rows = success(
            query(&runner, "User", "findMany", json!({}), json!({"email":true})).await,
            "findManyUser",
        );
        assert_eq!(rows, json!([{"email":"commit@test"}]));
        Ok(())
    }

    #[connector_test]
    async fn batch_transactions_roll_back_on_error(runner: Runner) -> TestResult<()> {
        let payload = json!({"modelName":"User","action":"createOne","query":{"arguments":{"data":{"email":"batch@test"}},"selection":{"id":true}}}).to_string();
        let response = runner
            .batch_json(vec![payload.clone(), payload], true, Some("Serializable".into()))
            .await?;
        response.assert_failure(2002, None);
        assert_eq!(
            success(
                query(&runner, "User", "findMany", json!({}), json!({"id":true})).await,
                "findManyUser"
            ),
            json!([])
        );
        Ok(())
    }

    #[connector_test]
    async fn raw_query_parameters_use_the_native_protocol(runner: Runner) -> TestResult<()> {
        let sql = if matches!(runner.connector_version(), ConnectorVersion::KingbaseMysql(_)) {
            "SELECT CAST(? AS INTEGER) AS n, CAST(? AS VARCHAR(32)) AS txt"
        } else {
            "SELECT CAST($1 AS INTEGER) AS n, CAST($2 AS VARCHAR2(32)) AS txt"
        };
        let response = runner.query_json(json!({"action":"queryRaw","query":{"arguments":{"query":sql,"parameters":"[7,\"O'Reilly 中文\"]"},"selection":{}}})).await?.to_json_value();
        let result = success(response, "queryRaw");
        let result = if result["$type"] == "Raw" {
            &result["value"]
        } else {
            &result
        };
        assert_eq!(result["columns"], json!(["n", "txt"]));
        assert_eq!(result["rows"][0][0], 7);
        assert_eq!(result["rows"][0][1], "O'Reilly 中文");
        Ok(())
    }

    #[connector_test(only(KingbaseMysql))]
    async fn mysql_skip_duplicates_preserves_existing_rows(runner: Runner) -> TestResult<()> {
        create_user(&runner, "duplicate@test").await;
        let created = success(
            query(
                &runner,
                "User",
                "createMany",
                json!({"skipDuplicates":true,"data":[{"email":"duplicate@test"},{"email":"new@test"}]}),
                json!({"count":true}),
            )
            .await,
            "createManyUser",
        );
        assert_eq!(created["count"], 1);
        Ok(())
    }

    #[connector_test]
    async fn graphql_and_json_protocols_share_the_kes_executor(runner: Runner) -> TestResult<()> {
        let response = runner
            .query(r#"mutation { createOneUser(data: {email: "graphql@test"}) { id email } }"#)
            .await?
            .to_json_value();
        let created = success(response, "createOneUser");
        assert_eq!(created["email"], "graphql@test");
        assert!(created["id"].as_i64().unwrap() > 0);
        let found = success(
            query(
                &runner,
                "User",
                "findUnique",
                json!({"where":{"email":"graphql@test"}}),
                json!({"id":true,"email":true}),
            )
            .await,
            "findUniqueUser",
        );
        assert_eq!(created, found);
        Ok(())
    }

    const MODELS: &str = r#"
model User {
    id Int @id @default(autoincrement())
    email String @unique
    name String?
    score Int @default(0)
    active Boolean @default(true)
    status Status @default(ACTIVE)
    createdAt DateTime @default(now())
    updatedAt DateTime @updatedAt
    posts Post[]
    tags Tag[]
    profile Profile?
}
model Post {
    id Int @id @default(autoincrement())
    title String
    published Boolean @default(false)
    authorId Int
    author User @relation(fields: [authorId], references: [id], onDelete: Cascade)
}
model Tag {
    id Int @id
    name String @unique
    users User[]
}
model Profile {
    id Int @id
    userId Int @unique
    bio String
    user User @relation(fields: [userId], references: [id], onDelete: Cascade)
}
model Scalar {
    id Int @id
    intValue Int?
    bigValue BigInt?
    amount Decimal?
    floatValue Float?
    enabled Boolean?
    textValue String?
    at DateTime?
    bytes Bytes?
    metadata Json?
    status Status?
}
enum Status {
    ACTIVE
    DISABLED
}
"#;
}
