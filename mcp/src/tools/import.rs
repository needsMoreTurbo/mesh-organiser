use std::{path::PathBuf, time::Duration};

use db::model::McpAccess;
use rmcp::{Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use service::{
    ServiceError,
    safe_download::{MODEL_FILE_TYPES, download_public_file},
};

use crate::{
    access::caller,
    error::ToolError,
    import_flow::{ImportOptions, ImportSummary, check_not_on_network, import_paths, temp_folder},
    server::MeshServer,
    tickets::{MAX_UPLOAD_GIB, Purpose, TICKET_LIFETIME, UPLOAD_PATH, get_token_ids},
};

const MAX_LINK_LENGTH: usize = 2000;
const BUSY_TIMEOUT: Duration = Duration::from_secs(60);

const UPLOAD_HELP: &str = "Replace /path/to/model.stl and run this on the computer that has the file. \
Add another -F \"file=@...\" for each extra file. \
If the path has a comma, semicolon or quote in it, rename the file or copy it to a simpler path first. \
In sh, bash and zsh, put a \\ before each $ and backtick in the path. In Windows PowerShell, write curl.exe instead of curl. \
The answer is JSON with the ids of the new models, or an error";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportFromUrlParams {
    /// Starts with http:// or https:// and downloads the file directly, without a login
    url: String,
    /// The web page to save as the link of the new models, such as the page of this model on Printables.
    /// When left out, this is worked out from the url
    link: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportFromPathParams {
    /// Absolute path to a file or folder on the user's computer
    path: String,
    /// Whether to also import the folders inside a folder, each as a group of its own. Defaults to false
    #[serde(default)]
    recursive: bool,
    /// The web page to save as the link of the new models
    link: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateUploadLinkParams {
    /// The web page to save as the link of the uploaded models
    link: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct UploadLink {
    command: String,
    how_to_use: &'static str,
    valid_for_minutes: u64,
    accepted_file_types: Vec<&'static str>,
    /// For all files in the upload together
    max_size_gib: usize,
}

#[tool_router(router = import_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Download a model file from a URL and add it to the library. \
The URL has to lead directly to an stl, obj, step, stp, 3mf, gcode or zip file of at most 2 GiB: pages of websites like Printables or MakerWorld don't work. \
A zip becomes a group with all models in it. Returns the ids of the models, also of those that were in the library already",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = true)
    )]
    async fn import_from_url(
        &self,
        Parameters(params): Parameters<ImportFromUrlParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ImportSummary>, ToolError>
    {
        let caller = caller(&context)?;
        let link = check_link(params.link)?;

        // Deleted when this function ends
        let folder = temp_folder()?;
        let download = download_public_file(&params.url, self.shared.options.allow_private_urls, folder.path())
            .await
            .map_err(download_error)?;

        let options = ImportOptions {
            link: link.or(download.source_uri).or_else(|| link_from_url(&params.url)),
            recursive: false,
            use_original_files: false,
            busy_timeout: BUSY_TIMEOUT,
        };

        Ok(Json(import_paths(&self.shared, &caller.user, &[PathBuf::from(download.path)], options).await?))
    }

    #[tool(
        description = "Import a model file (stl, obj, step, stp, 3mf or gcode), a zip file, or a folder from the user's computer. \
A zip or folder becomes a group with all models in it. The original files are never moved or deleted. \
Returns the ids of the models, also of those that were in the library already",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn import_from_path(
        &self,
        Parameters(params): Parameters<ImportFromPathParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ImportSummary>, ToolError>
    {
        let caller = caller(&context)?;
        check_not_on_network(&params.path)?;
        let path = PathBuf::from(&params.path);

        if !path.is_absolute() {
            return Err(ToolError::new(
                "The path has to be absolute, starting from the root or a drive letter. A ~ for the home folder doesn't work",
            ));
        }

        let options = ImportOptions {
            link: check_link(params.link)?,
            recursive: params.recursive,
            use_original_files: self.app_state().get_configuration().default_enabled_import_as_path,
            busy_timeout: BUSY_TIMEOUT,
        };

        Ok(Json(import_paths(&self.shared, &caller.user, &[path], options).await?))
    }

    #[tool(
        description = "Get a command that uploads model files from the user's computer to the library, for when only a local file is available. \
It works once and within 10 minutes, and needs no token, so don't share it. \
An upload that is refused at once, for example because of its file type, doesn't use it up. \
Revoking any of the user's access tokens that can edit or delete also ends the link",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_upload_link(
        &self,
        Parameters(params): Parameters<CreateUploadLinkParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<UploadLink>, ToolError>
    {
        let caller = caller(&context)?;
        let link = check_link(params.link)?;

        let token_ids = get_token_ids(&self.shared, &caller.user, McpAccess::Edit).await?;
        let secret = self.shared.tickets.add(caller.user.id, token_ids, Purpose::Upload { link });

        Ok(Json(UploadLink {
            // The base URL has no characters that are special inside quotes
            command: format!("curl -F \"file=@/path/to/model.stl\" \"{}{}/{}\"", caller.base_url, UPLOAD_PATH, secret),
            how_to_use: UPLOAD_HELP,
            valid_for_minutes: TICKET_LIFETIME.as_secs() / 60,
            accepted_file_types: MODEL_FILE_TYPES.to_vec(),
            max_size_gib: MAX_UPLOAD_GIB,
        }))
    }
}

/// Links are opened by the user, so only web pages are allowed.
fn check_link(link: Option<String>) -> Result<Option<String>, ToolError>
{
    let Some(link) = link.map(|link| link.trim().to_string()).filter(|link| !link.is_empty()) else {
        return Ok(None);
    };

    if !is_web_link(&link) {
        return Err(ToolError::new(format!(
            "link has to start with http:// or https://, and be at most {MAX_LINK_LENGTH} characters long"
        )));
    }

    Ok(Some(link))
}

fn is_web_link(link: &str) -> bool
{
    let lowercase = link.to_lowercase();

    (lowercase.starts_with("http://") || lowercase.starts_with("https://"))
        && link.chars().count() <= MAX_LINK_LENGTH
        && !link.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Whatever follows the ? can be a secret that gives access to the file, so such a URL isn't saved.
fn link_from_url(url: &str) -> Option<String>
{
    let url = url.trim();
    (is_web_link(url) && !url.contains('?')).then(|| url.to_string())
}

fn download_error(error: ServiceError) -> ToolError
{
    match error {
        // Written for the user by download_public_file
        ServiceError::InternalError(message) => ToolError::new(message),
        ServiceError::DownloadError(error) => {
            eprintln!("Download through MCP failed: {:?}", error);
            ToolError::new(if error.is_timeout() {
                "The download took too long"
            } else {
                "The file could not be downloaded. The website may not exist, be down, or have closed the connection"
            })
        }
        error => error.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_pages_can_be_links()
    {
        assert_eq!(check_link(None).unwrap(), None);
        assert_eq!(check_link(Some("  ".into())).unwrap(), None);
        assert_eq!(check_link(Some(" https://a.com/b ".into())).unwrap().as_deref(), Some("https://a.com/b"));

        for link in ["javascript:alert(1)", "file:///etc/passwd", "a.com", "https://a.com/\nb"] {
            assert!(check_link(Some(link.into())).is_err(), "{link}");
        }
    }

    #[test]
    fn urls_that_may_hold_a_secret_are_not_saved()
    {
        assert_eq!(link_from_url("https://a.com/b.stl").as_deref(), Some("https://a.com/b.stl"));
        assert_eq!(link_from_url("https://a.com/b.stl?token=1"), None);
    }
}
