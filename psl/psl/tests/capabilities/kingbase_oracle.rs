use crate::common::*;

#[test]
fn enum_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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

    let error = parse_unwrap_err(dml);

    let expectation = expect![[r#"
        [1;91merror[0m: [1mError parsing attribute "@@index": The given constraint name `metaId` has to be unique in the following namespace: global for primary key, indexes and unique constraints. Please provide a different name using the `map` argument.[0m
          [1;94m-->[0m  [4mschema.prisma:10[0m
        [1;94m   | [0m
        [1;94m 9 | [0m
        [1;94m10 | [0m  @@index([id], [1;91mname: "metaId"[0m)
        [1;94m   | [0m
        [1;91merror[0m: [1mError parsing attribute "@@index": The given constraint name `metaId` has to be unique in the following namespace: global for primary key, indexes and unique constraints. Please provide a different name using the `map` argument.[0m
          [1;94m-->[0m  [4mschema.prisma:17[0m
        [1;94m   | [0m
        [1;94m16 | [0m
        [1;94m17 | [0m  @@index([id], [1;91mname: "metaId"[0m)
        [1;94m   | [0m
    "#]];

    expectation.assert_eq(&error);
}

#[test]
fn json_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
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
            provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        type Address {
            street String
        }
    "#;

    let err = parse_unwrap_err(schema);

    let expected = expect![[r#"
        [1;91merror[0m: [1mError validating: Composite types are not supported on Kingbase Oracle.[0m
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

#[test]
fn fulltext_indexes_require_connector_support() {
    let dml = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }
        model Article {
          id Int @id
          body String
          @@fulltext([body])
        }

generator client {
  provider = "prisma-client-js"
  previewFeatures = ["fullTextIndex"]
}
"#};
    let expected = expect![[r#"
        [1;91merror[0m: [1mError parsing attribute "@@fulltext": Defining fulltext indexes is not supported with the current connector.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m          body String
        [1;94m 8 | [0m          [1;91m@@fulltext([body])[0m
        [1;94m   | [0m
    "#]];
    expect_error(dml, &expected);
}

fn descending_unique_relation_schema(constraint: &str, extra: &str, relation_mode: &str) -> String {
    format!(
        r#"
        datasource db {{
            provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
            {relation_mode}
        }}
        model Parent {{
            id Int @id
            code String
            label String
            children Child[]
            {constraint}
            {extra}
        }}
        model Child {{
            id Int @id
            parentCode String
            parentLabel String
            parent Parent @relation(fields: [parentLabel, parentCode], references: [label, code])
        }}
    "#
    )
}

#[test]
fn descending_unique_index_alone_cannot_back_a_database_foreign_key() {
    let dml = descending_unique_relation_schema("@@unique([code(sort: Desc), label])", "", "");
    let schema = psl::validate(dml.into());
    let errors: Vec<_> = schema
        .diagnostics
        .errors()
        .iter()
        .map(|error| error.message())
        .collect();
    assert_eq!(
        errors,
        [
            "Error parsing attribute \"@relation\": Kingbase Oracle foreign keys must reference a primary key or a unique constraint. A descending unique index alone cannot be referenced; add a non-descending unique constraint on the referenced fields or use relationMode = \"prisma\"."
        ]
    );
}

#[test]
fn descending_unique_index_does_not_restrict_prisma_relations_or_other_constraints() {
    let descending = "@@unique([code(sort: Desc), label])";
    for dml in [
        descending_unique_relation_schema(descending, "", "relationMode = \"prisma\""),
        descending_unique_relation_schema(descending, "@@unique([code, label], map: \"parent_constraint\")", ""),
        descending_unique_relation_schema(descending, "@@unique([label(sort: Asc), code(sort: Asc)])", ""),
        descending_unique_relation_schema(descending, "", "")
            .replacen("id Int @id", "id Int", 1)
            .replace(descending, "@@id([code, label])\n@@unique([code(sort: Desc), label])"),
        descending_unique_relation_schema(descending, "", "").replace(
            "provider = \"kingbase-oracle\"\n          url = \"kingbase-oracle://localhost/prisma\"",
            "provider = \"mysql\"\n          url = \"mysql://localhost/prisma\"",
        ),
    ] {
        assert_valid(&dml);
    }
    assert_valid(
        r#"
        datasource db {
            provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }
        model Standalone {
            id Int @id
            code String @unique(sort: Desc)
        }
    "#,
    );
}

const PROVIDER: &str = "kingbase-oracle";
#[cfg(feature = "kingbase-oracle")]
#[test]
fn provider_and_flavour_are_distinct() {
    let parsed = valid(PROVIDER, "model Item {\n id Int @id\n}", "");
    assert_eq!(parsed.connector.provider_name(), PROVIDER);
    assert_eq!(
        parsed.connector.flavour(),
        psl::datamodel_connector::Flavour::KingbaseOracle
    );
    assert_eq!(
        "kingbase-oracle".parse::<psl::datamodel_connector::Flavour>().unwrap(),
        psl::datamodel_connector::Flavour::KingbaseOracle
    );
    assert!(!parsed.connector.is_provider("postgresql"));
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn capability_checks_are_not_borrowed_from_postgres_or_sqlite() {
    let connector = psl::builtin_connectors::KINGBASE_ORACLE;
    for capability in [
        psl::datamodel_connector::ConnectorCapability::SqlQueryRaw,
        psl::datamodel_connector::ConnectorCapability::MultiSchema,
        psl::datamodel_connector::ConnectorCapability::FullTextSearchWithoutIndex,
        psl::datamodel_connector::ConnectorCapability::LateralJoin,
        psl::datamodel_connector::ConnectorCapability::InsensitiveFilters,
    ] {
        assert!(psl::builtin_connectors::has_capability(connector, capability));
    }
    for capability in [
        psl::datamodel_connector::ConnectorCapability::ScalarLists,
        psl::datamodel_connector::ConnectorCapability::CreateSkipDuplicates,
        psl::datamodel_connector::ConnectorCapability::FullTextIndex,
    ] {
        assert!(!psl::builtin_connectors::has_capability(connector, capability));
    }
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn multischema_uses_v5_preview_feature() {
    valid(
        PROVIDER,
        "model Item {\n id Int @id\n @@schema(\"one\")\n}",
        "schemas = [\"one\"]",
    );
}
