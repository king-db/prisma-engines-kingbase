use crate::common::schema;

const PROVIDER: &str = "kingbase-oracle";
#[cfg(feature = "kingbase-oracle")]
#[test]
fn oracle_url_rejects_other_modes() {
    let connector = psl::builtin_connectors::KINGBASE_ORACLE;
    assert!(connector.validate_url("kingbase-oracle://localhost/prisma").is_ok());
    for url in [
        "kingbase://localhost/prisma",
        "kingbase-mysql://localhost/prisma",
        "postgres://localhost/prisma",
    ] {
        assert!(connector.validate_url(url).is_err());
    }
    let config = psl::parse_configuration(&schema(PROVIDER, "model Item {\n id Int @id\n}", "")).unwrap();
    assert_eq!(
        config.datasources[0].load_url(|_| None).unwrap(),
        "kingbase-oracle://localhost:54321/prisma"
    );
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn schema_keeps_v5_url_requirement() {
    let source = "datasource db {\n provider = \"kingbase-oracle\"\n}\nmodel Item {\n id Int @id\n}";
    let error = psl::parse_schema(source).unwrap_err();
    assert!(error.contains("Argument \"url\" is missing"), "{error}");
}
