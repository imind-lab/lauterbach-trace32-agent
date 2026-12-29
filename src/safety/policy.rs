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

    /// **F3 的端到端证据**：`get_window_content` 在默认 readonly 档必须被拒。
    ///
    /// 改前它经 `get_` 前缀判成 Read → `readonly` 保留、无 gate、无审批，
    /// 于是模型可以无弹窗地跑任意 PRACTICE 代码（broker 的 `command` 参数）。
    #[tokio::test]
    async fn practice_tool_is_denied_under_readonly() {
        let p = TierPolicy::new(SafetyProfile::Readonly, ProtectedRegions::defaults());
        let d = p
            .evaluate(&req("get_window_content", &json!({"command": "Data.List"})))
            .await;
        assert!(
            matches!(d, PolicyDecision::Deny { .. }),
            "Practice 工具在 readonly 必须被拒，实得 {d:?}"
        );
    }

    /// F3 的另一半：合法 Practice 工具**不再**因为落 `Unknown` 而被硬拒。
    ///
    /// `policy.rs:37` 对 `Category::Unknown` 无档硬拒，所以改前
    /// `run_lua_script` / `run_skill_script` / `snoop_pc` /
    /// `stop_practice_script` 在任何档位都不可达 —— 包括 `full`。现在它们是
    /// Practice，`full` 下走 gate + 审批（不再是硬拒），readonly/control 下
    /// 仍被档位排除。
    #[tokio::test]
    async fn previously_unreachable_practice_tools_gate_under_full() {
        let p = TierPolicy::new(SafetyProfile::Full, ProtectedRegions::defaults());
        for name in [
            "run_lua_script",
            "run_skill_script",
            "snoop_pc",
            "stop_practice_script",
            "get_window_content",
        ] {
            let d = p.evaluate(&req(name, &json!({"command": "x"}))).await;
            assert!(
                matches!(d, PolicyDecision::RequireApproval { .. }),
                "{name} 在 full 应走审批（Practice gate），实得 {d:?}"
            );
        }
        // readonly 下仍被排除（Practice 不是只读类）。
        let ro = TierPolicy::new(SafetyProfile::Readonly, ProtectedRegions::defaults());
        let d = ro.evaluate(&req("run_lua_script", &json!({}))).await;
        assert!(
            matches!(d, PolicyDecision::Deny { .. }),
            "run_lua_script 在 readonly 应被档位排除，实得 {d:?}"
        );
    }

    /// **跨档矛盾的收尾**：`Category::Unknown` 在 `full` 下只有**一种**行为。
    ///
    /// 改前 `tiering.rs` 的 `Category::Unknown` 臂在 `full` 下 keep + gate，
    /// 而 `policy.rs:37` 先一步硬拒 —— 两条断言相反，两套测试都绿，
    /// tiering 那条臂在生产路径上永远走不到。现在裁决是**硬拒**（fail
    /// closed，CLAUDE.md：分类表是唯一事实来源，表里没有的新工具默认拒绝），
    /// `tiering.rs` 的 `full` 臂保留（它服务的是「表里有名字但档位置信度低」
    /// 的情形，且不再与 policy 相反 —— 见该处注释）。这条测试钉住对外行为：
    /// 未知工具在任何档位都是 Deny，不是 RequireApproval。
    #[tokio::test]
    async fn unknown_tool_is_denied_not_gated_in_every_profile() {
        for profile in [
            SafetyProfile::Readonly,
            SafetyProfile::Control,
            SafetyProfile::Full,
        ] {
            let p = TierPolicy::new(profile, ProtectedRegions::defaults());
            let d = p.evaluate(&req("totally_unknown_x", &json!({}))).await;
            assert!(
                matches!(d, PolicyDecision::Deny { .. }),
                "{profile} 下未知工具必须 Deny（不是 RequireApproval），实得 {d:?}"
            );
        }
    }
}
