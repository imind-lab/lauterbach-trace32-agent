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
/// - `Number` integers pass through as their decimal value.
/// - `String` may carry a 1-2 letter access prefix (`D:`, `P:`, `ND:` ...).
///   `0x`-prefixed strings have underscores stripped before hex parsing; bare
///   strings are parsed as hex *without* stripping underscores (so `dead_beef`
///   is not mistaken for an address).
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
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        let cleaned: String = hex.chars().filter(|&c| c != '_').collect();
        if cleaned.is_empty() {
            return None;
        }
        return u64::from_str_radix(&cleaned, 16).ok();
    }
    // Bare string: hex, but underscores are NOT stripped (avoid `dead_beef`).
    if body.contains('_') {
        return None;
    }
    u64::from_str_radix(body, 16).ok()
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

    #[test]
    fn parse_hex_and_prefix() {
        assert_eq!(parse_address(&json!("0x20000000")), Some(0x2000_0000));
        assert_eq!(parse_address(&json!("D:0x20000000")), Some(0x2000_0000));
        assert_eq!(parse_address(&json!("P:0x8000")), Some(0x8000));
        assert_eq!(parse_address(&json!("ND:0x1000")), Some(0x1000));
        assert_eq!(parse_address(&json!("2000")), Some(0x2000)); // bare hex
        assert_eq!(parse_address(&json!("0x0800_0000")), Some(0x0800_0000)); // underscore stripped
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
