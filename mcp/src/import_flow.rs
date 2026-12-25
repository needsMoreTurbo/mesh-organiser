//! Imports files for a user and tells what came of it. Used by the import tools and by upload links.

use std::{
    collections::{HashSet, VecDeque},
    fmt::{Debug, Display, Formatter},
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use db::{
    model::{Blob, Model, User},
    model_db::{self, ModelFilterOptions},
};
use futures::{AsyncReadExt as _, FutureExt};
use schemars::JsonSchema;
use serde::Serialize;
use service::{
    AppState, ServiceError, export_service::get_image_path_for_blob, import_service, import_state::ImportState, open_zip,
    safe_download::MODEL_FILE_TYPES, thumbnail_service,
};
use tempfile::TempDir;
use tokio::sync::Mutex;

use crate::{Shared, dto::NamedRef, error::ToolError};

const MAX_LISTED: usize = 100;
const MAX_NAME_LENGTH: usize = 200;
const MAX_FOLDER_ENTRIES: usize = 20_000;

/// Each file is read into memory as a whole
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

// A small zip can unpack to more than fits in memory or on disk
const MAX_ZIP_ENTRIES: usize = 20_000;
const MAX_UNPACKED_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub(crate) enum ImportError {
    /// Something is wrong with what the user wants to import. The message is for them.
    Refused(String),
    Busy,
    /// The reason was logged.
    Failed,
}

impl ImportError {
    fn refused(message: impl Into<String>) -> Self
    {
        ImportError::Refused(message.into())
    }

    pub fn failed(detail: impl Debug) -> Self
    {
        eprintln!("Import through MCP failed: {:?}", detail);
        ImportError::Failed
    }
}

impl Display for ImportError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result
    {
        f.write_str(match self {
            ImportError::Refused(message) => message,
            ImportError::Busy => "Another import is running. Try again when it is done",
            ImportError::Failed => "Something went wrong in Mesh Organiser. Its log has the details",
        })
    }
}

impl From<ImportError> for ToolError {
    fn from(error: ImportError) -> Self
    {
        ToolError::new(error.to_string())
    }
}

/// A list that may be too long to return
#[derive(Serialize, JsonSchema)]
pub(crate) struct Listed<T> {
    pub total: usize,
    /// At most the first 100
    pub items: Vec<T>,
}

