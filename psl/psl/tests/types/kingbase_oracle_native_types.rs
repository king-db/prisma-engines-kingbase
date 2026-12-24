use crate::common::*;
use psl::{
    builtin_connectors::{KingbaseOracleNumberArguments, KingbaseOracleType, KINGBASE_ORACLE},
    datamodel_connector::{ConnectorCapability, NativeTypeInstance},
    parser_database::{ReferentialAction, ScalarType},
};

use KingbaseOracleNumberArguments::*;
use KingbaseOracleType::*;

#[test]
fn provider_and_core_native_types_are_valid() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id        Int      @id @db.Number(10, 0)
          tiny      Int      @db.TinyInt
          big       BigInt   @db.Number(19)
          ratio     Float    @db.BinaryDouble
          amount    Decimal  @db.Number(38, 18)
          digit     Int      @db.Number(1, 0)
          active    Boolean  @db.Boolean
          name      String   @db.VarChar2(191)
          createdAt DateTime @db.Timestamp(3)
          payload   Bytes    @db.Blob
          metadata  Json     @db.Json
        }
    "#};

    assert_valid(schema);
}

#[test]
fn default_scalar_types_use_oracle_compatible_native_types() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id Int @id
        }
    "#};
    assert_valid(schema);
    let expected = [
        (ScalarType::Int, Number(PrecisionAndScale(10, 0))),
        (ScalarType::BigInt, Number(PrecisionAndScale(19, 0))),
        (ScalarType::Float, BinaryDouble),
        (ScalarType::Decimal, Number(Unspecified)),
        (ScalarType::Boolean, Boolean),
        (ScalarType::String, VarChar2(Some(4000))),
        (ScalarType::DateTime, Timestamp(Some(3))),
        (ScalarType::Bytes, Blob),
        (ScalarType::Json, Json),
    ];

    for (scalar_type, expected_native_type) in expected {
        let native_type = KINGBASE_ORACLE
            .default_native_type_for_scalar_type(&scalar_type)
            .unwrap();

        assert_eq!(native_type.downcast_ref::<KingbaseOracleType>(), &expected_native_type,);
    }
}

#[test]
fn number_accepts_zero_one_or_two_arguments() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model NumberTypes {
          id      Int     @id
          any     Decimal @db.Number
          integer BigInt  @db.Number(19)
          decimal Decimal @db.Number(30, 10)
        }
    "#};

    assert_valid(schema);
}

