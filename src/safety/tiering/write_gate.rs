//! 受保护区间写入的宽度与敏感判定（FR-4.6，Backend Modularization Task 4 拆分）。
//!
//! 从 `tiering.rs` 逐段搬迁，逻辑与顺序不变：`is_sensitive_write` 决定一次写
//! 是否必须过审批，`write_size_bytes` 决定这个写有多宽 —— 两件事都属同一条
//! 「按写入范围查区表」的职责，所以搬在一起。
//!
//! 拆分的动因只有一个：`tests/source_size.rs` 的 500 行门禁。**行为零变化**。

use serde_json::Value;

use crate::safety::regions::{Access, ProtectedRegions, parse_address};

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
pub(crate) fn write_size_bytes(args: &Value) -> u64 {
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
