use schema_connector::{DiffTarget, SchemaConnector};
use sql_introspection_tests::test_api::*;

// Feed the actual db-pull output back into the v5 migration engine. Equivalent
// schemas must not produce destructive or repeated migration statements.
#[test_connector(tags(KingbaseMysql, KingbaseOracle))]
async fn introspected_schema_diffs_to_no_changes(api: &mut TestApi) -> TestResult {
    let ddl = if api.tags().contains(Tags::KingbaseMysql) {
        "CREATE TABLE parent(id INT PRIMARY KEY, code VARCHAR(32) NOT NULL UNIQUE); \
         CREATE TABLE child(id INT PRIMARY KEY,parent_id INT NOT NULL,flags BIT(9), \
         amount DECIMAL(12,4) DEFAULT 1.25, \
         CONSTRAINT child_parent_fk FOREIGN KEY(parent_id) REFERENCES parent(id)); \
         CREATE INDEX child_parent_idx ON child(parent_id)"
    } else {
        "CREATE TABLE parent(id INTEGER PRIMARY KEY, code VARCHAR2(32) NOT NULL UNIQUE); \
         CREATE TABLE child(id INTEGER PRIMARY KEY,parent_id INTEGER NOT NULL, \
         byte_text VARCHAR2(8 BYTE), row_identifier ROWID, universal_identifier UROWID(4000), \
         binary_integer_value sys.binary_integer, amount NUMBER(12,4) DEFAULT 1.25, \
         CONSTRAINT child_parent_fk FOREIGN KEY(parent_id) REFERENCES parent(id)); \
         CREATE INDEX child_parent_idx ON child(parent_id)"
    };
    api.raw_cmd(ddl).await;
    let schema = api.introspect().await?;
    psl::parse_schema(&schema).unwrap();
    let from = api
        .api
        .database_schema_from_diff_target(DiffTarget::Database, None, None)
        .await?;
    let to = api
        .api
        .database_schema_from_diff_target(
            DiffTarget::Datamodel(vec![("schema.prisma".into(), schema.into())]),
            None,
            None,
        )
        .await?;
    let migration = api.api.diff(from, to);
    let script = api.api.render_script(&migration, &Default::default())?;
    assert_eq!(script, "-- This is an empty migration.");
    Ok(())
}
