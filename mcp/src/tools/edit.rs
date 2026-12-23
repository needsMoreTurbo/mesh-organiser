use rmcp::{tool, tool_router};

use super::not_implemented;
use crate::{error::ToolError, server::MeshServer};

#[tool_router(router = edit_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Change the name, description, link, printed or favorite state of models",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_models(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Create a label",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_label(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Change the name or color of a label",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_label(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Add labels to and remove labels from models",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn label_models(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Create a group from one or more models",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_group(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Change the name or resource of a group",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_group(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Move models to another group",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn move_models_to_group(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }
}
