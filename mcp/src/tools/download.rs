use db::model::McpAccess;
use rmcp::{Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::edit::{check_id_count, owned_models, unique};
use crate::{
    access::caller,
    download::{DOWNLOAD_PATH, ZIP_NAME, single_file_name},
    error::ToolError,
    server::MeshServer,
    tickets::{Purpose, TICKET_LIFETIME, get_token_ids},
};

const DOWNLOAD_HELP: &str = "Run this on the user's computer. The file lands in the folder where the command runs, \
and replaces a file of the same name there. In Windows PowerShell, write curl.exe instead of curl. \
If curl reports an error, delete what it saved, as that is incomplete. \
Error 429 means that two downloads are already running, so run the same command again later. \
Error 404 means that the link has ended or that the files are missing, so try once with a new link. \
Unpack models.zip with unzip models.zip, or in Windows PowerShell with Expand-Archive models.zip. \
If it has a not_included.txt, that lists the models that are missing and why. \
If the user wants it in their slicer, start their slicer with the file; ask which one if you don't know";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateDownloadLinkParams {
    /// Ids of the models to download, 1 to 100
    model_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct DownloadLink {
    command: String,
    how_to_use: &'static str,
    valid_for_minutes: u64,
}

#[tool_router(router = download_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Get a command that downloads models from the library to the user's computer, for example to open them in a slicer. \
One model comes as its own file, several come as one zip file. \
It works once and within 10 minutes, and needs no token, so don't share it. \
Revoking any of the user's access tokens also ends the link",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn create_download_link(
        &self,
        Parameters(params): Parameters<CreateDownloadLinkParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<DownloadLink>, ToolError>
    {
        let caller = caller(&context)?;
        check_id_count(&params.model_ids, "model_ids")?;
        let model_ids = unique(&params.model_ids);

        if model_ids.is_empty() {
            return Err(ToolError::new("Give at least one model in model_ids"));
        }

        let models = owned_models(&self.app_state().db, &caller.user, &model_ids).await?;

        let file_name = match &models[..] {
            [model] => single_file_name(model)
                .ok_or_else(|| ToolError::new(format!("The file type of model {} can't be downloaded", model.id)))?,
            _ => String::from(ZIP_NAME),
        };

        let global_ids = models.into_iter().map(|model| model.unique_global_id).collect();
        let token_ids = get_token_ids(&self.shared, &caller.user, McpAccess::ReadOnly).await?;
        let secret = self.shared.tickets.add(caller.user.id, token_ids, Purpose::Download { model_ids, global_ids });

        Ok(Json(DownloadLink {
            // The base URL has no characters that are special inside quotes, and the file name is never the model's own
            command: format!("curl -f -o \"{}\" \"{}{}/{}\"", file_name, caller.base_url, DOWNLOAD_PATH, secret),
            how_to_use: DOWNLOAD_HELP,
            valid_for_minutes: TICKET_LIFETIME.as_secs() / 60,
        }))
    }
}
