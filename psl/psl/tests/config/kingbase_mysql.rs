use crate::common::schema;

const PROVIDER: &str = "kingbase-mysql";
#[cfg(feature = "kingbase-mysql")]
#[test]
fn schema_keeps_v5_url_requirement() {
    let source = "datasource db {\n provider = \"kingbase-mysql\"\n}\nmodel Item {\n id Int @id\n}";
    let error = psl::parse_schema(source).unwrap_err();
    assert!(error.contains("Argument \"url\" is missing"), "{error}");
}
#[cfg(feature = "kingbase-mysql")]
#[test]
fn url_protocols_are_validated() {
    let connector = psl::builtin_connectors::KINGBASE_MYSQL;
    for url in ["kingbase-mysql://localhost/prisma", "kingbase://localhost/prisma"] {
        assert!(connector.validate_url(url).is_ok());
        let source = schema(PROVIDER, "model Item {\n id Int @id\n}", "")
            .replace("kingbase-mysql://localhost:54321/prisma", url);
        let config = psl::parse_configuration(&source).unwrap();
        assert_eq!(config.datasources[0].load_url(|_| None).unwrap(), url);
    }
    for url in [
        "mysql://localhost/prisma",
        "postgres://localhost/prisma",
        "kingbase-oracle://localhost/prisma",
    ] {
        assert!(connector.validate_url(url).is_err());
    }
}