impl<T> Listed<T> {
    fn new(items: impl IntoIterator<Item = T>) -> Self
    {
        let mut items: Vec<T> = items.into_iter().collect();
        let total = items.len();
        items.truncate(MAX_LISTED);
        Listed { total, items }
    }
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ImportSummary {
    /// Models that were added to the library
    pub imported: Listed<NamedRef>,
    /// Models that were not added again, because the library already had exactly the same file
    pub already_in_library: Listed<NamedRef>,
    /// A group is made for each zip file or folder. Models that already were in another group stay there
    pub groups_created: Listed<NamedRef>,
    /// Files that are not models
    pub skipped_files: Listed<String>,
    /// Models that have no thumbnail. Their file may be damaged, or a problem with another model in this import stopped it
    pub without_thumbnail: Listed<NamedRef>,
    /// What went wrong. Everything listed above was still imported
    pub failures: Listed<String>,
    /// True if the library uses the original files instead of a copy, as the user has set. These files have to stay where they are
    pub uses_original_files: bool,
}

pub(crate) struct ImportOptions {
    /// Saved as the link of each new model
    pub link: Option<String>,
    /// Also import the folders inside a folder
    pub recursive: bool,
    /// Let the library use the files where they are. Never set this for temporary files
    pub use_original_files: bool,
    /// How long to wait for an import that is already running, by anyone
    pub busy_timeout: Duration,
}

/// On Windows, only opening such a path already sends the user's login to the other computer, which can be anywhere.
/// Someone could have an assistant do that with a text it reads.
pub(crate) fn check_not_on_network(path: &str) -> Result<(), ToolError>
{
    if cfg!(windows) && is_network_path(path) {
        return Err(ToolError::new("Paths on another computer can't be used directly. Use a mapped drive with a letter instead"));
    }

    Ok(())
}

/// Also true for the special `\\?\` and `\\.\` paths of Windows, which can lead to other computers too.
fn is_network_path(path: &str) -> bool
{
    let is_slash = |c: char| c == '/' || c == '\\';
    path.starts_with(is_slash) && path[1..].starts_with(is_slash)
}

/// The web server regularly deletes older folders that start with "meshorganiser_". A slow upload may still need this one,
/// which is deleted when it is dropped.
pub(crate) fn temp_folder() -> Result<TempDir, ImportError>
{
    tempfile::Builder::new().prefix("mesh-organiser-mcp-").tempdir().map_err(ImportError::failed)
}

/// Imports files and folders. The originals are never moved or deleted.
/// This is only an error if nothing was imported. Otherwise the summary says what went wrong.
pub(crate) async fn import_paths(
    shared: &Shared,
    user: &User,
    paths: &[PathBuf],
    options: ImportOptions,
) -> Result<ImportSummary, ImportError>
{
    let app_state = shared.host.app_state();
    let mut import = Import::default();
    let mut checked = Vec::new();

    // Unpacking a large zip to check it takes a while, so this doesn't hold up other imports
    for path in paths {
        match check_path(path, options.recursive).await {
            Ok(contents) => checked.push((path, contents)),
            Err(error) if paths.len() == 1 => return Err(error),
            Err(error) => import.add_failure(path, error),
        }
    }

    if !checked.is_empty() {
        // Held for all paths, so that nobody else adds the same models at the same time
        let _lock = tokio::time::timeout(options.busy_timeout, app_state.import_mutex.lock())
            .await
            .map_err(|_| ImportError::Busy)?;

        let known_ids = get_model_ids(&app_state, user).await?;

        for (path, contents) in checked {
            match import.add_path(&app_state, user, path, contents, &options, &known_ids).await {
                Ok(()) => {}
                Err(error) if paths.len() == 1 => return Err(error),
                Err(error) => import.add_failure(path, error),
            }
        }
    }

    if import.models.is_empty() {
        return Err(ImportError::Refused(import.failures.join("\n")));
    }

    let without_thumbnail = generate_thumbnails(&app_state, user, &import.models).await;
    shared.host.library_changed(user.id);

    let (old, new): (Vec<&Model>, Vec<&Model>) = import.models.iter().partition(|model| import.known.contains(&model.id));

    Ok(ImportSummary {
        imported: Listed::new(new.into_iter().map(named)),
        already_in_library: Listed::new(old.into_iter().map(named)),
        groups_created: Listed::new(import.groups),
        skipped_files: Listed::new(import.skipped),
        without_thumbnail: Listed::new(without_thumbnail),
        failures: Listed::new(import.failures),
        uses_original_files: import.used_original_files,
    })
}

#[derive(Default)]
struct Import {
    models: Vec<Model>,
    /// Which of the models were in the library already
    known: HashSet<i64>,
    groups: Vec<NamedRef>,
    skipped: Vec<String>,
    failures: Vec<String>,
    used_original_files: bool,
}

impl Import {
    fn add_failure(&mut self, path: &Path, error: ImportError)
    {
        self.failures.push(format!("{}: {}", shorten(&file_name(path)), error));
    }

