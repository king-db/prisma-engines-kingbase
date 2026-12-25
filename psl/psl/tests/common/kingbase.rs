use psl::{
    datamodel_connector::Connector,
    diagnostics::{Diagnostics, Span},
};

pub(crate) fn schema(provider: &str, body: &str, datasource: &str) -> String {
    format!(
        r#"
        datasource db {{
          provider = "{provider}"
          url = "{provider}://localhost:54321/prisma"
          {datasource}
        }}
        generator client {{
          provider = "prisma-client-js"
          previewFeatures = ["multiSchema", "fullTextIndex", "fullTextSearch", "relationJoins"]
        }}
        {body}
        "#
    )
}

#[track_caller]
pub(crate) fn valid(provider: &str, body: &str, datasource: &str) -> psl::ValidatedSchema {
    psl::parse_schema(schema(provider, body, datasource)).unwrap()
}

#[track_caller]
pub(crate) fn invalid(provider: &str, body: &str, datasource: &str, expected: &str) {
    let source = schema(provider, body, datasource);
    let result = psl::validate(source.into());
    let errors: Vec<_> = result
        .diagnostics
        .errors()
        .iter()
        .map(|error| error.message())
        .collect();
    assert!(
        errors.iter().any(|error| error.contains(expected)),
        "Expected {expected:?}, got {errors:?}"
    );
}

#[track_caller]
pub(crate) fn native_type(
    connector: &dyn Connector,
    name: &str,
    args: &[&str],
) -> psl::datamodel_connector::NativeTypeInstance {
    let mut diagnostics = Diagnostics::new();
    let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
    let native = connector.parse_native_type(name, &args, Span::empty(), &mut diagnostics);
    assert!(diagnostics.errors().is_empty(), "{:?}", diagnostics.errors());
    native.unwrap()
}
