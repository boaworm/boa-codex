//! Subscription labels for TUI surfaces, preserving status-specific plan detail.

use codex_protocol::account::PlanType;
use codex_protocol::auth::KnownPlan;

pub(crate) enum SubscriptionDisplay {
    Status,
}

impl SubscriptionDisplay {
    pub(crate) fn label(&self, plan: PlanType) -> &'static str {
        match (plan, self) {
            (PlanType::Free, _) => "Free",
            (PlanType::Go, _) => "Go",
            (PlanType::Plus, _) => "Plus",
            (PlanType::Pro, _) => "Pro 200",
            (PlanType::ProLite, _) => "Pro 100",
            (PlanType::ProMax, _) => "Pro 500",
            (PlanType::Team | PlanType::SelfServeBusinessUsageBased, _) => "Business",
            (PlanType::Business, Self::Status) => "Enterprise",
            (PlanType::SelfServeBusinessProLite, Self::Status) => "Business Premium",
            (PlanType::EnterpriseCbpAutomation, Self::Status) => "Enterprise (Automation)",
            (PlanType::Enterprise | PlanType::Ent26 | PlanType::EnterpriseCbpUsageBased, _) => {
                "Enterprise"
            }
            (PlanType::Edu, Self::Status) => "Edu",
            (PlanType::EduPlus, Self::Status) => "Edu Plus",
            (PlanType::EduPro, Self::Status) => "Edu Pro",
            (PlanType::Sci, _) => KnownPlan::Sci.display_name(),
            (PlanType::SciPlus, _) => KnownPlan::SciPlus.display_name(),
            (PlanType::Unknown, Self::Status) => "Unknown",
        }
    }
}
