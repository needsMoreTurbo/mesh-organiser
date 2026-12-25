//! Writes copies of models into a folder, under names that don't replace anything.

use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use db::model::{FileType, Model, ModelFlags};
use service::{
    AppState,
    export_service::{get_model_path_for_blob, get_path_from_model},
    safe_download::safe_file_stem,
};
use tokio::{
    fs::{File, OpenOptions},
    io::AsyncWriteExt,
};

use crate::import_flow::temp_folder;

/// How many taken names are tried before giving up on a model
const MAX_NAME_ATTEMPTS: usize = 1000;

#[derive(Debug)]
pub(crate) struct ExportedModel {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug)]
pub(crate) struct FailedExport {
    pub id: i64,
    pub name: String,
    /// Written for the user, without any path inside the library
    pub reason: String,
}

/// Copies every model into `folder`, which has to exist. A model that fails doesn't stop the others.
/// The library's own files are never handed out, so the copies can be changed freely.
pub(crate) async fn export_to_folder(
    app_state: &AppState,
    models: &[Model],
    folder: &Path,
) -> (Vec<ExportedModel>, Vec<FailedExport>)
{
    let mut exported = Vec::new();
    let mut failed = Vec::new();

    // One at a time, so that only one unpacked copy takes up extra space
    for (model, name) in models.iter().zip(unique_names(models)) {
        match export_model(app_state, model, folder, &name).await {
            Ok(path) => exported.push(ExportedModel { id: model.id, name: model.name.clone(), path }),
            Err(reason) => failed.push(FailedExport { id: model.id, name: model.name.clone(), reason }),
        }
    }

    (exported, failed)
}

/// A file name for each model, in the same order. No two are the same, also on file systems that ignore case.
pub(crate) fn unique_names(models: &[Model]) -> Vec<String>
{
    let mut taken = HashSet::new();

    models
        .iter()
        .map(|model| {
            let stem = safe_file_stem(&model.name);
            let extension = extension(model).unwrap_or_else(|| String::from("bin"));

            (0..)
                .map(|number| numbered_name(&stem, number, &extension))
                .find(|name| taken.insert(name.to_lowercase()))
                .unwrap()
        })
        .collect()
}

/// None for a type of file that can't be exported
fn extension(model: &Model) -> Option<String>
{
    let file_type = model.blob.to_file_type().from_zip();

    (file_type != FileType::Unknown).then(|| file_type.to_extension())
}

fn numbered_name(stem: &str, number: usize, extension: &str) -> String
{
    match number {
        0 => format!("{stem}.{extension}"),
        _ => format!("{stem}_{number}.{extension}"),
    }
}

async fn export_model(app_state: &AppState, model: &Model, folder: &Path, name: &str) -> Result<PathBuf, String>
{
    if extension(model).is_none() {
        return Err(String::from("This type of file can't be exported"));
    }

    let source = get_model_path_for_blob(&model.blob, app_state);

    if !tokio::fs::metadata(source).await.is_ok_and(|metadata| metadata.is_file()) {
        return Err(String::from("Its file is missing"));
    }

    // Removed again when this function returns
    let scratch = temp_folder().map_err(|error| error.to_string())?;

    let copy = get_path_from_model(&scratch.path().to_path_buf(), &with_safe_name(model), app_state, false)
        .await
        .map_err(|error| {
            eprintln!("Export of model {} through MCP failed: {:?}", model.id, error);
            String::from("Its file could not be read. The log of Mesh Organiser has the details")
        })?;

    // The messages of these errors don't contain paths
    let save_failed = |error: std::io::Error| format!("The copy could not be saved: {error}");

    let (path, mut file) = reserve(folder, name).await.map_err(save_failed)?;

    let filled = async {
        tokio::io::copy(&mut File::open(&copy).await?, &mut file).await?;
        file.flush().await
    }
    .await;

    if let Err(error) = filled {
        drop(file);

        if let Err(e) = tokio::fs::remove_file(&path).await {
            eprintln!("Failed to remove a partly exported file: {e}");
        }

        return Err(save_failed(error));
    }

    Ok(path)
}

