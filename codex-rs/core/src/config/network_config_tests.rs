//! Covers policy presence and the environment-only configuration projection.

use super::*;
use codex_config::RequirementSource;
use codex_network_proxy::NetworkProxyConstraints;
use codex_network_proxy::build_config_state;
use pretty_assertions::assert_eq;

#[test]
fn environment_policy_presence_keeps_selected_and_managed_denials() {
    let mut configured_proxy = NetworkProxyConfig::default();
    configured_proxy.set_denied_domains(vec!["blocked.example".to_string()]);
    let expected = EnvironmentNetworkPolicy::from_config(
        &configured_proxy,
        /*managed_allowed_domains_only*/ false,
    );
    for (has_selected_policy, requirements, has_policy) in [
        (false, None, false),
        (true, None, true),
        (
            false,
            Some(NetworkConstraints {
                enabled: Some(false),
                ..Default::default()
            }),
            true,
        ),
    ] {
        let actual = PreparedNetworkConfig {
            configured_proxy: configured_proxy.clone(),
            // The confinement is covered by its own test below.
            confinement_active: false,
        }
        .build_environment_policy(
            requirements.map(|value| Sourced::new(value, RequirementSource::Unknown)),
            &PermissionProfile::read_only(),
            has_selected_policy,
        )
        .unwrap();
        assert_eq!(actual, has_policy.then(|| expected.clone()));
    }
}

#[test]
fn attachment_projection_preserves_policy_and_drops_listener_addresses() {
    for executor_os in [
        Platform::Linux,
        Platform::Macos,
        Platform::Windows,
        Platform::Unknown,
    ] {
        for (raw, windows_only) in [
            ("", false),
            (
                r#"
enabled = false
allow_upstream_proxy = false
dangerously_allow_all_unix_sockets = false
allow_local_binding = false
[domains]
'allowed.example' = 'allow'
'blocked.example' = 'deny'
[unix_sockets]
'/tmp/allowed.sock' = 'allow'
'/tmp/blocked.sock' = 'deny'
'relative.sock' = 'deny'
'~/blocked.sock' = 'deny'
'C:\blocked.sock' = 'deny'
"#,
                false,
            ),
            (
                r#"[unix_sockets]
'C:\allowed.sock' = 'allow'
'\\server\share\allowed.sock' = 'allow'
"#,
                true,
            ),
        ] {
            let expected: NetworkToml = toml::from_str(raw).unwrap();
            let accepted =
                !windows_only || matches!(executor_os, Platform::Windows | Platform::Unknown);
            assert_eq!(
                build_config_state(
                    expected.to_network_proxy_config(),
                    NetworkProxyConstraints::default(),
                    executor_os,
                )
                .is_ok(),
                accepted,
                "native validation: {executor_os:?}, {raw}"
            );
            assert_eq!(
                validate_environment_network_policy(
                    &EnvironmentNetworkPolicy::from_config(
                        &expected.to_network_proxy_config(),
                        /*managed_allowed_domains_only*/ false,
                    ),
                    &PermissionProfile::read_only(),
                    executor_os,
                )
                .is_ok(),
                accepted,
                "environment validation: {executor_os:?}, {raw}"
            );
            let network = NetworkToml {
                proxy_url: Some("not a listener URL".to_string()),
                socks_url: Some("socks5://127.0.0.1:1080".to_string()),
                ..expected.clone()
            };
            assert_eq!(
                project_environment_profile_network(Some(network)),
                Ok(Some(expected)),
                "projection: {executor_os:?}, {raw}"
            );
        }
        assert_eq!(
            project_environment_profile_network(/*network*/ None),
            Ok(None)
        );
    }
}

