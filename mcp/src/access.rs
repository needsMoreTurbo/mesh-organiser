use axum::http::request::Parts;
use db::model::{McpAccess, User};
use rmcp::{RoleServer, service::RequestContext};

use crate::{error::ToolError, host::HostCapabilities};

/// Who is making the current request. Always the user who created the token.
#[derive(Clone)]
pub struct McpCaller {
    pub user: User,
    pub access: McpAccess,
    /// Where the client reaches this server, without a trailing slash.
    pub base_url: String,
}

/// Every tool starts with this to find out whose library to work on.
pub(crate) fn caller(context: &RequestContext<RoleServer>) -> Result<&McpCaller, ToolError>
{
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<McpCaller>())
        .ok_or_else(|| ToolError::internal("Request reached a tool without passing the token check"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Capability {
    LocalFiles,
    OneTimeLinks,
}

pub(crate) struct ToolAccess {
    pub name: &'static str,
    pub access: McpAccess,
    pub capability: Option<Capability>,
}

const fn tool(name: &'static str, access: McpAccess) -> ToolAccess
{
    ToolAccess { name, access, capability: None }
}

const fn tool_with(name: &'static str, access: McpAccess, capability: Capability) -> ToolAccess
{
    ToolAccess { name, access, capability: Some(capability) }
}

/// What each tool needs. Tools that are not in this list can't be listed or called.
pub(crate) const TOOL_ACCESS: &[ToolAccess] = &[
    tool("library_overview", McpAccess::ReadOnly),
    tool("search_models", McpAccess::ReadOnly),
    tool("get_model", McpAccess::ReadOnly),
    tool("view_thumbnails", McpAccess::ReadOnly),
    tool("search_groups", McpAccess::ReadOnly),
    tool("get_group", McpAccess::ReadOnly),
    tool("list_labels", McpAccess::ReadOnly),
    tool("list_resources", McpAccess::ReadOnly),
    tool("list_print_queue", McpAccess::ReadOnly),
    tool_with("create_download_link", McpAccess::ReadOnly, Capability::OneTimeLinks),
    tool("update_models", McpAccess::Edit),
    tool("create_label", McpAccess::Edit),
    tool("update_label", McpAccess::Edit),
    tool("label_models", McpAccess::Edit),
    tool("create_group", McpAccess::Edit),
    tool("update_group", McpAccess::Edit),
    tool("move_models_to_group", McpAccess::Edit),
    tool("import_from_url", McpAccess::Edit),
    tool_with("import_from_path", McpAccess::Edit, Capability::LocalFiles),
    tool_with("create_upload_link", McpAccess::Edit, Capability::OneTimeLinks),
    tool("queue_models", McpAccess::Edit),
    tool("update_queue_item", McpAccess::Edit),
    tool("remove_from_queue", McpAccess::Edit),
    tool("delete_models", McpAccess::Delete),
    tool("ungroup", McpAccess::Delete),
    tool("delete_label", McpAccess::Delete),
    // Naming a folder needs edit access, which the tool checks itself
    tool_with("export_models", McpAccess::ReadOnly, Capability::LocalFiles),
    tool_with("open_in_slicer", McpAccess::Edit, Capability::LocalFiles),
];

pub(crate) fn find(name: &str) -> Option<&'static ToolAccess>
{
    TOOL_ACCESS.iter().find(|tool| tool.name == name)
}

impl ToolAccess {
    /// Used for both listing and calling tools, so that these never disagree.
    pub fn check(&self, access: McpAccess, capabilities: HostCapabilities) -> Result<(), ToolError>
    {
        match self.capability {
            Some(Capability::LocalFiles) if !capabilities.local_files => {
                return Err(ToolError::new(format!(
                    "{} is not available here: this server can't work with files or programs on your computer", self.name
                )));
            }
            Some(Capability::OneTimeLinks) if !capabilities.one_time_links => {
                return Err(ToolError::new(format!(
                    "{} is not available here: this app doesn't use one-time links", self.name
                )));
            }
            _ => {}
        }

        if access < self.access {
            return Err(ToolError::new(format!(
                "This token {}. {} needs a token with {} access, which the user can create in the settings of Mesh Organiser",
                match access {
                    McpAccess::ReadOnly => "is read-only",
                    McpAccess::Edit | McpAccess::Delete => "has no delete access",
                },
                self.name,
                access_name(self.access),
            )));
        }

        Ok(())
    }
}

pub(crate) fn access_name(access: McpAccess) -> &'static str
{
    match access {
        McpAccess::ReadOnly => "read-only",
        McpAccess::Edit => "edit",
        McpAccess::Delete => "delete",
    }
}
