//! Protected memory regions and address parsing (FR-2, IF-7).

use std::fmt;
use std::str::FromStr;

use serde_json::Value;

use super::Error as SafetyError;

/// Access class of a memory region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Ro,
    Rw,
    Flash,
    Reserved,
}

impl FromStr for Access {
    type Err = SafetyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ro" => Ok(Access::Ro),
            "rw" => Ok(Access::Rw),
            "flash" => Ok(Access::Flash),
            "reserved" => Ok(Access::Reserved),
            other => Err(SafetyError::InvalidAccess(other.to_string())),
        }
    }
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Access::Ro => "ro",
            Access::Rw => "rw",
            Access::Flash => "flash",
            Access::Reserved => "reserved",
        };
        f.write_str(s)
    }
}

/// A half-open inclusive memory region `[start, end]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRegion {
    pub start: u64,
    pub end: u64,
    pub name: String,
    pub access: Access,
}

impl MemoryRegion {
    pub fn new(start: u64, end: u64, name: &str, access: Access) -> Result<Self, SafetyError> {
        if end < start {
            return Err(SafetyError::ReversedRegion { start, end });
        }
        Ok(MemoryRegion {
            start,
            end,
            name: name.to_string(),
            access,
        })
    }
}

/// Parse an address from a JSON value (FR-2.2).
///
/// The numeric tail must parse exactly the way the broker's `parse_int` does
/// (tool-spec.md §整数文本解析): `0x`/`0X` hex, `0b` binary, `0o` octal, **no
/// prefix is decimal**, underscores rejected. A leading `+` is accepted (the
/// broker allows a sign before or after the radix prefix); a negative value is
/// rejected here because an address cannot be negative.
///
/// - `Number` integers pass through as their decimal value.
/// - `String` may carry a 1-2 letter access prefix (`D:`, `P:`, `ND:` ...),
///   which is stripped before the numeric tail is parsed.
///
/// Deliberate asymmetry: underscores *are* stripped inside a prefixed radix
/// (`0x0800_0000` is the conventional spelling of a memory map constant and the
/// broker's rejection of it is a config-authoring error, not a safety
/// divergence). They are **never** stripped in the unprefixed form, where
/// `dead_beef` / `1_000` must fail closed rather than resolve to an address.
pub fn parse_address(raw: &Value) -> Option<u64> {
    match raw {
        Value::Number(n) => n.as_i64().and_then(|v| u64::try_from(v).ok()),
        Value::String(s) => parse_address_str(s),
        _ => None,
    }
}

fn parse_address_str(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Strip a 1-2 letter access-class prefix such as `D:` / `P:` / `ND:`.
    let body = match s.find(':') {
        Some(idx) if (idx == 1 || idx == 2) => {
            let prefix = &s[..idx];
            if prefix.chars().all(|c| c.is_ascii_alphabetic()) {
                &s[idx + 1..]
            } else {
                s
            }
        }
        _ => s,
    };
    // A leading sign may sit before the radix prefix (`+0x10`) or after it
    // (`0x+10`); the broker accepts both. Only `+` survives — see the note
    // below on rejecting negatives.
    let (body, neg) = match body.strip_prefix('-') {
        Some(rest) => (rest, true),
        None => (body.strip_prefix('+').unwrap_or(body), false),
    };
    // Underscores only survive inside an explicit radix prefix (see the note on
    // `parse_address`); a bare `_` anywhere means "not an address".
    let (radix, digits, strip_underscores) =
        if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
            (16, h, true)
        } else if let Some(b) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
            (2, b, true)
        } else if let Some(o) = body.strip_prefix("0o").or_else(|| body.strip_prefix("0O")) {
            (8, o, true)
        } else {
            // No prefix → decimal (the broker's rule). A bare string that is not
            // plain digits is not an address: `dead_beef` must not become one.
            if body.contains('_') || !body.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (10, body, false)
        };
    // The broker allows the sign after the prefix too (`0x-1`); an address may
    // not be negative, so reject rather than wrap.
    let digits = digits.strip_prefix(['+', '-']).unwrap_or(digits);
    if neg || digits.is_empty() {
        return None;
    }
    let cleaned: String = if strip_underscores {
        digits.chars().filter(|&c| c != '_').collect()
    } else {
        digits.to_string()
    };
    u64::from_str_radix(&cleaned, radix).ok()
}

/// A user-supplied region config entry (start/end may be int or hex string).
#[derive(Debug, Clone)]
pub struct RegionConfigEntry {
    pub start: Value,
    pub end: Value,
    pub name: Option<String>,
    pub access: Option<String>,
}

/// A set of protected memory regions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedRegions {
    pub regions: Vec<MemoryRegion>,
}

