use crate::common::*;

#[test]
fn enum_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model Todo {
          id     Int    @id
          status Status
        }

        enum Status {
          DONE
          NOT_DONE
        }
    "#};

    assert_valid(dml)
}

#[test]
fn scalar_list_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model Todo {
          id     Int    @id
          val    String[]
        }
    "#};

    let error = parse_unwrap_err(dml);

    let expectation = expect![[r#"
        [1;91merror[0m: [1mField "val" in model "Todo" can't be a list. The current connector does not support lists of primitive types.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id     Int    @id
        [1;94m 8 | [0m  [1;91mval    String[][0m
        [1;94m 9 | [0m}
        [1;94m   | [0m
    "#]];

    expectation.assert_eq(&error);
}

#[test]
fn unique_index_names_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model User {
          id         Int @id
          neighborId Int

          @@index([id], name: "metaId")
        }

        model Post {
          id Int @id
          optionId Int

          @@index([id], name: "metaId")
        }
    "#};

    assert_valid(dml)
}

#[test]
fn json_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model User {
          id   Int @id
          data Json
        }
    "#};

    assert_valid(dml)
}

#[test]
fn auto_increment_on_non_primary_column_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model Todo {
          id           Int    @id
          non_primary  Int    @default(autoincrement()) @unique
        }
    "#};

    assert_valid(dml)
}

#[test]
fn key_order_enforcement_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        model  Todo {
          id1  Int
          id2  Int
          cats Cat[]

          @@id([id1, id2])
        }

        model Cat {
          id    Int @id
          todo1 Int
          todo2 Int

          rel Todo @relation(fields: [todo1, todo2], references: [id2, id1])
        }
    "#};

    assert_valid(dml)
}

#[test]
fn composite_types_are_not_supported() {
    let schema = r#"
        datasource db {
            provider = "kingbase-mysql"
          url = "kingbase-mysql://localhost/prisma"
        }

        type Address {
            street String
        }
    "#;

    let err = parse_unwrap_err(schema);

    let expected = expect![[r#"
        [1;91merror[0m: [1mError validating: Composite types are not supported on Kingbase MySQL.[0m
          [1;94m-->[0m  [4mschema.prisma:7[0m
        [1;94m   | [0m
        [1;94m 6 | [0m
        [1;94m 7 | [0m        [1;91mtype Address {[0m
        [1;94m 8 | [0m            street String
        [1;94m 9 | [0m        }
        [1;94m   | [0m
    "#]];

    expected.assert_eq(&err);
}

const PROVIDER: &str = "kingbase-mysql";
#[cfg(feature = "kingbase-mysql")]
#[test]
fn provider_and_flavour_are_distinct() {
    let parsed = valid(PROVIDER, "model Item {\n id Int @id\n}", "");
    assert_eq!(parsed.connector.provider_name(), PROVIDER);
    assert_eq!(
        parsed.connector.flavour(),
        psl::datamodel_connector::Flavour::KingbaseMysql
    );
    assert_eq!(
        "kingbase-mysql".parse::<psl::datamodel_connector::Flavour>().unwrap(),
        psl::datamodel_connector::Flavour::KingbaseMysql
    );
    assert_eq!(
        "kingbase".parse::<psl::datamodel_connector::Flavour>().unwrap(),
        psl::datamodel_connector::Flavour::KingbaseMysql
    );
    assert!(!parsed.connector.is_provider("mysql"));
}
#[cfg(feature = "kingbase-mysql")]
#[test]
fn fulltext_uses_v5_capability_names() {
    valid(
        PROVIDER,
        "model Article {\n id Int @id\n title String\n body String @db.Text\n @@fulltext([title, body])\n}",
        "",
    );
    let connector = psl::builtin_connectors::KINGBASE_MYSQL;
    for capability in [
        psl::datamodel_connector::ConnectorCapability::SqlQueryRaw,
        psl::datamodel_connector::ConnectorCapability::FullTextSearch,
        psl::datamodel_connector::ConnectorCapability::FullTextSearchWithoutIndex,
        psl::datamodel_connector::ConnectorCapability::FullTextIndex,
        psl::datamodel_connector::ConnectorCapability::CreateSkipDuplicates,
    ] {
        assert!(psl::builtin_connectors::has_capability(connector, capability));
    }
    assert!(!psl::builtin_connectors::has_capability(
        connector,
        psl::datamodel_connector::ConnectorCapability::FullTextSearchWithIndex
    ));
    assert!(!psl::builtin_connectors::has_capability(
        connector,
        psl::datamodel_connector::ConnectorCapability::ScalarLists
    ));
    assert!(!psl::builtin_connectors::has_capability(
        connector,
        psl::datamodel_connector::ConnectorCapability::MultiSchema
    ));
}
#[cfg(feature = "kingbase-mysql")]
#[test]
fn mysql_multischema_is_not_enabled() {
    invalid(
        PROVIDER,
        "model Item {\n id Int @id\n @@schema(\"one\")\n}",
        "schemas = [\"one\"]",
        "not supported",
    );
}
