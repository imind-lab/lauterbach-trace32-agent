//! Safety tiering: profile, regions, category, tiering.

pub mod category;
pub mod hitl;
pub mod policy;
pub mod regions;
pub mod tiering;

use std::fmt;
use std::str::FromStr;

/// `safety` 模块的分层错误（Backend Modularization Task 5）。
///
/// **`Display` 输出逐字节复现旧 `String`**：本枚举替换的是
/// `SafetyProfile::from_str` / `MemoryRegion::new` / `ProtectedRegions::from_config`
/// 的 `Result<_, String>`，那些字符串会经 `config::load` 冒泡到
/// `direct/server.rs` 的 stderr 审计行与 `config.json` 写盘失败的
/// `rest_reply` body。冻结判据见
/// `src/direct/rest/providers/tests/config_json_tests.rs::error_text_*` 与
/// `src/agent/events/turn/tests.rs::error_text_*`。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `TRACE32_PROFILE` 取值不认识。旧串：`invalid profile: {other}`。
    #[error("invalid profile: {0}")]
    InvalidProfile(String),

    /// 内存区间的 `access` 取值不认识。旧串：`invalid access: {other}`。
    #[error("invalid access: {0}")]
    InvalidAccess(String),

    /// 区间尾地址小于首地址。旧串：`region end {end:#x} < start {start:#x}`。
    #[error("region end {end:#x} < start {start:#x}")]
    ReversedRegion { start: u64, end: u64 },

    /// 用户配置项的 `start` 解析不出地址。旧串：`invalid region start: {0}`。
    #[error("invalid region start: {0}")]
    InvalidRegionStart(serde_json::Value),

    /// 用户配置项的 `end` 解析不出地址。旧串：`invalid region end: {0}`。
    #[error("invalid region end: {0}")]
    InvalidRegionEnd(serde_json::Value),
}

/// Safety profile controlling which tool classes are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyProfile {
    Readonly,
    Control,
    Full,
}

impl FromStr for SafetyProfile {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "readonly" => Ok(SafetyProfile::Readonly),
            "control" => Ok(SafetyProfile::Control),
            "full" => Ok(SafetyProfile::Full),
            other => Err(Error::InvalidProfile(other.to_string())),
        }
    }
}

impl fmt::Display for SafetyProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            SafetyProfile::Readonly => "readonly",
            SafetyProfile::Control => "control",
            SafetyProfile::Full => "full",
        };
        f.write_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **冻结**：`SafetyProfile::from_str` 的错误串逐字节（旧 `format!` 串）。
    #[test]
    fn error_text_invalid_profile_is_byte_frozen() {
        let e = SafetyProfile::from_str("bogus").unwrap_err();
        assert_eq!(e.to_string(), "invalid profile: bogus");
    }
}
