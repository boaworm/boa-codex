mod common;

use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;

// Exercise one helper request with multiple roots, including the response budget before IPC.
#[tokio::test]
async fn v2_helper_batches_roots_and_bounds_its_response() -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;

    let workspace = tempfile::tempdir()?;
    let mut locations = Vec::new();
    // Five individually valid configs exceed the shared 4 MiB response budget.
    let config = serde_json::to_string(&serde_json::json!({"padding": "x".repeat(900 * 1024)}))?;
    for index in 0..5 {
        let root = workspace.path().join(format!("plugin-{index}"));
        write_file(
            &root.join(".codex-plugin/plugin.json"),
            r#"{"name":"demo"}"#,
        )?;
        write_file(&root.join(".mcp.json"), &config)?;
        write_file(
            &root.join("skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Deploy.\n---\n",
        )?;
        locations.push(serde_json::json!({
            "root": PathUri::from_host_native_path(root)?,
            "plugin": {
                "id": format!("plugin-{index}@test"),
                "version": "local",
                "remote_plugin_id": null,
            },
        }));
    }
    let small_root = workspace.path().join("plugin-small");
    write_file(
        &small_root.join(".codex-plugin/plugin.json"),
        r#"{"name":"small"}"#,
    )?;
    write_file(
        &small_root.join("skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy.\n---\n",
    )?;
    locations.push(serde_json::json!({
        "root": PathUri::from_host_native_path(small_root)?,
        "plugin": {
            "id": "plugin-small@test",
            "version": "local",
            "remote_plugin_id": null,
        },
    }));
    let request = serde_json::json!({
        "operation": "capabilities/loadDiscoveries",
        "params": {"locations": locations, "warnings": []},
    });
    let (helper_binary, _) = common::current_test_binary_helper_paths()?;
    let mut child = tokio::process::Command::new(helper_binary)
        .arg(codex_exec_server::CODEX_FS_HELPER_ARG1)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("helper stdin missing"))?;
    stdin.write_all(format!("{request}\n").as_bytes()).await?;
    drop(stdin);
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(/*secs*/ 30),
        child.wait_with_output(),
    )
    .await??;
    assert!(
        output.status.success(),
        "helper failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let wire: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(wire["status"], "ok", "helper response: {wire}");
    assert_eq!(wire["payload"]["operation"], "capabilities/loadDiscoveries");
    let response: codex_exec_server_protocol::DiscoverV2CapabilitiesResponse =
        serde_json::from_value(wire["payload"]["response"].clone())?;
    assert_eq!(
        response
            .plugins
            .iter()
            .map(|plugin| plugin.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "plugin-0@test",
            "plugin-1@test",
            "plugin-2@test",
            "plugin-3@test",
            "plugin-small@test",
        ],
    );
    assert!(
        response
            .plugins
            .iter()
            .all(|plugin| plugin.skills.len() == 1)
    );
    assert_eq!(
        response.warnings,
        vec!["capability discovery size limit reached"]
    );
    assert!(serde_json::to_vec(&response)?.len() <= 4 * 1024 * 1024);
    Ok(())
}

fn write_file(path: &std::path::Path, contents: &str) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("test file should have a parent"))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(path, contents)?;
    Ok(())
}