/// The exporter names its copy after the model, which fails for names that are too long, for example.
/// It only looks at the name and the file of a model.
fn with_safe_name(model: &Model) -> Model
{
    Model {
        id: model.id,
        name: safe_file_stem(&model.name),
        blob: model.blob.clone(),
        link: None,
        description: None,
        added: String::new(),
        last_modified: String::new(),
        group: None,
        labels: Vec::new(),
        flags: ModelFlags::empty(),
        unique_global_id: String::new(),
    }
}

/// Creates a new, empty file called `name`, or a numbered version of it when that is taken.
async fn reserve(folder: &Path, name: &str) -> std::io::Result<(PathBuf, File)>
{
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));

    for number in 0..MAX_NAME_ATTEMPTS {
        let path = folder.join(numbered_name(stem, number, extension));

        match OpenOptions::new().write(true).create_new(true).open(&path).await {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }

    Err(ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use db::{db_context::setup_db, model::User, model_db, user_db};
    use service::{Configuration, import_service, import_state::ImportState};
    use tempfile::TempDir;

    use super::*;

    struct Library {
        dir: TempDir,
        state: AppState,
        user: User,
        out: PathBuf,
    }

    impl Library {
        async fn new() -> Self
        {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("library");
            let out = dir.path().join("out");
            std::fs::create_dir(&data).unwrap();
            std::fs::create_dir(&out).unwrap();
            let data_path = data.to_str().unwrap().to_string();

            let state = AppState {
                db: Arc::new(setup_db(&data.join("db.sqlite"), &data.join("backups")).await),
                configuration: Mutex::new(Configuration { data_path: data_path.clone(), ..Default::default() }),
                import_mutex: Default::default(),
                app_data_path: data_path,
            };

            let id = user_db::add_user(&state.db, "alice", "alice@example.com", "password").await.unwrap();
            let user = user_db::get_user_by_id(&state.db, id).await.unwrap().unwrap();

            Library { dir, state, user, out }
        }

        /// Imports a new file with these contents, and returns the model under the given name.
        async fn add(&self, name: &str, contents: &str) -> Model
        {
            self.add_file(name, contents, false).await
        }

        async fn add_file(&self, name: &str, contents: &str, use_original: bool) -> Model
        {
            let path = self.dir.path().join("source.stl");
            std::fs::write(&path, contents).unwrap();

            let import = ImportState::new(None, false, false, use_original, self.user.clone());
            let import = import_service::import_path(path.to_str().unwrap(), &self.state, import).await.unwrap();
            let id = import.imported_models[0].model_ids[0];

            let mut model =
                model_db::get_models_via_ids(&self.state.db, &self.user, vec![id]).await.unwrap().pop().unwrap();
            model.name = name.to_string();
            model
        }

        fn files(&self) -> Vec<String>
        {
            let mut files: Vec<String> = std::fs::read_dir(&self.out)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            files.sort();
            files
        }
    }

    fn read(exported: &ExportedModel) -> String
    {
        std::fs::read_to_string(&exported.path).unwrap()
    }

    #[tokio::test]
    async fn same_names_get_different_files()
    {
        let library = Library::new().await;
        let models = [library.add("a", "first").await, library.add("a", "second").await];

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(library.files(), ["a.stl", "a_1.stl"]);
        assert_eq!(read(&exported[0]), "first");
        assert_eq!(read(&exported[1]), "second");
        assert_eq!((exported[1].id, exported[1].name.as_str()), (models[1].id, "a"));
    }

    #[tokio::test]
    async fn names_differing_only_in_case_get_different_files()
    {
        let library = Library::new().await;
        let models = [
            library.add("Boat", "first").await,
            library.add("boat", "second").await,
            library.add("BOAT_1", "third").await,
        ];

        assert_eq!(unique_names(&models), ["Boat.stl", "boat_1.stl", "BOAT_1_1.stl"]);

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(library.files(), ["BOAT_1_1.stl", "Boat.stl", "boat_1.stl"]);
        assert_eq!(exported.iter().map(read).collect::<Vec<_>>(), ["first", "second", "third"]);
    }

    #[tokio::test]
    async fn existing_file_is_not_overwritten()
    {
        let library = Library::new().await;
        let models = [library.add("a", "model").await];
        std::fs::write(library.out.join("a.stl"), "mine").unwrap();

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(exported[0].path, library.out.join("a_1.stl"));
        assert_eq!(read(&exported[0]), "model");
        assert_eq!(std::fs::read_to_string(library.out.join("a.stl")).unwrap(), "mine");
    }

    #[tokio::test]
    async fn missing_file_is_reported_and_others_export()
    {
        let library = Library::new().await;
        let models = [library.add("gone", "first").await, library.add("kept", "second").await];
        std::fs::remove_file(get_model_path_for_blob(&models[0].blob, &library.state)).unwrap();

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert_eq!(library.files(), ["kept.stl"]);
        assert_eq!(read(&exported[0]), "second");
        assert_eq!(failed.len(), 1);
        assert_eq!((failed[0].id, failed[0].name.as_str()), (models[0].id, "gone"));
        assert_eq!(failed[0].reason, "Its file is missing");
    }

    #[tokio::test]
    async fn damaged_file_leaves_nothing_behind()
    {
        let library = Library::new().await;
        let models = [library.add("broken", "first").await];
        std::fs::write(get_model_path_for_blob(&models[0].blob, &library.state), "not a zip").unwrap();

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(exported.is_empty());
        assert!(library.files().is_empty());
        assert!(!failed[0].reason.contains(library.dir.path().to_str().unwrap()), "{}", failed[0].reason);
    }

    #[tokio::test]
    async fn altered_file_is_not_exported()
    {
        let library = Library::new().await;
        let models = [library.add("altered", "first").await];
        let path = get_model_path_for_blob(&models[0].blob, &library.state);
        let mut contents = std::fs::read(&path).unwrap();
        // The checksum of the unpacked file
        let directory = contents.windows(4).rposition(|bytes| bytes == b"PK\x01\x02").unwrap();
        contents[directory + 16] ^= 1;
        std::fs::write(&path, contents).unwrap();

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(exported.is_empty() && library.files().is_empty());
        assert_eq!(failed.len(), 1);
    }

    #[tokio::test]
    async fn odd_names_become_safe()
    {
        let library = Library::new().await;
        let long = "é".repeat(500);
        let mut models = Vec::new();

        for (number, name) in ["../../escape", "NUL", "", "..", "a:b\n?", long.as_str()].into_iter().enumerate() {
            models.push(library.add(name, &number.to_string()).await);
        }

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(failed.is_empty(), "{failed:?}");
        let names: Vec<_> =
            exported.iter().map(|model| model.path.file_name().unwrap().to_str().unwrap().to_string()).collect();
        assert_eq!(names[..5], ["escape.stl", "_NUL.stl", "model.stl", "model_1.stl", "a b.stl"]);
        assert_eq!(names[5], format!("{}.stl", "é".repeat(75)));

        for (number, model) in exported.iter().enumerate() {
            assert_eq!(model.path.parent(), Some(library.out.as_path()));
            assert_eq!(read(model), number.to_string());
        }
    }

    #[tokio::test]
    async fn original_is_not_touched()
    {
        let library = Library::new().await;
        // One in the library's own storage, and one that the library uses where the user has it
        let models = [library.add("copied", "first").await, library.add_file("linked", "second", true).await];
        let sources: Vec<PathBuf> =
            models.iter().map(|model| get_model_path_for_blob(&model.blob, &library.state)).collect();
        assert_eq!(sources[1], library.dir.path().join("source.stl"));
        let before: Vec<Vec<u8>> = sources.iter().map(|path| std::fs::read(path).unwrap()).collect();

        let (exported, failed) = export_to_folder(&library.state, &models, &library.out).await;

        assert!(failed.is_empty(), "{failed:?}");

        for ((model, source), before) in exported.iter().zip(&sources).zip(before) {
            assert_ne!(&model.path, source);
            std::fs::write(&model.path, "changed by a slicer").unwrap();
            assert_eq!(std::fs::read(source).unwrap(), before);
        }
    }
}