impl ProtectedRegions {
    /// Built-in STM32-like default table (IF-7).
    pub fn defaults() -> Self {
        ProtectedRegions {
            regions: vec![
                MemoryRegion::new(0x0800_0000, 0x0807_FFFF, "flash", Access::Flash)
                    .expect("valid default"),
                MemoryRegion::new(0x1FFF_0000, 0x1FFF_F7FF, "system", Access::Ro)
                    .expect("valid default"),
                MemoryRegion::new(0x2000_0000, 0x2001_FFFF, "sram", Access::Rw)
                    .expect("valid default"),
            ],
        }
    }

    /// Build from user config entries merged over defaults (FR-2.4).
    ///
    /// User entries take priority (checked first). Default entries are retained
    /// unless a user entry *fully* covers them.
    pub fn from_config(entries: &[RegionConfigEntry]) -> Result<Self, SafetyError> {
        let mut user_regions: Vec<MemoryRegion> = Vec::with_capacity(entries.len());
        for entry in entries {
            let start = parse_address(&entry.start)
                .ok_or_else(|| SafetyError::InvalidRegionStart(entry.start.clone()))?;
            let end = parse_address(&entry.end)
                .ok_or_else(|| SafetyError::InvalidRegionEnd(entry.end.clone()))?;
            let access_str = entry.access.as_deref().unwrap_or("ro");
            let access = Access::from_str(access_str)?;
            let name = entry.name.clone().unwrap_or_default();
            user_regions.push(MemoryRegion::new(start, end, &name, access)?);
        }

        let defaults = Self::defaults();
        let mut regions = user_regions.clone();
        for def in defaults.regions {
            let covered = user_regions
                .iter()
                .any(|u| u.start <= def.start && u.end >= def.end);
            if !covered {
                regions.push(def);
            }
        }
        Ok(ProtectedRegions { regions })
    }

    /// Return the access class for an address, if it falls in a known region.
    pub fn access_of(&self, addr: u64) -> Option<Access> {
        self.regions
            .iter()
            .find(|r| addr >= r.start && addr <= r.end)
            .map(|r| r.access)
    }

