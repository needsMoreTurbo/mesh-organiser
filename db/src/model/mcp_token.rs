use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpAccess {
    ReadOnly = 0,
    Edit = 1,
    Delete = 2,
}

impl From<i64> for McpAccess {
    // Unknown values get the least access
    fn from(value: i64) -> Self {
        match value {
            1 => McpAccess::Edit,
            2 => McpAccess::Delete,
            _ => McpAccess::ReadOnly,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct McpToken {
    pub id: i64,
    pub name: String,
    pub access: McpAccess,
    pub created_at: String,
    pub last_used: Option<String>,
}
