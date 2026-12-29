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

/// Derive write width in bytes (FR-4.6).
///
/// `type` is the broker's **dtype string** for `write_memory_typed`
/// (`int8`/`uint8`/`int16`/`uint16`/`int32`/`uint32`/`int64`/`uint64`/`float`/
/// `double`; tool-spec.md §write_memory_typed). Widths match the broker's own
/// `Dtype::width` (`lauterbach-trace32-mcp` `src/util/typed.rs`): 1/1/2/2/4/4/
/// 4/8/8/8.
///
/// Fail-closed, twice over:
/// - a `type` that is not a known dtype (any spelling the broker would reject,
///   plus a bare numeric `type` that is not one of the bit widths below) is
///   treated as the **widest** possible write, 8 bytes, not as 4;
/// - no `type` and no `data` at all (`write_variable`'s shape) is likewise 8.
///
/// Rationale: under-checking the width lets the upper bytes of a write land in a
/// protected region with no approval, which is the only thing between the
/// `full` profile and a protected write. Over-checking costs an extra approval
/// dialog on a shape that does not exist in practice.
///
/// A numeric `type` is still honored, because the e2e suite and existing
/// fixtures pass bit counts (`"type": 32`); those bit widths map as before, and
/// any *other* number falls through to the 8-byte fail-closed width.
fn write_size_bytes(args: &Value) -> u64 {
    const WIDEST: u64 = 8;
    if let Some(ty) = args.get("type") {
        if let Some(s) = ty.as_str() {
            // dtype 名（大小写按 broker 原样：全小写）。
            if let Some(w) = dtype_width(s) {
                return w;
            }
        }
        // 数值位宽路径（旧调用方 / e2e fixtures）。
        if let Some(bits) = ty.as_u64() {
            return match bits {
                8 => 1,
                16 => 2,
                32 => 4,
                64 => 8,
                _ => WIDEST,
            };
        }
        // 其他形状（对象/数组/null/bool）：认不出，按最宽算。
        return WIDEST;
    }
    if let Some(Value::String(data)) = args.get("data") {
        let hex_len = data.chars().filter(|c| c.is_ascii_hexdigit()).count() as u64;
        return (hex_len / 2).max(1);
    }
    WIDEST
}