    async fn add_path(
        &mut self,
        app_state: &AppState,
        user: &User,
        path: &Path,
        contents: Contents,
        options: &ImportOptions,
        known_ids: &HashSet<i64>,
    ) -> Result<(), ImportError>
    {
        // There is no file to use for a model inside a zip
        let use_original_files = options.use_original_files && !contents.is_zip;

        // The second false is delete_after_import. The user's own setting for it is ignored on purpose
        let state = ImportState::new(options.link.clone(), options.recursive, false, use_original_files, user.clone());
        let state = Arc::new(Mutex::new(state));

        // Not import_path, because that only returns what was imported if everything went well
        let result = import_service::import_path_inner(&path.to_string_lossy(), app_state, state.clone()).await;
        let mut state = state.lock().await;

        let ids: Vec<i64> = state.imported_models.iter().flat_map(|set| set.model_ids.clone()).collect();
        let failed_count = contents.model_count.saturating_sub(ids.len());

        if ids.is_empty() {
            result.map_err(describe)?;
            return Err(ImportError::refused("The files could not be read"));
        }

        self.used_original_files |= use_original_files;
        self.skipped.extend(contents.skipped);

        let models = get_models(app_state, user, ids).await?;
        self.known.extend(models.iter().map(|model| model.id).filter(|id| known_ids.contains(id)));

        // Without a group, trying again still puts all of them in one
        let result = match result {
            Ok(()) => {
                leave_in_their_group(&mut state, &models);
                state.create_groups_from_all_sets(app_state).await.map(|_| ())
            }
            error => error,
        };

        self.groups.extend(state.imported_models.iter().filter_map(|set| {
            Some(NamedRef { id: set.group_id?, name: shorten(set.group_name.as_deref()?) })
        }));

        let seen: HashSet<i64> = self.models.iter().map(|model| model.id).collect();
        self.models.extend(models.into_iter().filter(|model| !seen.contains(&model.id)));

        if let Err(error) = result {
            self.failures.push(format!("The import stopped early. {}", describe(error)));
        } else if failed_count > 0 {
            self.failures.push(format!(
                "{} of {} files could not be imported. They can't be read, or are copies of each other",
                failed_count, contents.model_count
            ));
        }

        Ok(())
    }
}

/// An import doesn't move models out of a group, because the user may have put them there.
fn leave_in_their_group(state: &mut ImportState, models: &[Model])
{
    let mut ungrouped: HashSet<i64> =
        models.iter().filter(|model| model.group.is_none()).map(|model| model.id).collect();

    // Taken out once used, as the same file can be in several folders
    for set in &mut state.imported_models {
        set.model_ids.retain(|id| ungrouped.remove(id));
    }
}

async fn get_models(app_state: &AppState, user: &User, ids: Vec<i64>) -> Result<Vec<Model>, ImportError>
{
    model_db::get_models_via_ids(&app_state.db, user, ids).await.map_err(ImportError::failed)
}

async fn get_model_ids(app_state: &AppState, user: &User) -> Result<HashSet<i64>, ImportError>
{
    let options = ModelFilterOptions { page: 1, page_size: u32::MAX, ..Default::default() };
    let models = model_db::get_models(&app_state.db, user, options).await.map_err(ImportError::failed)?;

    Ok(models.items.into_iter().map(|model| model.id).collect())
}

/// Returns the models that have no thumbnail afterwards. The models are imported either way.
async fn generate_thumbnails(app_state: &AppState, user: &User, models: &[Model]) -> Vec<NamedRef>
{
    let blobs: Vec<&Blob> = models.iter().map(|model| &model.blob).collect();
    let mut state = ImportState::new(None, false, false, false, user.clone());

    // Files that can't be parsed are skipped, but may also cause a panic
    let result = AssertUnwindSafe(thumbnail_service::generate_thumbnails(&blobs, app_state, false, &mut state))
        .catch_unwind()
        .await;

    if !matches!(result, Ok(Ok(()))) {
        eprintln!("Failed to generate thumbnails for an import through MCP: {:?}", result);
    }

    models.iter().filter(|model| !get_image_path_for_blob(&model.blob, app_state).exists()).map(named).collect()
}

fn describe(error: ServiceError) -> ImportError
{
    match error {
        ServiceError::ZipError(_) => damaged_zip(),
        error => ImportError::failed(error),
    }
}

fn named(model: &Model) -> NamedRef
{
    NamedRef { id: model.id, name: shorten(&model.name) }
}

// Names can come from inside a zip, where they can be as long as a book
fn shorten(name: &str) -> String
{
    match name.char_indices().nth(MAX_NAME_LENGTH) {
        Some((end, _)) => format!("{}...", &name[..end]),
        None => name.to_string(),
    }
}

fn file_name(path: &Path) -> String
{
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// What an import will find at a path
#[derive(Default)]
struct Contents {
    is_zip: bool,
    model_count: usize,
    skipped: Vec<String>,
}

/// The import service silently skips or panics on some of these problems.
async fn check_path(path: &Path, recursive: bool) -> Result<Contents, ImportError>
{
    if path.to_str().is_none() {
        return Err(unreadable_name(path));
    }

    let metadata = tokio::fs::metadata(path).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => ImportError::refused("There is no file or folder at this path"),
        std::io::ErrorKind::PermissionDenied => ImportError::refused("Mesh Organiser is not allowed to read this path"),
        _ => ImportError::failed(e),
    })?;

    if metadata.is_dir() {
        let path = path.to_path_buf();
        return tokio::task::spawn_blocking(move || check_folder(&path, recursive)).await.map_err(ImportError::failed)?;
    }

    // Reading from something like a pipe could wait forever
    if !metadata.is_file() {
        return Err(ImportError::refused("This is not a file or folder"));
    }

    if path.extension().is_some_and(|extension| extension == "zip") {
        return check_zip(path).await;
    }

    if !import_service::is_supported_extension(&path.to_path_buf()) {
        return Err(ImportError::refused(match path.extension() {
            Some(extension) if extension.eq_ignore_ascii_case("zip") => {
                String::from("The name of a zip file has to end with .zip in lowercase")
            }
            _ => format!("This is not a model file. These can be imported: {}", MODEL_FILE_TYPES.join(", ")),
        }));
    }

    if metadata.len() == 0 {
        return Err(ImportError::refused("This file is empty"));
    }

    if metadata.len() > MAX_FILE_BYTES {
        return Err(ImportError::refused("This file is too large. The limit is 1 GiB for each file"));
    }

    // These are zip files too
    if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("3mf")) {
        open_zip(path).await.map_err(zip_error)?;
    }

    Ok(Contents { model_count: 1, ..Default::default() })
}

