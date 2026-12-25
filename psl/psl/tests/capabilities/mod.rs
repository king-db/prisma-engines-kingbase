mod cockroachdb;
mod kingbase_mysql;
mod kingbase_oracle;
mod mysql;
mod postgres;
mod sqlite;
mod sqlserver;

#[test]
fn upstream_native_types_and_capabilities_are_unchanged() {
    let mysql = psl::builtin_connectors::MYSQL;
    let postgres = psl::builtin_connectors::POSTGRES;
    assert_eq!(mysql.flavour(), psl::datamodel_connector::Flavour::Mysql);
    assert_eq!(postgres.flavour(), psl::datamodel_connector::Flavour::Postgres);
    assert_eq!(
        mysql
            .native_type_to_parts(
                &mysql
                    .default_native_type_for_scalar_type(&psl::parser_database::ScalarType::Decimal)
                    .unwrap()
            )
            .1,
        ["65", "30"]
    );
    assert!(psl::builtin_connectors::has_capability(
        postgres,
        psl::datamodel_connector::ConnectorCapability::ScalarLists
    ));
    let source = crate::common::schema(
        "mysql",
        "model Item {\n id Int @id\n value Decimal @db.Decimal(2,50)\n}",
        "",
    );
    assert!(psl::parse_schema(source).is_err());
    let source = crate::common::schema("postgresql", "model Item {\n id Int @id\n values String[]\n}", "");
    psl::parse_schema(source).unwrap();
}