/// The broker dtype name → byte width. `None` for anything the broker would
/// reject, so the caller can fail closed.
fn dtype_width(name: &str) -> Option<u64> {
    Some(match name {
        "int8" | "uint8" => 1,
        "int16" | "uint16" => 2,
        "int32" | "uint32" | "float" => 4,
        "int64" | "uint64" | "double" => 8,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::safety::regions::RegionConfigEntry;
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

    /// `apply_profile` 对 `Category::Unknown` 在 `full` 下的**表内**语义：
    /// keep + gate（不静默丢弃）。
    ///
    /// 注意这条**不**是对外行为：对外唯一事实来源是 `TierPolicy`，它先按分类表
    /// 硬拒 Unknown（`policy.rs::tests::unknown_tool_is_denied_not_gated_in_every_profile`）。
    /// 两条测试各钉一层，不再像改前那样对同一件事给相反答案。
    #[test]
    fn full_keeps_unknown_x_gated_in_full() {
        let r = apply_profile(
            &["unknown_x".to_string()],
            &SafetyProfile::Full,
            &ProtectedRegions::defaults(),
        );
        assert_eq!(r.kept, vec!["unknown_x".to_string()]);
        assert_eq!(r.interrupt.get("unknown_x").unwrap().when, GateWhen::Always);
        // readonly / control 下排除。
        for p in [SafetyProfile::Readonly, SafetyProfile::Control] {
            let r = apply_profile(
                &["unknown_x".to_string()],
                &p,
                &ProtectedRegions::defaults(),
            );
            assert!(r.excluded.contains(&"unknown_x".to_string()), "{p}");
            assert!(!r.kept.contains(&"unknown_x".to_string()), "{p}");
        }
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

    /// broker `Dtype` 枚举的**每一个** dtype 都映到正确字节宽（tool-spec.md
    /// §write_memory_typed + broker `src/util/typed.rs::Dtype::width`）。
    ///
    /// 改前 `write_size_bytes` 拿 dtype 串去 `parse::<u64>()`，十个真实 dtype
    /// 全部解析失败、一律落到 4 字节默认值 —— `uint64`/`double`/`int64` 实际写
    /// 8 字节却只查 4 字节。
    #[test]
    fn every_broker_dtype_maps_to_its_width() {
        for (dtype, width) in [
            ("int8", 1u64),
            ("uint8", 1),
            ("int16", 2),
            ("uint16", 2),
            ("int32", 4),
            ("uint32", 4),
            ("float", 4),
            ("int64", 8),
            ("uint64", 8),
            ("double", 8),
        ] {
            let args = json!({"address":"D:0x20000000","type":dtype,"value":0});
            assert_eq!(
                write_size_bytes(&args),
                width,
                "dtype {dtype} 宽度错：broker 写 {width} 字节"
            );
        }
    }

    /// **F1 的逃逸用例**：4 字节窗全 `Rw`、8 字节窗跨进保护区的写入，
    /// 必须**不**放行。
    ///
    /// 用一张自定义区表把「Rw 窗」与「保护区」的边界摆出来：`0x2000_0000..0x2000_0007`
    /// 是 rw，`0x2000_0008` 起是 flash。8 字节写从 `0x2000_0004` 起会写到
    /// `0x2000_000B`，压过 flash 边界。
    #[test]
    fn wide_dtype_crossing_into_protected_is_not_allowed() {
        let regions = ProtectedRegions::from_config(&[
            RegionConfigEntry {
                start: json!("0x20000000"),
                end: json!("0x20000007"),
                name: Some("tiny-sram".into()),
                access: Some("rw".into()),
            },
            RegionConfigEntry {
                start: json!("0x20000008"),
                end: json!("0x200000FF"),
                name: Some("flash-after".into()),
                access: Some("flash".into()),
            },
        ])
        .unwrap();

        // 4 字节窗（0x20000004..0x20000007）全在 rw 里 → 放行。
        assert!(
            !is_sensitive_write(
                &json!({"address":"D:0x20000004","type":"uint32","value":0}),
                &regions
            ),
            "4 字节窗全 rw，应放行"
        );
        // 同样地址、同样 value，但 dtype 是 uint64（broker 写 8 字节）→
        // 必须拦。改前这里读成 4 字节，返回 false，写就无审批落地了。
        assert!(
            is_sensitive_write(
                &json!({"address":"D:0x20000004","type":"uint64","value":0}),
                &regions
            ),
            "8 字节窗压过 flash 边界，必须拦（F1）"
        );
        // `double` 同理（8 字节）。
        assert!(is_sensitive_write(
            &json!({"address":"D:0x20000004","type":"double","value":0.0}),
            &regions
        ));
        // `int64` 同理。
        assert!(is_sensitive_write(
            &json!({"address":"D:0x20000004","type":"int64","value":0}),
            &regions
        ));
    }

    /// 认不出的 dtype / 没有 dtype：**fail closed**，按 broker 最宽的可能
    /// （8 字节）算，不按 4 字节默认值。
    #[test]
    fn unknown_or_absent_dtype_fails_closed_to_widest() {
        // 认不出的 dtype 串：按 8 字节算（broker 会拒这个 dtype，但策略侧
        // 不能因为「猜不到」就放行）。
        assert_eq!(write_size_bytes(&json!({"type":"bignum"})), 8);
        assert_eq!(write_size_bytes(&json!({"type":""})), 8);
        // 数值型 `type`（改前的位宽路径）仍然工作 —— 有测试与 e2e 依赖它。
        assert_eq!(write_size_bytes(&json!({"type":8})), 1);
        assert_eq!(write_size_bytes(&json!({"type":16})), 2);
        assert_eq!(write_size_bytes(&json!({"type":64})), 8);
        assert_eq!(write_size_bytes(&json!({"type":32})), 4);
        // 数值型位宽不在表里 → 同样按最宽算。
        assert_eq!(write_size_bytes(&json!({"type":128})), 8);
        // 既无 `type` 也无 `data`（`write_variable` 的形状）→ 最宽。
        assert_eq!(write_size_bytes(&json!({"variable":"x"})), 8);
        // `data` 十六进制串仍按实际长度算（`write_memory` 的形状）。
        assert_eq!(write_size_bytes(&json!({"data":"DEADBEEF"})), 4);
    }

    /// F1 + F4 的**交互**：两者都喂同一个保护区写门，一个写入可以从两条
    /// 独立路径逃过审批。改前 `"2000"` 按 hex 读成 `0x2000`（F4）、`uint64`
    /// 按 4 字节算（F1），两条都能放行本该拦下的写。
    #[test]
    fn wide_dtype_and_bare_decimal_escape_together() {
        // 区表：`0x7D0`（十进制 2000）落 flash；`0x2000`（8192）落 rw。
        let regions = ProtectedRegions::from_config(&[
            RegionConfigEntry {
                start: json!("0x7D0"),
                end: json!("0x7D7"),
                name: Some("protected-low".into()),
                access: Some("flash".into()),
            },
            RegionConfigEntry {
                start: json!("0x2000"),
                end: json!("0x2FFF"),
                name: Some("rw-high".into()),
                access: Some("rw".into()),
            },
        ])
        .unwrap();

        // broker 把裸 `"2000"` 写成十进制 2000 = 0x7D0 → flash，必须拦。
        // 改前 F4 把它读成 0x2000（rw）→ 放行，写就落到 flash 上了。
        assert!(
            is_sensitive_write(&json!({"address":"2000","type":"uint8"}), &regions),
            "裸十进制地址落保护区必须拦（F4）"
        );
        // 两条路径同时作用：裸地址 + 8 字节 dtype，写 0x7D0..0x7D7 全在 flash。
        assert!(is_sensitive_write(
            &json!({"address":"2000","type":"uint64"}),
            &regions
        ));
        // 反向：裸地址落在 rw 区（0x2000 = 十进制 8192 的十六进制写法不是这条；
        // 这里用十进制 8192 表示 rw 区起点），4 字节内放行、8 字节跨界拦。
        let rw_only = ProtectedRegions::from_config(&[RegionConfigEntry {
            start: json!("8192"),
            end: json!("8195"),
            name: Some("tiny-rw".into()),
            access: Some("rw".into()),
        }])
        .unwrap();
        assert!(
            !is_sensitive_write(&json!({"address":"8192","type":"uint32"}), &rw_only),
            "裸十进制 8192 的 4 字节窗全 rw，应放行"
        );
        assert!(
            is_sensitive_write(&json!({"address":"8192","type":"uint64"}), &rw_only),
            "同址 8 字节窗跨出 tiny-rw，必须拦（F1+F4）"
        );
    }
}