fn check_folder(root: &Path, recursive: bool) -> Result<Contents, ImportError>
{
    let mut contents = Contents::default();
    let mut folders = VecDeque::from([root.to_path_buf()]);
    let mut entry_count = 0;

    while let Some(folder) = folders.pop_front() {
        let relative_name = |path: &Path| shorten(&path.strip_prefix(root).unwrap_or(path).to_string_lossy());

        let Ok(entries) = std::fs::read_dir(&folder) else {
            if folder == root {
                return Err(ImportError::refused("Mesh Organiser is not allowed to read this folder"));
            }
            contents.skipped.push(relative_name(&folder));
            continue;
        };

        for entry in entries {
            let path = entry.map_err(ImportError::failed)?.path();
            entry_count += 1;

            // This also ends a search through links that lead back to a folder above them
            if entry_count > MAX_FOLDER_ENTRIES {
                return Err(ImportError::refused(format!(
                    "This folder has more than {} files. Import the folders inside it one by one", MAX_FOLDER_ENTRIES
                )));
            }

            if path.is_dir() {
                if recursive {
                    if path.to_str().is_none() {
                        return Err(unreadable_name(&path));
                    }
                    folders.push_back(path);
                }
            } else if path.is_file() && import_service::is_supported_extension(&path) {
                if path.to_str().is_none() {
                    return Err(unreadable_name(&path));
                }
                if path.metadata().is_ok_and(|metadata| metadata.len() > MAX_FILE_BYTES) {
                    return Err(ImportError::refused(format!(
                        "The file \"{}\" in this folder is too large. The limit is 1 GiB for each file", relative_name(&path)
                    )));
                }
                contents.model_count += 1;
            } else {
                contents.skipped.push(relative_name(&path));
            }
        }
    }

    if contents.model_count == 0 {
        return Err(ImportError::refused(if recursive {
            "There are no model files in this folder"
        } else {
            "There are no model files directly in this folder. Set recursive to also look in the folders inside it"
        }));
    }

    Ok(contents)
}

async fn check_zip(path: &Path) -> Result<Contents, ImportError>
{
    let mut zip = open_zip(path).await.map_err(zip_error)?;

    if zip.file().entries().len() > MAX_ZIP_ENTRIES {
        return Err(ImportError::refused(format!("This zip file has more than {} files", MAX_ZIP_ENTRIES)));
    }

    let mut contents = Contents { is_zip: true, ..Default::default() };
    let mut unpacked = 0;
    let mut buffer = vec![0; 64 * 1024];

    for index in 0..zip.file().entries().len() {
        let entry = &zip.file().entries()[index];
        let name = entry.filename().as_str().map_err(|_| {
            ImportError::refused("This zip file has file names in an encoding that can't be read. Zip the files again as UTF-8")
        })?;

        if entry.dir().map_err(|_| damaged_zip())? {
            continue;
        }

        if !import_service::is_supported_extension(&PathBuf::from(name)) {
            contents.skipped.push(shorten(name));
            continue;
        }

        contents.model_count += 1;

        // Memory for this is reserved up front, so the size has to be both honest and reasonable
        let size = entry.uncompressed_size();
        unpacked += size.min(MAX_UNPACKED_BYTES + 1);

        if size > MAX_FILE_BYTES || unpacked > MAX_UNPACKED_BYTES {
            return Err(ImportError::refused(
                "This zip file is too large. The limit is 1 GiB for each file inside it, and 4 GiB for all of them together",
            ));
        }

        let mut reader = zip.reader_with_entry(index).await.map_err(|_| damaged_zip())?;
        let mut actual_size = 0;

        loop {
            let count = reader.read(&mut buffer).await.map_err(|_| damaged_zip())?;
            actual_size += count as u64;

            if actual_size > size {
                return Err(damaged_zip());
            } else if count == 0 {
                break;
            }
        }
    }

    if contents.model_count == 0 {
        return Err(ImportError::refused(format!(
            "There are no model files in this zip file. These can be imported: {}", MODEL_FILE_TYPES.join(", ")
        )));
    }

    Ok(contents)
}

fn zip_error(error: ServiceError) -> ImportError
{
    match error {
        ServiceError::FileSystemFault(error) => ImportError::failed(error),
        _ => damaged_zip(),
    }
}

fn damaged_zip() -> ImportError
{
    ImportError::refused("This file is damaged, protected with a password, or not really a zip or 3mf file")
}

fn unreadable_name(path: &Path) -> ImportError
{
    ImportError::refused(format!("The name \"{}\" has characters that can't be read. Rename it first", shorten(&file_name(path))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_paths_are_recognised()
    {
        for path in [r"\\host\share", "//host/share", r"\/host\share", r"\\?\UNC\host\share", r"\\.\pipe\x"] {
            assert!(is_network_path(path), "{path}");
        }

        for path in [r"C:\Prints", "C:/Prints", "/home/me", r"\Prints", "", "é"] {
            assert!(!is_network_path(path), "{path}");
        }
    }
}
