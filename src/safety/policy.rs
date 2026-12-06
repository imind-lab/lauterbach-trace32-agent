//! Tool policy adapter (M3 Task 4): tiered safety profile as an adk `ToolPolicy`.
//!
//! Bridges the M1 tiering tables ([`crate::safety::tiering`]) to adk's governed
//! tool-call path. adk API facts (probed from `adk-core-3.0.0/src/policy.rs`):
//! - trait `ToolPolicy: Debug + Send + Sync`, `async fn evaluate(&self, request: &ToolPolicyRequest) -> PolicyDecision` (async_trait);
//! - `ToolPolicyRequest { tool_name: String, args: serde_json::Value, .. }`, built via `ToolPolicyRequest::new(name, args)`;
//! - `PolicyDecision { Allow, Deny{reason}, RequireApproval{reason} }`.
//!
//! re-exported at `adk::*` (not `adk::tool::*`).

use crate::adk::async_trait;
use crate::adk::{PolicyDecision, ToolPolicy, ToolPolicyRequest};

use crate::safety::SafetyProfile;
use crate::safety::category::{Category, classify_tool};
use crate::safety::regions::ProtectedRegions;
use crate::safety::tiering::{GateWhen, apply_profile, is_sensitive_write};

/// Tiered tool policy: derives allow/deny/approval from the safety profile.
#[derive(Debug)]
pub struct TierPolicy {
    pub profile: SafetyProfile,
    pub regions: ProtectedRegions,
}

impl TierPolicy {
    pub fn new(profile: SafetyProfile, regions: ProtectedRegions) -> Self {
        TierPolicy { profile, regions }
    }
}

#[async_trait]
impl ToolPolicy for TierPolicy {
    async fn evaluate(&self, req: &ToolPolicyRequest) -> PolicyDecision {
        // 1. Unknown tools are denied in every profile: classification table is the
        //    single source of truth and new tools must fail closed (CLAUDE.md).
        if matches!(classify_tool(&req.tool_name, None), Category::Unknown) {
            return PolicyDecision::deny("未知工具，已拒绝（fail-closed）");
        }
        // 2. Delegate allowed/denied/gated sets to the M1 tiering table.
        let tier = apply_profile(
            std::slice::from_ref(&req.tool_name),
            &self.profile,
            &self.regions,
        );
        if tier.excluded.contains(&req.tool_name) {
            return PolicyDecision::deny(format!(
                "{} 档位不允许调用「{}」",
                self.profile, req.tool_name
            ));
        }
        if let Some(gate) = tier.interrupt.get(&req.tool_name) {
            return match gate.when {
                GateWhen::Always => PolicyDecision::require_approval(format!(
                    "「{}」需要人工审批（{} 档位）",
                    req.tool_name, self.profile
                )),
                GateWhen::AddressBearing => {
                    if is_sensitive_write(&req.args, &self.regions) {
                        PolicyDecision::require_approval(format!(
                            "「{}」写入受保护/未知地址，需要人工审批",
                            req.tool_name
                        ))
                    } else {
                        PolicyDecision::Allow
                    }
                }
            };
        }
        PolicyDecision::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn req(name: &str, args: &Value) -> ToolPolicyRequest {
        ToolPolicyRequest::new(name.to_string(), args.clone())
    }

    #[tokio::test]
    async fn readonly_denies_exec_and_write() {
        let p = TierPolicy::new(SafetyProfile::Readonly, ProtectedRegions::defaults());
        let d = p.evaluate(&req("go", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Deny { .. }));
        let d = p.evaluate(&req("write_register", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Deny { .. }));
        let d = p.evaluate(&req("set_breakpoint", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Deny { .. }));
        let d = p.evaluate(&req("get_state", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Allow));
    }

    #[tokio::test]
    async fn unknown_tool_fail_closed() {
        let p = TierPolicy::new(SafetyProfile::Full, ProtectedRegions::defaults());
        let d = p.evaluate(&req("totally_unknown_x", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Deny { .. }));
    }

    #[tokio::test]
    async fn full_profile_write_into_protected_requires_approval() {
        let p = TierPolicy::new(SafetyProfile::Full, ProtectedRegions::defaults());
        // flash 保护区命中 → RequireApproval；sram 放行 → Allow
        let d = p
            .evaluate(&req(
                "write_memory_typed",
                &json!({"address": "D:0x08000000", "type": 32}),
            ))
            .await;
        assert!(matches!(d, PolicyDecision::RequireApproval { .. }));
        let d = p
            .evaluate(&req(
                "write_memory_typed",
                &json!({"address": "D:0x20000000", "type": 32}),
            ))
            .await;
        assert!(matches!(d, PolicyDecision::Allow));
        // 无地址 → RequireApproval（AddressBearing 语义）
        let d = p
            .evaluate(&req("write_memory_typed", &json!({"symbol": "foo"})))
            .await;
        assert!(matches!(d, PolicyDecision::RequireApproval { .. }));
    }

    #[tokio::test]
    async fn full_gates_register_writes_and_exec() {
        let p = TierPolicy::new(SafetyProfile::Full, ProtectedRegions::defaults());
        // write_register 是 generic gate（Always）→ 必须审批
        let d = p
            .evaluate(&req("write_register", &json!({"register": "R0"})))
            .await;
        assert!(matches!(d, PolicyDecision::RequireApproval { .. }));
        // go/run_until 在任何写档位都要确认
        let d = p.evaluate(&req("go", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::RequireApproval { .. }));
    }

    #[tokio::test]
    async fn control_gates_exec_via_approval() {
        let p = TierPolicy::new(SafetyProfile::Control, ProtectedRegions::defaults());
        let d = p.evaluate(&req("go", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::RequireApproval { .. })); // EXEC_GATED
        let d = p.evaluate(&req("step", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Allow));
        // 写类在 control 被排除 → Deny
        let d = p.evaluate(&req("write_register", &json!({}))).await;
        assert!(matches!(d, PolicyDecision::Deny { .. }));
    }

    #[tokio::test]
    async fn deny_messages_are_actionable() {
        let p = TierPolicy::new(SafetyProfile::Readonly, ProtectedRegions::defaults());
        let PolicyDecision::Deny { reason } = p.evaluate(&req("go", &json!({}))).await else {
            panic!("expected Deny");
        };
        assert!(
            reason.contains("readonly") && reason.contains("go"),
            "reason: {reason}"
        );
    }
}
