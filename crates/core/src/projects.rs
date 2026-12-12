use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Palette token for visually distinguishing projects in lists and session chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectColor {
    Slate,
    Blue,
    Emerald,
    Amber,
    Violet,
    Rose,
    Cyan,
}

impl ProjectColor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slate => "slate",
            Self::Blue => "blue",
            Self::Emerald => "emerald",
            Self::Amber => "amber",
            Self::Violet => "violet",
            Self::Rose => "rose",
            Self::Cyan => "cyan",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "slate" => Some(Self::Slate),
            "blue" => Some(Self::Blue),
            "emerald" => Some(Self::Emerald),
            "amber" => Some(Self::Amber),
            "violet" => Some(Self::Violet),
            "rose" => Some(Self::Rose),
            "cyan" => Some(Self::Cyan),
            _ => None,
        }
    }
}

/// An explicit, user-named project grouping sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Optional free-text description. `None` when unset.
    pub description: Option<String>,
    /// Optional palette token. Omitted when unset to stay wire-compatible with older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ProjectColor>,
    pub owner_email: Option<String>,
    /// Server-side visibility (`"restricted"` or `"organization"`). Omitted on
    /// host-local private projects to stay wire-compatible with older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// Number of contributor hosts linked to a server shared project. Omitted
    /// on host-local private projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_count: Option<usize>,
    pub session_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}
