use service::AppState;

/// The application the MCP server runs in.
pub trait McpHost: Send + Sync + 'static {
    /// The returned configuration is a snapshot, so call this again for every tool call.
    fn app_state(&self) -> AppState;

    fn capabilities(&self) -> HostCapabilities;

    /// Called after a tool changed something in the library of this user.
    fn library_changed(&self, user_id: i64);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HostCapabilities {
    /// Files can be imported from a path, because the server runs on the user's own computer.
    pub local_files: bool,
    /// Files can be sent to and from the server through one-time links, because it may run on another computer.
    pub one_time_links: bool,
}
