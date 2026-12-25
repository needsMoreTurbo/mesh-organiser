//! Tools that give models back to the user: as copies in a folder, or opened in a slicer.
//! Only for hosts that run on the user's own computer.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use db::{
    model::{McpAccess, Model, ModelFlags, User},
    model_db,
};
use rmcp::{
    Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use service::{AppState, export_service::get_temp_dir, slicer_service, slicer_service::Slicer};
use tokio::task::spawn_blocking;

use super::edit::{CheckedUpdate, owned_models, unique};
use crate::{
    access::{ToolAccess, caller},
    dto::NamedRef,
    error::ToolError,
    export_flow::{ExportedModel, FailedExport, export_to_folder},
    import_flow::check_not_on_network,
    server::MeshServer,
};

const MAX_EXPORTED_MODELS: usize = 100;
/// Lower, so that a misunderstanding can't open hundreds of files
const MAX_OPENED_MODELS: usize = 20;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlicerName {
    PrusaSlicer,
    OrcaSlicer,
    Cura,
    BambuStudio,
    SnapmakerOrca,
    /// The program set as custom slicer in the settings of Mesh Organiser
    Custom,
}

impl From<Slicer> for SlicerName {
    fn from(slicer: Slicer) -> Self
    {
        match slicer {
            Slicer::PrusaSlicer => SlicerName::PrusaSlicer,
            Slicer::OrcaSlicer => SlicerName::OrcaSlicer,
            Slicer::Cura => SlicerName::Cura,
            Slicer::BambuStudio => SlicerName::BambuStudio,
            Slicer::SnapmakerOrca => SlicerName::SnapmakerOrca,
            Slicer::Custom => SlicerName::Custom,
        }
    }
}

impl From<SlicerName> for Slicer {
    fn from(name: SlicerName) -> Self
    {
        match name {
            SlicerName::PrusaSlicer => Slicer::PrusaSlicer,
            SlicerName::OrcaSlicer => Slicer::OrcaSlicer,
            SlicerName::Cura => Slicer::Cura,
            SlicerName::BambuStudio => Slicer::BambuStudio,
            SlicerName::SnapmakerOrca => Slicer::SnapmakerOrca,
            SlicerName::Custom => Slicer::Custom,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExportModelsParams {
    /// Ids of the models to export, 1 to 100
    model_ids: Vec<i64>,
    /// Full path of the folder to put the copies in. It is created if its parent folder exists. Needs a token with edit
    /// access. Leave out to use a temporary folder
    folder: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenInSlicerParams {
    /// Ids of the models to open, 1 to 20
    model_ids: Vec<i64>,
    /// Which slicer to open them in. Leave out for the one chosen in Settings. This doesn't change that setting
    slicer: Option<SlicerName>,
}

#[derive(Serialize, JsonSchema)]
struct ExportedFile {
    id: i64,
    name: String,
    /// Full path of the copy
    path: String,
}

#[derive(Serialize, JsonSchema)]
struct NotExported {
    id: i64,
    name: String,
    reason: String,
}

impl From<FailedExport> for NotExported {
    fn from(failed: FailedExport) -> Self
    {
        NotExported { id: failed.id, name: failed.name, reason: failed.reason }
    }
}

#[derive(Serialize, JsonSchema)]
struct ExportedModels {
    /// The folder the copies are in
    folder: String,
    models: Vec<ExportedFile>,
    /// Models that could not be exported
    failed: Vec<NotExported>,
    /// Models that were marked as printed now, as the settings ask for exported models
    marked_printed: Vec<i64>,
    note: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct OpenedModels {
    slicer: SlicerName,
    /// The models the slicer was started with
    models: Vec<NamedRef>,
    /// Models that could not be opened
    failed: Vec<NotExported>,
    /// Models that were marked as printed now, as the settings ask for exported models
    marked_printed: Vec<i64>,
    note: String,
}

/// The slicers that can be opened on this computer.
pub(super) async fn detect_slicers(custom_slicer_path: String) -> Result<Vec<SlicerName>, ToolError>
{
    let slicers = spawn_blocking(move || slicer_service::installed_slicers(&custom_slicer_path))
        .await
        .map_err(ToolError::internal)?;

    Ok(slicers.into_iter().map(SlicerName::from).collect())
}

/// The ids without duplicates, at least one and at most `max`.
fn checked_ids(ids: &[i64], max: usize) -> Result<Vec<i64>, ToolError>
{
    let ids = unique(ids);

    if ids.is_empty() || ids.len() > max {
        return Err(ToolError::new(format!("model_ids takes 1 to {max} models per call")));
    }

    Ok(ids)
}

/// The named slicer, or the one from Settings, if it is installed.
async fn chosen_slicer(app_state: &AppState, named: Option<SlicerName>) -> Result<SlicerName, ToolError>
{
    let configuration = app_state.get_configuration();
    let wanted = named.or_else(|| configuration.slicer.map(SlicerName::from));
    let installed = detect_slicers(configuration.custom_slicer_path).await?;

    if let Some(slicer) = wanted.filter(|slicer| installed.contains(slicer)) {
        return Ok(slicer);
    }

    let problem = match wanted {
        Some(slicer) if named.is_some() => format!("{slicer:?} is not installed"),
        Some(slicer) => format!("{slicer:?}, the slicer chosen in the settings of Mesh Organiser, is not installed"),
        None => String::from("No slicer is chosen in the settings of Mesh Organiser"),
    };
    let choice = if installed.is_empty() {
        String::from(
            "No installed slicer was found. The user can set the path of one as custom slicer in the settings of Mesh Organiser",
        )
    } else {
        let names: Vec<String> = installed.iter().map(|slicer| format!("{slicer:?}")).collect();
        format!("Installed, to be named with slicer: {}", names.join(", "))
    };

    Err(ToolError::new(format!("{problem}; nothing was opened. {choice}")))
}

/// A new folder that is only used by this call. The app removes these at startup, once they are old.
async fn temporary_folder() -> Result<PathBuf, ToolError>
{
    // The name from get_temp_dir has a timestamp, which two calls at once can share on some systems
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let action = format!("mcp_export_{}", COUNT.fetch_add(1, Ordering::Relaxed));

    spawn_blocking(move || get_temp_dir(&action)).await.map_err(ToolError::internal)
}

/// Whether both lead to the same folder. Comparing the files also covers file systems that ignore case.
fn same_folder(a: &Path, b: &Path) -> bool
{
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if let (Ok(a), Ok(b)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return a.dev() == b.dev() && a.ino() == b.ino();
        }
    }

    a == b
}

/// The folders where Mesh Organiser keeps the library, with symlinks resolved.
fn library_folders(app_state: &AppState) -> Vec<PathBuf>
{
    let data = PathBuf::from(app_state.get_configuration().data_path);
    let app_data = PathBuf::from(&app_state.app_data_path);

    // The folders inside can be links to somewhere else
    [data.join("models"), data.join("resources"), app_data.join("images"), data, app_data]
        .into_iter()
        .filter_map(|folder| std::fs::canonicalize(folder).ok())
        .collect()
}

/// Checks the folder the user named, and creates it if it is new. Nothing is created when it is refused.
fn prepare_folder(folder: &str, app_state: &AppState) -> Result<PathBuf, ToolError>
{
    check_not_on_network(folder)?;
    let folder = PathBuf::from(folder);

    if !folder.is_absolute() {
        return Err(ToolError::new("folder must be a full path, such as one starting at the home folder of the user"));
    }

    let unusable = |error: std::io::Error| ToolError::new(format!("The folder can't be used: {error}"));
    let no_parent = || ToolError::new("The folder can't be created, because the folder it should be in doesn't exist");

    // Where it really is, following any links
    let (resolved, exists) = match std::fs::canonicalize(&folder) {
        Ok(resolved) if resolved.is_dir() => (resolved, true),
        Ok(_) => return Err(ToolError::new("folder is a file, not a folder")),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) else {
                return Err(no_parent());
            };
            let parent = std::fs::canonicalize(parent).map_err(|_| no_parent())?;
            (parent.join(name), false)
        }
        Err(error) => return Err(unusable(error)),
    };

    let protected = library_folders(app_state);

    if resolved.ancestors().any(|ancestor| protected.iter().any(|library| same_folder(ancestor, library))) {
        return Err(ToolError::new(
            "That folder belongs to the library of Mesh Organiser, so nothing was exported. Choose a folder outside of it",
        ));
    }

    if !exists {
        // Fails on a link that leads nowhere, instead of following it
        std::fs::create_dir(&folder).map_err(unusable)?;
    }

    Ok(folder)
}

impl MeshServer {
    /// Marks exported models as printed, if the settings ask for that and the token may change the library.
    /// Returns the models that were marked, and a note if that failed.
    async fn mark_printed(
        &self,
        app_state: &AppState,
        user: &User,
        access: McpAccess,
        exported: &[ExportedModel],
    ) -> (Vec<i64>, Option<&'static str>)
    {
        let mut marked = Vec::new();

        if access < McpAccess::Edit
            || !app_state.get_configuration().label_exported_model_as_printed
            || exported.is_empty()
        {
            return (marked, None);
        }

        let ids: Vec<i64> = exported.iter().map(|model| model.id).collect();
        let failure = "Not all models could be marked as printed. The log of Mesh Organiser has the details";

        let _editing = self.shared.edit_lock.lock().await;
        // Leaves out models that were deleted in the meantime
        let models: Vec<Model> = match model_db::get_models_via_ids(&app_state.db, user, ids).await {
            Ok(models) => models,
            Err(error) => {
                eprintln!("Failed to mark exported models as printed: {error:?}");
                return (marked, Some(failure));
            }
        };
        let mut note = None;

        for model in models.iter().filter(|model| !model.flags.contains(ModelFlags::Printed)) {
            // Errors are logged when they are made
            match CheckedUpdate::printed(model.id).apply(&app_state.db, user).await {
                Ok(_) => marked.push(model.id),
                Err(_) => note = Some(failure),
            }
        }

        if !marked.is_empty() {
            self.shared.host.library_changed(user.id);
        }

        (marked, note)
    }
}

#[tool_router(router = export_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Save copies of up to 100 models as files on the user's computer, to use outside Mesh Organiser. \
Without folder they go to a temporary folder; naming a folder needs edit access. No existing file is overwritten, \
and the library is not changed, except that exported models may be marked as printed if the user's settings ask for that.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn export_models(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<ExportModelsParams>,
    ) -> Result<Json<ExportedModels>, ToolError>
    {
        let caller = caller(&context)?;
        let user = &caller.user;

        if params.folder.is_some() {
            let needed =
                ToolAccess { name: "export_models with a folder", access: McpAccess::Edit, capability: None };
            needed.check(caller.access, self.shared.host.capabilities())?;
        }

        let app_state = self.app_state();
        let ids = checked_ids(&params.model_ids, MAX_EXPORTED_MODELS)?;
        let models = owned_models(&app_state.db, user, &ids).await?;

        let temporary = params.folder.is_none();
        let folder = match params.folder {
            Some(folder) => {
                let app_state = app_state.clone();
                spawn_blocking(move || prepare_folder(&folder, &app_state)).await.map_err(ToolError::internal)??
            }
            None => temporary_folder().await?,
        };

        let (exported, failed) = export_to_folder(&app_state, &models, &folder).await;
        let (marked_printed, problem) = self.mark_printed(&app_state, user, caller.access, &exported).await;

        let temporary = temporary.then_some(
            "This is a temporary folder. Mesh Organiser removes it when it starts, once it is over 5 minutes old, \
so copy anything worth keeping",
        );
        let notes: Vec<&str> = [temporary, problem].into_iter().flatten().collect();

        Ok(Json(ExportedModels {
            folder: folder.to_string_lossy().into_owned(),
            models: exported
                .into_iter()
                .map(|model| ExportedFile {
                    id: model.id,
                    name: model.name,
                    path: model.path.to_string_lossy().into_owned(),
                })
                .collect(),
            failed: failed.into_iter().map(NotExported::from).collect(),
            marked_printed,
            note: (!notes.is_empty()).then(|| notes.join(". ")),
        }))
    }

    #[tool(
        description = "Open up to 20 models in a slicer on the user's computer, which starts the program. \
The slicer gets copies, so the library's files stay as they are. library_overview lists the installed slicers.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = true)
    )]
    async fn open_in_slicer(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<OpenInSlicerParams>,
    ) -> Result<Json<OpenedModels>, ToolError>
    {
        let caller = caller(&context)?;
        let user = &caller.user;
        let app_state = self.app_state();
        let ids = checked_ids(&params.model_ids, MAX_OPENED_MODELS)?;
        let models = owned_models(&app_state.db, user, &ids).await?;
        let slicer = chosen_slicer(&app_state, params.slicer).await?;

        let folder = temporary_folder().await?;
        let (exported, failed) = export_to_folder(&app_state, &models, &folder).await;

        if exported.is_empty() {
            let reasons: Vec<String> =
                failed.iter().map(|model| format!("model {}: {}", model.id, model.reason)).collect();

            return Err(ToolError::new(format!("Nothing was opened; {}", reasons.join("; "))));
        }

        let paths: Vec<PathBuf> = exported.iter().map(|model| model.path.clone()).collect();
        let host = self.shared.host.clone();

        // A panic ends up in the error of the thread
        let started = match spawn_blocking(move || host.open_in_slicer(slicer.into(), paths)).await {
            Ok(result) => result.map_err(|error| format!("{error:?}")),
            Err(error) => Err(format!("{error:?}")),
        };

        if let Err(error) = started {
            eprintln!("Failed to open a slicer through MCP: {error}");

            return Err(ToolError::new(format!(
                "{slicer:?} could not be started. The log of Mesh Organiser has the details. The copies are in {}",
                folder.display()
            )));
        }

        let (marked_printed, problem) = self.mark_printed(&app_state, user, caller.access, &exported).await;
        let mut note = String::from("The slicer was started. This doesn't tell whether it has loaded the files");

        if let Some(problem) = problem {
            note = format!("{note}. {problem}");
        }

        Ok(Json(OpenedModels {
            slicer,
            models: exported.into_iter().map(|model| NamedRef { id: model.id, name: model.name }).collect(),
            failed: failed.into_iter().map(NotExported::from).collect(),
            marked_printed,
            note,
        }))
    }
}
