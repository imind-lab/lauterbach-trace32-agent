//! Profile tiering (FR-4, safety table).
//!
//! Derives the per-profile tool set: which tools are kept, which are excluded,
//! and which kept tools require a human-in-the-loop gate.
//!
//! Backend Modularization Task 4（源码行数门禁）：受保护区间的宽度/敏感判定搬到
//! [`write_gate`]，测试搬到 [`tests`]。**公开路径不变** ——
//! `crate::safety::tiering::{apply_profile, is_sensitive_write, GateWhen}` 等
//! 调用点（`safety/policy.rs`）一行都没改。

mod write_gate;

pub use write_gate::is_sensitive_write;

use std::collections::BTreeMap;

use crate::safety::SafetyProfile;
use crate::safety::category::{Category, classify_tool};
use crate::safety::regions::ProtectedRegions;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Edit,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateWhen {
    Always,
    AddressBearing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub allowed_decisions: Vec<Decision>,
    pub when: GateWhen,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierResult {
    pub kept: Vec<String>,
    pub excluded: Vec<String>,
    pub interrupt: BTreeMap<String, Gate>,
}

/// Address-sensitive write tools (FR-4.6).
const SENSITIVE_WRITE: &[&str] = &["write_memory_typed", "write_variable", "write_memory"];

/// Write-like periph tools that must be fail-closed (FR-4.4).
const PERIPH_WRITE: &[&str] = &["load_per_file", "set_practice_macro"];

/// Exec tools that always require a gate even in control/full (FR-4.3).
const EXEC_GATED: &[&str] = &["go", "run_until", "reset"];

fn generic_gate() -> Gate {
    Gate {
        allowed_decisions: vec![Decision::Approve, Decision::Edit, Decision::Reject],
        when: GateWhen::Always,
    }
}

fn address_gate() -> Gate {
    Gate {
        allowed_decisions: vec![Decision::Approve, Decision::Edit, Decision::Reject],
        when: GateWhen::AddressBearing,
    }
}

/// Apply a safety profile to the full tool list, producing the tiered result.
pub fn apply_profile(
    all_tools: &[String],
    profile: &SafetyProfile,
    _regions: &ProtectedRegions,
) -> TierResult {
    let mut kept = Vec::new();
    let mut excluded = Vec::new();
    let mut interrupt: BTreeMap<String, Gate> = BTreeMap::new();

    for name in all_tools {
        let category = classify_tool(name, None);
        match category {
            Category::Read | Category::Docs | Category::Connect => {
                kept.push(name.clone());
            }
            Category::Breakpoint => match profile {
                SafetyProfile::Readonly => excluded.push(name.clone()),
                SafetyProfile::Control | SafetyProfile::Full => kept.push(name.clone()),
            },
            Category::Exec => match profile {
                SafetyProfile::Readonly => excluded.push(name.clone()),
                SafetyProfile::Control | SafetyProfile::Full => {
                    if EXEC_GATED.contains(&name.as_str()) {
                        interrupt.insert(name.clone(), generic_gate());
                    }
                    kept.push(name.clone());
                }
            },
            Category::Write | Category::Practice => match profile {
                SafetyProfile::Readonly | SafetyProfile::Control => excluded.push(name.clone()),
                SafetyProfile::Full => {
                    if SENSITIVE_WRITE.contains(&name.as_str()) {
                        interrupt.insert(name.clone(), address_gate());
                    } else {
                        interrupt.insert(name.clone(), generic_gate());
                    }
                    kept.push(name.clone());
                }
            },
            Category::Periph => {
                if PERIPH_WRITE.contains(&name.as_str()) {
                    match profile {
                        SafetyProfile::Readonly | SafetyProfile::Control => {
                            excluded.push(name.clone())
                        }
                        SafetyProfile::Full => {
                            interrupt.insert(name.clone(), generic_gate());
                            kept.push(name.clone());
                        }
                    }
                } else {
                    // Read-only periph: kept in every profile, no gate.
                    kept.push(name.clone());
                }
            }
            // **裁决（2026-12-29 评审波 group 1）**：`Unknown` 在对外行为上只有
            // 一种 —— **所有档位硬拒**。`policy.rs:37` 先一步按分类表把
            // `Category::Unknown` 拒掉，所以这条 `full` 臂在生产路径上走不到。
            //
            // 这里保留 `full` 的 keep + gate，是因为 `apply_profile` 是**纯表**
            // 函数、不经 `TierPolicy`：单独调它（或将来有人不经 policy 直接用
            // 这张表）时，「表里有名字但档位置信度低」的工具仍应过审批而不是
            // 静默消失。**对外唯一事实来源是 policy 层的 Deny**，
            // `policy.rs::tests::unknown_tool_is_denied_not_gated_in_every_profile`
            // 钉的就是那条；本函数自己的 `full_keeps_unknown_x_gated_in_full`
            // 钉的是这张表的内部语义。两层不再互相矛盾：一个说「表怎么分」，
            // 一个说「对外放不放」。
            Category::Unknown => match profile {
                SafetyProfile::Readonly | SafetyProfile::Control => excluded.push(name.clone()),
                SafetyProfile::Full => {
                    interrupt.insert(name.clone(), generic_gate());
                    kept.push(name.clone());
                }
            },
        }
    }

    TierResult {
        kept,
        excluded,
        interrupt,
    }
}

#[cfg(test)]
mod tests;
