//! Verify Reserve recovery through accepted usage reads and the task settings RPC.

use codex_app_server_protocol::GetAccountRateLimitsResponse;
use serde_json::json;

pub(super) fn reserve_response() -> GetAccountRateLimitsResponse {
    serde_json::from_value(json!({
        "accountId": "workspace-a", "ordinaryUsageAllowed": false,
        "rateLimits": {"limitId": "codex", "primary": {"usedPercent": 100}},
        "rateLimitsByLimitId": {"base_model_inference": {
            "limitId": "base_model_inference", "limitName": "gpt-reserve",
            "primary": {"usedPercent": 48, "windowDurationMins": 10080}
        }},
        "rateLimitUpsell": {
            "banner_type": "luna_reserve", "presentation": "dismissible",
            "title": "You’re now using Luna, a faster model for simpler tasks.",
            "description": "Add credits or upgrade to continue using the most advanced models.",
            "ctas": [{"action": "add_credits", "label": "Add credits"}]
        }
    }))
    .unwrap()
}