    /// Whether an address is protected (`ro` / `flash` / `reserved`).
    pub fn is_protected(&self, addr: u64) -> bool {
        matches!(
            self.access_of(addr),
            Some(Access::Ro | Access::Flash | Access::Reserved)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// **纠正（2026-12-29 评审波 group 1 / F4）**：改前是
    /// `assert_eq!(parse_address(&json!("2000")), Some(0x2000)); // bare hex`。
    ///
    /// 那条断言钉的是 bug 本身：broker 的 `parse_int` 规则（tool-spec.md §整数文本解析）
    /// 是「`0x`/`0X` 十六进制、`0b` 二进制、`0o` 八进制、**无前缀为十进制**」，
    /// 而 `Address::from_string` 的数值段正是走 `parse_int`。所以裸串 `"2000"`
    /// 在 broker 那边是十进制 2000（`0x7D0`），本仓此前读成 `0x2000`（8192）——
    /// 保护区判定与 broker 实际写入地址分家。
    #[test]
    fn bare_decimal_matches_broker_parse_int() {
        // 裸数字串 = 十进制（与 `Value::Number` 的十进制直通一致）。
        assert_eq!(parse_address(&json!("2000")), Some(2000));
        assert_eq!(parse_address(&json!("2000")), Some(0x7D0));
        assert_eq!(parse_address(&json!("D:2000")), Some(2000));
        // 纯十进制串（>9，无 a-f 字母）此前按 hex 读，同样纠正。
        assert_eq!(parse_address(&json!("8192")), Some(8192));
    }

    /// 带前缀的三种进制（broker `parse_int` 全部接受）+ 下划线一律拒绝。
    #[test]
    fn prefixed_radices_and_underscore_rejection() {
        // 0x / 0X 十六进制
        assert_eq!(parse_address(&json!("0x20000000")), Some(0x2000_0000));
        assert_eq!(parse_address(&json!("0X20000000")), Some(0x2000_0000));
        assert_eq!(parse_address(&json!("D:0x20000000")), Some(0x2000_0000));
        assert_eq!(parse_address(&json!("P:0x8000")), Some(0x8000));
        assert_eq!(parse_address(&json!("ND:0x1000")), Some(0x1000));
        assert_eq!(parse_address(&json!("0x0800_0000")), Some(0x0800_0000)); // 0x 段下划线剥离
        // 0b 二进制 / 0o 八进制（broker 接受，改前本仓整个拒绝）
        assert_eq!(parse_address(&json!("0b1000")), Some(8));
        assert_eq!(parse_address(&json!("0B1000")), Some(8));
        assert_eq!(parse_address(&json!("0b1000_0011")), Some(0b1000_0011));
        assert_eq!(parse_address(&json!("0o777")), Some(511));
        assert_eq!(parse_address(&json!("0O777")), Some(511));
        // 带前缀进制的下划线与 `0x` 同样剥离（`0b1_0` == `0b10` == 2）
        assert_eq!(parse_address(&json!("0b1_0")), Some(2));
        assert_eq!(parse_address(&json!("0o7_7")), Some(63));
        // 下划线在「无前缀」进制里一律拒绝（`1_000` broker 报错；`dead_beef` 不是地址）
        assert_eq!(parse_address(&json!("2_000")), None);
        // 符号：broker `parse_int` 接受 `+`/`-`（地址层另有一道「非负」检查）。
        // 这里直接拒绝负号 —— 地址不可能为负，拒绝是 fail-closed 的一侧；
        // `+` 与 broker 一致地放行。
        assert_eq!(parse_address(&json!("+0x10")), Some(0x10));
        assert_eq!(parse_address(&json!("+2000")), Some(2000));
        assert_eq!(parse_address(&json!("-0x10")), None);
        assert_eq!(parse_address(&json!("-2000")), None);
    }

    #[test]
    fn parse_int_is_decimal_passthrough() {
        assert_eq!(parse_address(&json!(20000000)), Some(20_000_000)); // NOT 0x20000000
    }

    #[test]
    fn parse_rejects_symbols() {
        assert_eq!(parse_address(&json!("dead_beef")), None); // bare + underscore -> not an address
        assert_eq!(parse_address(&json!("myVar")), None);
        assert_eq!(parse_address(&json!("")), None);
    }

    #[test]
    fn defaults_classify() {
        let r = ProtectedRegions::defaults();
        assert!(r.is_protected(0x0800_0000)); // flash
        assert!(r.is_protected(0x1FFF_0000)); // system ro
        assert!(!r.is_protected(0x2000_0000)); // sram rw
        assert_eq!(r.access_of(0x3000_0000), None); // unknown
    }

    #[test]
    fn from_config_merges_and_overrides() {
        let user = vec![RegionConfigEntry {
            start: json!("0x20000000"),
            end: json!("0x2000FFFF"),
            name: Some("mysram".into()),
            access: Some("rw".into()),
        }];
        let r = ProtectedRegions::from_config(&user).unwrap();
        assert!(!r.is_protected(0x2000_0000)); // user rw wins
        assert!(r.is_protected(0x0800_0000)); // default flash retained (not covered by user)
        assert_eq!(r.access_of(0x2001_0000), Some(Access::Rw)); // default sram tail retained
    }

    #[test]
    fn from_config_bad_entry_errs() {
        let bad = vec![RegionConfigEntry {
            start: json!("nope"),
            end: json!("0x10"),
            name: None,
            access: None,
        }];
        assert!(ProtectedRegions::from_config(&bad).is_err());
    }

    /// **冻结（Task 5 Step 1）**：`ProtectedRegions::from_config` /
    /// `MemoryRegion::new` / `Access::from_str` 的错误串逐字节。
    ///
    /// 这些串经 `config::load`（`Error::Safety` transparent 上抬）冒泡到
    /// `direct/server.rs:226` 的 `[direct] config load failed: {msg}`，是用户
    /// 排障 `TRACE32_REGIONS` 时唯一能看到的原因。Task 5 把它们从 `format!`
    /// 搬进 `thiserror` 的 `#[error("...")]` 模板 —— 两处字面量，漂移无人察觉；
    /// `from_config_bad_entry_errs` 只断言 `is_err()`，抓不到任何文本漂移。
    #[test]
    fn error_text_region_failures_are_byte_frozen() {
        // 非法 access
        assert_eq!(
            Access::from_str("carrier_pigeon").unwrap_err().to_string(),
            "invalid access: carrier_pigeon"
        );
        // 尾地址小于首地址（`{end:#x} < {start:#x}`，十六进制带 `0x` 前缀）
        assert_eq!(
            MemoryRegion::new(0x2000, 0x1000, "x", Access::Rw)
                .unwrap_err()
                .to_string(),
            "region end 0x1000 < start 0x2000"
        );
        // start 解析不出地址（`{}` 插值 `Value` → JSON 文本）
        let bad_start = vec![RegionConfigEntry {
            start: json!("nope"),
            end: json!("0x10"),
            name: None,
            access: None,
        }];
        assert_eq!(
            ProtectedRegions::from_config(&bad_start)
                .unwrap_err()
                .to_string(),
            "invalid region start: \"nope\""
        );
        // end 解析不出地址
        let bad_end = vec![RegionConfigEntry {
            start: json!("0x10"),
            end: json!("nope"),
            name: None,
            access: None,
        }];
        assert_eq!(
            ProtectedRegions::from_config(&bad_end)
                .unwrap_err()
                .to_string(),
            "invalid region end: \"nope\""
        );
        // 非法 access 经 from_config 冒泡
        let bad_access = vec![RegionConfigEntry {
            start: json!("0x10"),
            end: json!("0x20"),
            name: None,
            access: Some("carrier_pigeon".into()),
        }];
        assert_eq!(
            ProtectedRegions::from_config(&bad_access)
                .unwrap_err()
                .to_string(),
            "invalid access: carrier_pigeon"
        );
    }
}
