//! Profile tiering (FR-4, safety table).
//!
//! Derives the per-profile tool set: which tools are kept, which are excluded,
//! and which kept tools require a human-in-the-loop gate.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::safety::SafetyProfile;
use crate::safety::category::{Category, classify_tool};
use crate::safety::regions::{Access, ProtectedRegions, parse_address};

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

/// Whether a write to the given args touches a protected/unknown region (FR-4.6).
///
/// Returns `true` (intercept) when there is no address, when any byte of the
/// written range is protected, or when any byte is unknown (M1 has no probe).
pub fn is_sensitive_write(args: &Value, regions: &ProtectedRegions) -> bool {
    let Some(addr) = args.get("address").and_then(parse_address) else {
        return true;
    };
    let size = write_size_bytes(args);
    let last = match addr.checked_add(size.saturating_sub(1)) {
        Some(v) => v,
        None => return true,
    };

    let mut cur = addr;
    loop {
        if !matches!(regions.access_of(cur), Some(Access::Rw)) {
            return true;
        }
        if cur == last {
            break;
        }
        cur = cur.saturating_add(1);
    }
    false
}

/// Derive write width in bytes (FR-4.6): `type` bits first, then `data` length.
fn write_size_bytes(args: &Value) -> u64 {
    if let Some(ty) = args.get("type") {
        let bits = match ty {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse::<u64>().ok(),
            _ => None,
        };
        if let Some(bits) = bits {
            return match bits {
                8 => 1,
                16 => 2,
                64 => 8,
                _ => 4,
            };
        }
    }
    if let Some(Value::String(data)) = args.get("data") {
        let hex_len = data.chars().filter(|c| c.is_ascii_hexdigit()).count() as u64;
        return (hex_len / 2).max(1);
    }
    4
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Vec<String> {
        [
            "read_memory",
            "get_state",
            "set_breakpoint",
            "break_",
            "go",
            "step",
            "write_register",
            "write_memory_typed",
            "run_command",
            "unknown_x",
            "load_per_file",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }

    #[test]
    fn readonly_keeps_reads_only() {
        let r = apply_profile(
            &tools(),
            &SafetyProfile::Readonly,
            &ProtectedRegions::defaults(),
        );
        assert!(r.kept.contains(&"read_memory".into()));
        assert!(r.kept.contains(&"get_state".into()));
        assert!(!r.kept.contains(&"set_breakpoint".into()));
        assert!(!r.kept.contains(&"break_".into()));
        assert!(!r.kept.contains(&"write_register".into()));
        assert!(!r.kept.contains(&"unknown_x".into()));
    }

    #[test]
    fn control_keeps_exec_breakpoint_gates_highrisk() {
        let r = apply_profile(
            &tools(),
            &SafetyProfile::Control,
            &ProtectedRegions::defaults(),
        );
        assert!(r.kept.contains(&"set_breakpoint".into()));
        assert!(r.kept.contains(&"break_".into()));
        assert!(r.kept.contains(&"step".into()));
        assert!(!r.kept.contains(&"write_register".into())); // write excluded in control
        assert_eq!(r.interrupt.get("go").unwrap().when, GateWhen::Always);
        assert!(!r.interrupt.contains_key("step")); // low-risk step not gated
    }

    #[test]
    fn full_keeps_writes_with_address_gate() {
        let r = apply_profile(
            &tools(),
            &SafetyProfile::Full,
            &ProtectedRegions::defaults(),
        );
        assert!(r.kept.contains(&"write_register".into()));
        assert!(r.kept.contains(&"unknown_x".into())); // unknown kept+gate in full
        assert!(r.interrupt.contains_key("unknown_x"));
        assert_eq!(
            r.interrupt.get("write_memory_typed").unwrap().when,
            GateWhen::AddressBearing
        );
        assert_eq!(
            r.interrupt.get("write_register").unwrap().when,
            GateWhen::Always
        );
    }

    #[test]
    fn sensitive_write_address_gate() {
        let reg = ProtectedRegions::defaults();
        assert!(is_sensitive_write(
            &json!({"address":"D:0x08000000","type":"32"}),
            &reg
        )); // flash
        assert!(!is_sensitive_write(
            &json!({"address":"D:0x20000000","type":"32"}),
            &reg
        )); // sram
        assert!(is_sensitive_write(
            &json!({"address":"D:0x2001FFFE","type":"64"}),
            &reg
        )); // tail write crosses out of sram
        assert!(is_sensitive_write(&json!({"symbol":"foo"}), &reg)); // no address -> intercept
    }
}
