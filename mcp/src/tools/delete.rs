use rmcp::{tool, tool_router};

use super::not_implemented;
use crate::{error::ToolError, server::MeshServer};

#[tool_router(router = delete_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Permanently delete models and their files",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn delete_models(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Remove a group. The models in it are kept",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn ungroup(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Delete a label. The models that have it are kept",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn delete_label(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }
}