#[test]
fn attachment_projection_rejects_unsupported_restrictions_and_defers_policy_validation() {
    for raw in [
        "mode = 'full'",
        "mode = 'limited'",
        r#"
[mitm.actions.redact]
strip_request_headers = ['Authorization']
[mitm.hooks.api]
host = 'api.example'
methods = ['GET']
path_prefixes = ['/']
action = ['redact']
"#,
    ] {
        let network: NetworkToml = toml::from_str(raw).unwrap();
        assert_eq!(
            project_environment_profile_network(Some(network)),
            Err(EnvironmentNetworkConfigError),
            "{raw}"
        );
    }

    for raw in [
        "[unix_sockets]\n'relative.sock' = 'allow'",
        "[unix_sockets]\n'~/allowed.sock' = 'allow'",
        "[unix_sockets]\n\"/tmp/\\u0000allowed.sock\" = 'allow'",
        "[domains]\n'api[12].example' = 'allow'",
    ] {
        let network: NetworkToml = toml::from_str(raw).unwrap();
        let projected = project_environment_profile_network(Some(network.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(projected, network);
        let configured_proxy = projected.to_network_proxy_config();
        assert!(
            PreparedNetworkConfig {
                configured_proxy: configured_proxy.clone(),
                confinement_active: false,
            }
            .build(/*requirements*/ None, &PermissionProfile::read_only())
            .expect("a disabled unmanaged profile can load unused selectors")
            .is_none()
        );
        let policy = EnvironmentNetworkPolicy::from_config(
            &configured_proxy,
            /*managed_allowed_domains_only*/ false,
        );
        assert_eq!(
            validate_environment_network_policy(
                &policy,
                &PermissionProfile::read_only(),
                Platform::Unknown,
            ),
            Err(EnvironmentNetworkConfigError),
            "{raw}"
        );

        // Managed requirements replace the invalid Allow entries before validation.
        let policy = PreparedNetworkConfig {
            configured_proxy,
            confinement_active: false,
        }
        .build_environment_policy(
            Some(Sourced::new(
                NetworkConstraints {
                    enabled: Some(true),
                    managed_allowed_domains_only: Some(true),
                    unix_sockets: Some(Default::default()),
                    ..Default::default()
                },
                RequirementSource::Unknown,
            )),
            &PermissionProfile::read_only(),
            /*has_selected_policy*/ true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            policy,
            EnvironmentNetworkPolicy::from_config(
                &NetworkProxyConfig {
                    enabled: true,
                    unix_sockets: Some(Default::default()),
                    ..Default::default()
                },
                /*managed_allowed_domains_only*/ true,
            )
        );
        assert_eq!(
            validate_environment_network_policy(
                &policy,
                &PermissionProfile::read_only(),
                Platform::Unknown,
            ),
            Ok(()),
            "{raw}"
        );
    }
}

/// The loopback proxy is a session-wide network path that the per-command network gate does
/// not control, so while the cwd confinement is active neither the configured proxy nor a
/// managed requirement may switch it on.
#[test]
fn confinement_drops_every_proxy_switch() {
    for configured_enabled in [false, true] {
        for requirements in [None, Some(true)] {
            let configured_proxy = NetworkProxyConfig {
                enabled: configured_enabled,
                ..Default::default()
            };
            let profile = &PermissionProfile::workspace_write();
            let unconfined = PreparedNetworkConfig {
                configured_proxy: configured_proxy.clone(),
                confinement_active: false,
            }
            .build(
                requirements.map(|enabled| {
                    Sourced::new(
                        NetworkConstraints {
                            enabled: Some(enabled),
                            ..Default::default()
                        },
                        RequirementSource::Unknown,
                    )
                }),
                profile,
            )
            .unwrap();
            let confined = PreparedNetworkConfig {
                configured_proxy,
                confinement_active: true,
            }
            .build(
                requirements.map(|enabled| {
                    Sourced::new(
                        NetworkConstraints {
                            enabled: Some(enabled),
                            ..Default::default()
                        },
                        RequirementSource::Unknown,
                    )
                }),
                profile,
            )
            .unwrap();
            // Without requirements the spec is only present while it is enabled, so compare
            // the switch itself rather than the option.
            let enabled = |spec: Option<NetworkProxySpec>| spec.is_some_and(|spec| spec.enabled());
            assert_eq!(
                enabled(unconfined),
                configured_enabled || requirements == Some(true),
                "control: configured {configured_enabled}, requirements {requirements:?}"
            );
            assert!(
                !enabled(confined),
                "configured {configured_enabled}, requirements {requirements:?}"
            );
        }
    }
}
