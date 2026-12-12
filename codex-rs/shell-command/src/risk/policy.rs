//! boa-codex (classifier): turns the findings into a verdict and reasons. Filled in by
//! classifier task 05.

use super::RiskAssessment;
use super::RiskLevel;
use super::network::NetworkFindings;
use super::writes::WriteTarget;

/// The verdict for the findings of one command. Stub until classifier task 05.
pub fn combine(_network: &NetworkFindings, _writes: &[WriteTarget]) -> RiskAssessment {
    RiskAssessment {
        level: RiskLevel::Yellow,
        reasons: vec!["not analysed yet".to_string()],
        summary: None,
    }
}
