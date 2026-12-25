use std::env;

use mcp::{HostCapabilities, McpHost};
use service::AppState;

use crate::web_app_state::WebAppState;

#[derive(Clone, Debug)]
pub struct McpSettings {
    pub enabled: bool,
    /// Only set when `PUBLIC_URL` holds a usable address.
    pub public_url: Option<String>,
    pub allow_private_urls: bool,
}

impl McpSettings {
    pub fn from_env() -> Self {
        Self {
            enabled: env_bool("MCP_ENABLED", true),
            public_url: env::var("PUBLIC_URL")
                .ok()
                .and_then(|url| mcp::check_public_url(&url)),
            allow_private_urls: env_bool("MCP_ALLOW_PRIVATE_URLS", false),
        }
    }
}

// Panics on anything else, so that a typo doesn't leave a setting silently at its default
fn env_bool(var_name: &str, default: bool) -> bool {
    let value = env::var(var_name).unwrap_or_default().trim().to_lowercase();

    if value.is_empty() {
        return default;
    }

    match value.as_str() {
        "true" | "1" => true,
        "false" | "0" => false,
        _ => panic!("{} must be true, false, 1 or 0", var_name),
    }
}

pub struct WebMcpHost {
    pub app_state: WebAppState,
}

impl McpHost for WebMcpHost {
    fn app_state(&self) -> AppState {
        self.app_state.app_state.clone()
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            local_files: false,
            one_time_links: true,
        }
    }

    // The web interface loads the library from the server when it needs it
    fn library_changed(&self, _user_id: i64) {}
}
