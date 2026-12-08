
use codex_connectors::apps_config_from_layer_stack;

use codex_config::ConfigRequirements;
use codex_config::types::ApprovalsReviewer;
use codex_mcp::CODEX_APPS_MCP_SERVER_NAME;

#[expect(clippy::too_many_arguments)]
pub(crate) fn mcp_approvals_reviewer_from_layers(
    config_layer_stack: &codex_config::ConfigLayerStack,
    requirements: &ConfigRequirements,
    default_reviewer: ApprovalsReviewer,
    model: Option<&str>,
    server_name: &str,
    connector_id: Option<&str>,
    link_id: Option<&str>,
    tool: Option<(&str, Option<&str>)>,
) -> ApprovalsReviewer {
    if model.is_some_and(|model| requirements.auto_review_required_for_model(model)) {
        return ApprovalsReviewer::AutoReview;
    }

    let app_reviewer = if server_name == CODEX_APPS_MCP_SERVER_NAME {
        apps_config_from_layer_stack(config_layer_stack).and_then(|apps_config| {
            let app = connector_id.and_then(|connector_id| apps_config.apps.get(connector_id));
            tool.and_then(|(name, title)| app?.tools.as_ref()?.for_tool(name, title))
                .and_then(|tool| tool.approvals_reviewer)
                .or_else(|| {
                    link_id
                        .and_then(|link_id| app?.links.as_ref()?.links.get(link_id))
                        .and_then(|link| link.approvals_reviewer)
                })
                .or_else(|| app.and_then(|app| app.approvals_reviewer))
                .or_else(|| {
                    apps_config
                        .default
                        .and_then(|defaults| defaults.approvals_reviewer)
                })
        })
    } else {
        None
    };

    if let Some(reviewer) = app_reviewer
        && requirements.approvals_reviewer.can_set(&reviewer).is_ok()
    {
        return reviewer;
    }

    if requirements
        .approvals_reviewer
        .can_set(&default_reviewer)
        .is_ok()
    {
        default_reviewer
    } else {
        requirements.approvals_reviewer.value()
    }
}

#[cfg(test)]
#[path = "connectors_tests.rs"]
mod tests;
