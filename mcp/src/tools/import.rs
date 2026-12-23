use rmcp::{tool, tool_router};

use super::not_implemented;
use crate::{error::ToolError, server::MeshServer};

#[tool_router(router = import_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Import a model from a link that leads directly to a file",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = true)
    )]
    async fn import_from_url(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Import models from a file or folder on the user's computer. The original files are kept",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn import_from_path(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Create a one-time link that a file can be uploaded to",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_upload_link(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }
}
