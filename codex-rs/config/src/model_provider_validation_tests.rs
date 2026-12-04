//! Local patch (M1.10 item 6): `[model_providers.<id>]` may not resurrect a removed built-in
//! provider, by id or by display name.

use super::ConfigToml;

#[test]
fn retired_builtin_provider_ids_are_rejected() {
    for id in ["openai", "amazon-bedrock", "amazon-bedrock-runtime", "gcp"] {
        let error = toml::from_str::<ConfigToml>(&format!(
            r#"
[model_providers.{id}]
name = "My endpoint"
base_url = "http://127.0.0.1:8000/v1"
"#
        ))
        .expect_err("retired built-in provider ids must be rejected");
        let message = error.to_string();

        assert!(
            message.contains("retired built-in provider IDs")
                && message.contains(&format!("`{id}`")),
            "unexpected error for `{id}`: {message}"
        );
    }
}

#[test]
fn reserved_provider_names_are_rejected() {
    for name in [
        "OpenAI",
        "Amazon Bedrock",
        "Amazon Bedrock Runtime",
        "Google Cloud Vertex AI",
    ] {
        let error = toml::from_str::<ConfigToml>(&format!(
            r#"
[model_providers.corp]
name = "{name}"
base_url = "http://127.0.0.1:8000/v1"
"#
        ))
        .expect_err("reserved display names must be rejected");
        let message = error.to_string();

        assert!(
            message.contains("is reserved for a removed built-in provider")
                && message.contains(name),
            "unexpected error for `{name}`: {message}"
        );
    }
}

#[test]
fn custom_provider_rejects_aws_auth() {
    let error = toml::from_str::<ConfigToml>(
        r#"
[model_providers.custom]
name = "Custom"

[model_providers.custom.aws]
region = "us-west-2"
"#,
    )
    .expect_err("custom providers must not accept AWS auth");

    assert!(
        error
            .to_string()
            .contains("provider aws is no longer supported"),
        "{error}"
    );
}
