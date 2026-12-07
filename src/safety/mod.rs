//! Safety tiering: profile, regions, category, tiering.

pub mod category;
pub mod hitl;
pub mod policy;
pub mod regions;
pub mod tiering;

use std::fmt;
use std::str::FromStr;

/// Safety profile controlling which tool classes are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyProfile {
    Readonly,
    Control,
    Full,
}

impl FromStr for SafetyProfile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "readonly" => Ok(SafetyProfile::Readonly),
            "control" => Ok(SafetyProfile::Control),
            "full" => Ok(SafetyProfile::Full),
            other => Err(format!("invalid profile: {other}")),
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
