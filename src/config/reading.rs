//! Presentation only. These options never alter task receipts, permissions,
//! provider input, or the independent tool and summary display settings.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub density: Density,
    pub timestamps: Timestamps,
    pub stats: Stats,
    pub fields: Fields,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    #[default]
    Normal,
    Compact,
}

impl Density {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Compact => "Compact",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Compact => "compact",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Normal, Self::Compact]
            .into_iter()
            .find(|v| v.as_str().eq_ignore_ascii_case(s))
    }
    pub fn next(self) -> Self {
        match self {
            Self::Normal => Self::Compact,
            Self::Compact => Self::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timestamps {
    #[default]
    Off,
    Brief,
    Full,
}

impl Timestamps {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Brief => "Brief",
            Self::Full => "Full",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Brief => "brief",
            Self::Full => "full",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Off, Self::Brief, Self::Full]
            .into_iter()
            .find(|v| v.as_str().eq_ignore_ascii_case(s))
    }
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Brief,
            Self::Brief => Self::Full,
            Self::Full => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub elapsed: bool,
    pub input: bool,
    pub output: bool,
    pub cache: bool,
    pub cost: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fields {
    pub project: bool,
    pub branch: bool,
    pub model: bool,
    pub usage: bool,
}
impl Default for Fields {
    fn default() -> Self {
        Self {
            project: true,
            branch: true,
            model: true,
            usage: true,
        }
    }
}
