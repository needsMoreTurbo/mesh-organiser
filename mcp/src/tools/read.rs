use db::{group_db, label_db, model::ModelFlags, model_db, resource_db};
use rmcp::{Json, RoleServer, service::RequestContext, tool, tool_router};
use schemars::JsonSchema;
use serde::Serialize;

use super::not_implemented;
use crate::{
    access::{access_name, caller},
    error::ToolError,
    server::MeshServer,
};

#[derive(Serialize, JsonSchema)]
struct LibraryOverview {
    user_name: String,
    /// What this token may do: "read-only", "edit" (includes importing) or "delete" (everything)
    access: &'static str,
    model_count: usize,
    printed_model_count: usize,
    favorite_model_count: usize,
    group_count: usize,
    label_count: usize,
    resource_count: usize,
    /// Whether files on the user's computer can be imported by path
    can_import_local_files: bool,
    /// Whether files can be uploaded through a one-time link
    can_create_upload_links: bool,
}

#[tool_router(router = read_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Get the size of the library, whose library it is, and what this connection is allowed to do",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn library_overview(&self, context: RequestContext<RoleServer>) -> Result<Json<LibraryOverview>, ToolError>
    {
        let caller = caller(&context)?;
        let user = &caller.user;
        let db = self.app_state().db;
        let capabilities = self.shared.host.capabilities();

        Ok(Json(LibraryOverview {
            user_name: user.username.clone(),
            access: access_name(caller.access),
            model_count: model_db::get_model_count(&db, user, None).await?,
            printed_model_count: model_db::get_model_count(&db, user, Some(ModelFlags::Printed)).await?,
            favorite_model_count: model_db::get_model_count(&db, user, Some(ModelFlags::Favorite)).await?,
            group_count: group_db::get_group_count(&db, user, false).await?,
            label_count: label_db::get_labels(&db, user, false).await?.len(),
            resource_count: resource_db::get_resources(&db, user).await?.len(),
            can_import_local_files: capabilities.local_files,
            can_create_upload_links: capabilities.upload_links,
        }))
    }

    #[tool(
        description = "Search the models in the library",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_models(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Get everything known about one model",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_model(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Look at the thumbnails of models",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn view_thumbnails(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Search the groups in the library",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_groups(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "Get a group and the models in it",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_group(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "List all labels",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_labels(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }

    #[tool(
        description = "List all resources",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_resources(&self) -> Result<String, ToolError>
    {
        not_implemented()
    }
}