#[test]
fn number_cannot_be_used_for_boolean_fields() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id     Int     @id
          active Boolean @db.Number(1)
        }
    "#};

    let expectation = expect![[r#"
        [1;91merror[0m: [1mNative type Number is not compatible with declared field type Boolean, expected field type Int or BigInt or Float or Decimal.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id     Int     @id
        [1;94m 8 | [0m  active Boolean [1;91m@db.Number(1)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn invalid_number_precision_is_rejected() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id    Int     @id
          value Decimal @db.Number(39, 1)
        }
    "#};

    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `Number(39,1)` of Kingbase Oracle: Precision must be between 1 and 38.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id    Int     @id
        [1;94m 8 | [0m  value Decimal [1;91m@db.Number(39, 1)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn number_scale_above_precision_is_normalized() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id    Int     @id
          value Decimal @db.Number(2, 3)
        }
    "#};

    assert_valid(schema);
    let mut diagnostics = psl::diagnostics::Diagnostics::new();
    let parsed = KINGBASE_ORACLE
        .parse_native_type(
            "Number",
            &["2".into(), "3".into()],
            psl::diagnostics::Span::empty(),
            &mut diagnostics,
        )
        .unwrap();
    assert_eq!(
        parsed.downcast_ref::<KingbaseOracleType>(),
        &Number(PrecisionAndScale(3, 3))
    );
}

#[test]
fn normalizing_number_does_not_hide_zero_precision() {
    let schema = r#"datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }
        model Item {
          id Int @id
          value Decimal @db.Number(0,4)
        }"#;
    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `Number(0,4)` of Kingbase Oracle: Precision must be between 1 and 38.[0m
          [1;94m-->[0m  [4mschema.prisma:7[0m
        [1;94m   | [0m
        [1;94m 6 | [0m          id Int @id
        [1;94m 7 | [0m          value Decimal [1;91m@db.Number(0,4)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn negative_number_scale_reports_the_server_semantics_limitation() {
    let schema = r#"datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }
        model Item {
          id Int @id
          value Decimal @db.Number(6,-2)
        }"#;
    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `Number` of Kingbase Oracle: Negative NUMBER scale is not supported: this Kingbase Oracle version does not preserve Oracle rounding semantics.[0m
          [1;94m-->[0m  [4mschema.prisma:7[0m
        [1;94m   | [0m
        [1;94m 6 | [0m          id Int @id
        [1;94m 7 | [0m          value Decimal [1;91m@db.Number(6,-2)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn float_precision_above_53_is_rejected() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id    Int   @id
          value Float @db.Float(54)
        }
    "#};

    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `Float(54)` of Kingbase Oracle: Precision must be between 1 and 53.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id    Int   @id
        [1;94m 8 | [0m  value Float [1;91m@db.Float(54)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn varchar2_length_above_server_limit_is_rejected() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id    Int    @id
          value String @db.VarChar2(10485761)
        }
    "#};

    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `VarChar2(10485761)` of Kingbase Oracle: Length must be between 1 and 10,485,760.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id    Int    @id
        [1;94m 8 | [0m  value String [1;91m@db.VarChar2(10485761)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn timestamp_precision_above_six_is_rejected() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id        Int      @id
          localTime DateTime @db.Timestamp(7)
          zonedTime DateTime @db.TimestampTz(7)
          dbTime    DateTime @db.TimestampLocalTz(7)
        }
    "#};

    let expectation = expect![[r#"
        [1;91merror[0m: [1mArgument M is out of range for native type `Timestamp(7)` of Kingbase Oracle: Precision must be between 0 and 6.[0m
          [1;94m-->[0m  [4mschema.prisma:8[0m
        [1;94m   | [0m
        [1;94m 7 | [0m  id        Int      @id
        [1;94m 8 | [0m  localTime DateTime [1;91m@db.Timestamp(7)[0m
        [1;94m   | [0m
        [1;91merror[0m: [1mArgument M is out of range for native type `TimestampTz(7)` of Kingbase Oracle: Precision must be between 0 and 6.[0m
          [1;94m-->[0m  [4mschema.prisma:9[0m
        [1;94m   | [0m
        [1;94m 8 | [0m  localTime DateTime @db.Timestamp(7)
        [1;94m 9 | [0m  zonedTime DateTime [1;91m@db.TimestampTz(7)[0m
        [1;94m   | [0m
        [1;91merror[0m: [1mArgument M is out of range for native type `TimestampLocalTz(7)` of Kingbase Oracle: Precision must be between 0 and 6.[0m
          [1;94m-->[0m  [4mschema.prisma:10[0m
        [1;94m   | [0m
        [1;94m 9 | [0m  zonedTime DateTime @db.TimestampTz(7)
        [1;94m10 | [0m  dbTime    DateTime [1;91m@db.TimestampLocalTz(7)[0m
        [1;94m   | [0m
    "#]];

    expect_error(schema, &expectation);
}

#[test]
fn supported_lob_types_can_be_used_as_unique_keys() {
    let schema = indoc! {r#"
        datasource db {
          provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
        }

        model User {
          id           Int    @id
          blobValue    Bytes  @unique @db.Blob
          clobValue    String @unique @db.Clob
          nationalClob String @unique @db.NClob
        }
    "#};

    assert_valid(schema);
}

#[test]
fn json_types_cannot_be_used_as_keys_with_or_without_an_explicit_native_type() {
    let cases = [
        (
            indoc! {r#"
            datasource db {
              provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
            }

            model User {
              id       Int  @id
              metadata Json @unique
            }
        "#},
            expect![[r#"
                [1;91merror[0m: [1mNative type `Json` cannot be unique in Kingbase Oracle.[0m
                  [1;94m-->[0m  [4mschema.prisma:8[0m
                [1;94m   | [0m
                [1;94m 7 | [0m    id       Int  @id
                [1;94m 8 | [0m    metadata Json [1;91m@unique[0m
                [1;94m   | [0m
            "#]],
        ),
        (
            indoc! {r#"
            datasource db {
              provider = "kingbase-oracle"
          url = "kingbase-oracle://localhost/prisma"
            }

            model User {
              id       Int  @id
              metadata Json @unique @db.Json
            }
        "#},
            expect![[r#"
                [1;91merror[0m: [1mNative type `Json` cannot be unique in Kingbase Oracle.[0m
                  [1;94m-->[0m  [4mschema.prisma:8[0m
                [1;94m   | [0m
                [1;94m 7 | [0m    id       Int  @id
                [1;94m 8 | [0m    metadata Json [1;91m@unique [0m@db.Json
                [1;94m   | [0m
            "#]],
        ),
    ];

    for (schema, expectation) in cases {
        expect_error(schema, &expectation);
    }
}

#[test]
fn connector_only_advertises_verified_query_and_referential_action_capabilities() {
    let capabilities = KINGBASE_ORACLE.capabilities();

    assert!(capabilities.contains(ConnectorCapability::InsertReturning));
    assert!(capabilities.contains(ConnectorCapability::UpdateReturning));
    assert!(capabilities.contains(ConnectorCapability::DeleteReturning));
    assert!(capabilities.contains(ConnectorCapability::JsonFiltering));
    assert!(capabilities.contains(ConnectorCapability::JsonFilteringArrayPath));
    assert!(capabilities.contains(ConnectorCapability::JsonFilteringAlphanumeric));
    assert!(capabilities.contains(ConnectorCapability::JsonFilteringAlphanumericFieldRef));
    // v5 exposes array_contains through its general JSON filtering capabilities.
    assert!(capabilities.contains(ConnectorCapability::SqlQueryRaw));
    assert!(capabilities.contains(ConnectorCapability::InsensitiveFilters));
    assert!(capabilities.contains(ConnectorCapability::LateralJoin));
    assert!(capabilities.contains(ConnectorCapability::FullTextSearch));
    assert!(capabilities.contains(ConnectorCapability::FullTextSearchWithoutIndex));
    assert!(!capabilities.contains(ConnectorCapability::FullTextIndex));
    assert!(!capabilities.contains(ConnectorCapability::ScalarLists));
    assert!(!capabilities.contains(ConnectorCapability::CorrelatedSubqueries));

    let referential_actions = KINGBASE_ORACLE.foreign_key_referential_actions();
    assert!(referential_actions.contains(ReferentialAction::Restrict));
    assert!(referential_actions.contains(ReferentialAction::SetDefault));
}

#[test]
fn raw_types_are_not_exposed_without_extension_support() {
    assert!(KINGBASE_ORACLE.find_native_type_constructor("Raw").is_none());
    assert!(KINGBASE_ORACLE.find_native_type_constructor("LongRaw").is_none());
}

#[test]
fn connector_requires_the_mode_specific_url_scheme() {
    assert!(KINGBASE_ORACLE.validate_url("kingbase-oracle://localhost/test").is_ok());
    assert!(KINGBASE_ORACLE.validate_url("kingbase://localhost/test").is_err());
    assert!(KINGBASE_ORACLE.validate_url("oracle://localhost/test").is_err());
}

#[test]
fn varchar2_server_supported_lengths_are_valid() {
    for length in [4001, 32767, 10485760] {
        assert_valid(&format!(
            "datasource db {{\n provider = \"kingbase-oracle\"\n          url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Wide {{\n id Int @id\n v String @db.VarChar2({length})\n}}"
        ));
    }
}

#[test]
fn number_precision_bounds_do_not_restrict_supported_scale() {
    for native in [
        "Number",
        "Number(1)",
        "Number(38)",
        "Number(38,0)",
        "Number(38,30)",
        "Number(2,50)",
        "Number(38,1000)",
    ] {
        assert_valid(&format!(
            "datasource db {{\n provider = \"kingbase-oracle\"\n          url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Item {{\n id Int @id\n value Decimal @db.{native}\n}}"
        ));
    }
    for native in [
        "Number(0)",
        "Number(39)",
        "Number(65,30)",
        "Number(39,1000)",
        "Number(1000,1000)",
    ] {
        let error = parse_unwrap_err(&format!(
            "datasource db {{\n provider = \"kingbase-oracle\"\n          url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Item {{\n id Int @id\n value Decimal @db.{native}\n}}"
        ));
        assert!(
            error.contains("Precision must be between 1 and 38."),
            "{native}: {error}"
        );
    }
    let error = parse_unwrap_err(
        "datasource db {\n provider = \"kingbase-oracle\"\n          url = \"kingbase-oracle://localhost/prisma\"\n}\nmodel Item {\n id Int @id\n value Decimal @db.Number(38,1001)\n}",
    );
    assert!(error.contains("Scale must be between 0 and 1000."), "{error}");
}

const PROVIDER: &str = "kingbase-oracle";
#[cfg(feature = "kingbase-oracle")]
#[test]
fn all_native_types_use_v5_constructors() {
    let connector = psl::builtin_connectors::KINGBASE_ORACLE;
    for constructor in connector.available_native_type_constructors() {
        let args = match constructor.name {
            "Number" | "Decimal" => vec!["20", "4"],
            "Float" => vec!["53"],
            "Char" | "VarChar2" | "CharByte" | "VarChar2Byte" | "NChar" | "NVarChar2" => vec!["32"],
            "Timestamp" | "TimestampTz" | "TimestampLocalTz" => vec!["3"],
            _ => vec![],
        };
        let native = native_type(connector, constructor.name, &args);
        let (name, parsed_args) = connector.native_type_to_parts(&native);
        assert_eq!(
            name,
            if constructor.name == "Decimal" {
                "Number"
            } else {
                constructor.name
            }
        );
        assert_eq!(parsed_args, args);
        assert!(constructor
            .prisma_types
            .contains(&connector.scalar_type_for_native_type(&native)));
    }
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn number_reverse_scalar_mapping() {
    let connector = psl::builtin_connectors::KINGBASE_ORACLE;
    for (args, expected) in [
        (&["10"][..], psl::parser_database::ScalarType::Int),
        (&["19", "0"][..], psl::parser_database::ScalarType::BigInt),
        (&["38", "0"][..], psl::parser_database::ScalarType::Decimal),
        (&["10", "2"][..], psl::parser_database::ScalarType::Decimal),
        (&[][..], psl::parser_database::ScalarType::Decimal),
    ] {
        assert_eq!(
            connector.scalar_type_for_native_type(&native_type(connector, "Number", args)),
            expected
        );
    }
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn invalid_number_bounds_and_negative_scale_are_rejected() {
    for args in ["0", "39", "0,2", "39,2"] {
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value Decimal @db.Number({args})\n}}"),
            "",
            "Precision must be between 1 and 38",
        );
    }
    invalid(
        PROVIDER,
        "model Item {\n id Int @id\n value Decimal @db.Number(10,1001)\n}",
        "",
        "Scale must be between 0 and 1000",
    );
    invalid(
        PROVIDER,
        "model Item {\n id Int @id\n value Decimal @db.Number(10,-1)\n}",
        "",
        "Negative NUMBER scale is not supported",
    );
    invalid(
        PROVIDER,
        "model Item {\n id Int @id\n value Decimal @db.Number(1,2,3)\n}",
        "",
        "optional arguments",
    );
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn optional_char_and_float_bounds() {
    for name in ["Char", "VarChar2", "NChar", "NVarChar2"] {
        valid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n a String @db.{name}\n b String @db.{name}(10485760)\n}}"),
            "",
        );
        for length in [0, 10485761] {
            invalid(
                PROVIDER,
                &format!("model Item {{\n id Int @id\n value String @db.{name}({length})\n}}"),
                "",
                "Length must be between 1 and 10,485,760",
            );
        }
    }
    valid(PROVIDER, "model Item {\n id Int @id\n value Float @db.Float(53)\n}", "");
    for precision in [0, 54] {
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value Float @db.Float({precision})\n}}"),
            "",
            "Precision must be between 1 and 53",
        );
    }
}
#[cfg(feature = "kingbase-oracle")]
#[test]
fn json_and_xml_cannot_be_index_or_primary_keys() {
    for native in ["Json", "Xml"] {
        let scalar = if native == "Json" { "Json" } else { "String @db.Xml" };
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value {scalar}\n @@index([value])\n}}"),
            "",
            "cannot define an index",
        );
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value {scalar} @unique\n}}"),
            "",
            "cannot be unique",
        );
        invalid(
            PROVIDER,
            &format!("model Item {{\n id {scalar} @id\n}}"),
            "",
            "cannot be used",
        );
    }
}

#[test]
fn additional_native_types_validate_v5_scalar_mappings() {
    for (field, native) in [
        ("fixed String @db.CharByte(8)", CharByte(8)),
        ("variable String @db.VarChar2Byte(8)", VarChar2Byte(8)),
        ("row String @db.RowId", RowId),
        ("universal String @db.URowId(4000)", URowId(Some(4000))),
        ("unbounded String @db.URowId", URowId(None)),
        ("integer Int @db.BinaryInteger", BinaryInteger),
    ] {
        valid(PROVIDER, &format!("model Item {{\n id Int @id\n {field}\n}}"), "");
        assert_eq!(
            KINGBASE_ORACLE.scalar_type_for_native_type(&NativeTypeInstance::new(native)),
            if native == BinaryInteger {
                ScalarType::Int
            } else {
                ScalarType::String
            }
        );
    }
    for name in ["CharByte", "VarChar2Byte", "URowId"] {
        for length in [1, 10_485_760] {
            valid(
                PROVIDER,
                &format!("model Item {{\n id Int @id\n value String @db.{name}({length})\n}}"),
                "",
            );
        }
    }
}

#[test]
fn additional_native_type_lengths_are_checked() {
    for name in ["CharByte", "VarChar2Byte", "URowId"] {
        for length in [0, 10_485_761] {
            invalid(
                PROVIDER,
                &format!("model Item {{\n id Int @id\n value String @db.{name}({length})\n}}"),
                "",
                "Length must be between 1 and 10,485,760.",
            );
        }
    }
}

#[test]
fn additional_native_types_reject_missing_arguments_and_wrong_scalar_types() {
    for field in [
        "value String @db.CharByte",
        "value String @db.VarChar2Byte",
        "value String @db.RowId(1)",
        "value String @db.URowId(1, 2)",
        "value Int @db.BinaryInteger(1)",
        "value Int @db.RowId",
        "value Int @db.URowId",
        "value Int @db.CharByte(8)",
        "value Int @db.VarChar2Byte(8)",
        "value String @db.BinaryInteger",
    ] {
        parse_unwrap_err(&format!("datasource db {{\n provider = \"{PROVIDER}\"\n url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Item {{\n id Int @id\n {field}\n}}"));
    }
}

#[test]
fn decimal_alias_uses_number_arguments_and_canonical_native_type() {
    for args in [
        vec![],
        vec!["10"],
        vec!["10", "0"],
        vec!["12", "4"],
        vec!["2", "3"],
        vec!["38", "1000"],
    ] {
        let declaration = if args.is_empty() {
            "Decimal".to_owned()
        } else {
            format!("Decimal({})", args.join(","))
        };
        valid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value Decimal @db.{declaration}\n}}"),
            "",
        );
        let alias = native_type(KINGBASE_ORACLE, "Decimal", &args);
        let number = native_type(KINGBASE_ORACLE, "Number", &args);
        assert_eq!(
            alias.downcast_ref::<KingbaseOracleType>(),
            number.downcast_ref::<KingbaseOracleType>()
        );
        assert_eq!(KINGBASE_ORACLE.native_type_to_parts(&alias).0, "Number");
    }
}

#[test]
fn decimal_alias_reuses_number_validation_and_rejects_incompatible_fields() {
    for args in ["0", "39", "0,2", "39,2"] {
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value Decimal @db.Decimal({args})\n}}"),
            "",
            "Precision must be between 1 and 38",
        );
    }
    for (native, error) in [
        ("Decimal(10,1001)", "Scale must be between 0 and 1000"),
        ("Decimal(10,-1)", "Negative NUMBER scale is not supported"),
        ("Decimal(1,2,3)", "optional arguments"),
    ] {
        invalid(
            PROVIDER,
            &format!("model Item {{\n id Int @id\n value Decimal @db.{native}\n}}"),
            "",
            error,
        );
    }
    invalid(
        PROVIDER,
        "model Item {\n id Int @id\n value String @db.Decimal(10,2)\n}",
        "",
        "not compatible with declared field type String",
    );
}

#[test]
fn issue_41_positive_number_scale_requires_a_fractional_scalar() {
    for (scalar, native) in [("Int", "Number(12,2)"), ("BigInt", "Number(18,2)")] {
        let schema = format!("datasource db {{\n provider = \"kingbase-oracle\"\n url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Item {{\n id Int @id\n value {scalar} @db.{native}\n}}");
        let error = parse_unwrap_err(&schema);
        assert!(error.contains("Use Decimal"), "{error}");
    }
    for (scalar, native) in [
        ("Int", "Number(12,0)"),
        ("BigInt", "Number(18,0)"),
        ("Decimal", "Number(12,2)"),
    ] {
        assert_valid(&format!("datasource db {{\n provider = \"kingbase-oracle\"\n url = \"kingbase-oracle://localhost/prisma\"\n}}\nmodel Item {{\n id Int @id\n value {scalar} @db.{native}\n}}"));
    }
}
