mod common;

use std::path::{Path, PathBuf};

use common::{TestLibrary, TestServer};
use db::{model::ModelFlags, model_db};
use serde_json::{Value, json};
use service::slicer_service::Slicer;

/// The desktop app with the custom slicer chosen, and an existing file as its program.
async fn library() -> TestLibrary
{
    let library = TestLibrary::new().await;
    let program = library.file_path("slicer");
    std::fs::write(&program, "").unwrap();

    {
        let mut configuration = library.state.configuration.lock().unwrap();
        configuration.slicer = Some(Slicer::Custom);
        configuration.custom_slicer_path = program.to_str().unwrap().to_string();
    }

    library
}

fn label_exports_as_printed(library: &TestLibrary)
{
    library.state.configuration.lock().unwrap().label_exported_model_as_printed = true;
}

async fn printed(library: &TestLibrary, model_id: i64) -> bool
{
    library.model(&library.alice.user, model_id).await.unwrap().flags.contains(ModelFlags::Printed)
}

fn paths(output: &Value) -> Vec<PathBuf>
{
    output["models"].as_array().unwrap().iter().map(|model| PathBuf::from(model["path"].as_str().unwrap())).collect()
}

async fn export(server: &TestServer, token: &str, arguments: Value) -> Value
{
    server.tool_output(token, "export_models", arguments).await
}

#[tokio::test]
async fn export_goes_to_temp_folder_by_default()
{
    let library = library().await;
    let server = library.desktop();
    let ids = [library.plate_id, library.cube_id];
    let token = &library.alice.read_token;

    let first = export(&server, token, json!({ "model_ids": ids })).await;
    let second = export(&server, token, json!({ "model_ids": ids })).await;

    let folder = PathBuf::from(first["folder"].as_str().unwrap());
    assert_eq!(folder.parent(), Some(std::env::temp_dir().as_path()));
    assert!(folder.file_name().unwrap().to_str().unwrap().starts_with("meshorganiser_mcp_export_"));
    assert_ne!(first["folder"], second["folder"]);
    assert_eq!(paths(&first), [folder.join("plate.3mf"), folder.join("cube.stl")]);
    assert_eq!(std::fs::read_to_string(folder.join("cube.stl")).unwrap(), common::stl(10.0));
    assert_eq!(first["failed"], json!([]));
    assert!(first["note"].as_str().unwrap().contains("copy anything worth keeping"), "{first}");

    for output in [first, second] {
        std::fs::remove_dir_all(output["folder"].as_str().unwrap()).unwrap();
    }
}

#[tokio::test]
async fn folder_is_created_and_nothing_is_overwritten()
{
    let library = library().await;
    let server = library.desktop();
    let folder = library.file_path("prints");
    let arguments = json!({ "model_ids": [library.cube_id, library.cube_id], "folder": folder });

    let first = export(&server, &library.alice.edit_token, arguments.clone()).await;
    let second = export(&server, &library.alice.edit_token, arguments).await;

    assert_eq!(paths(&first), [folder.join("cube.stl")]);
    assert_eq!(paths(&second), [folder.join("cube_1.stl")]);
    assert_eq!(first["note"], Value::Null);
}

#[tokio::test]
async fn folder_needs_edit_access()
{
    let library = library().await;
    let server = library.desktop();
    let folder = library.file_path("prints");

    let error = server
        .tool_error(&library.alice.read_token, "export_models", json!({ "model_ids": [library.cube_id], "folder": folder }))
        .await;

    assert!(error.contains("read-only") && error.contains("edit access"), "{error}");
    assert!(!folder.exists());
}

#[tokio::test]
async fn relative_folder_refused()
{
    let library = library().await;
    let server = library.desktop();
    let missing = library.file_path("missing").join("prints");
    let file = library.file_path("cube.stl");

    for (folder, expected) in [
        (Path::new("prints"), "full path"),
        (Path::new(""), "full path"),
        (&missing, "doesn't exist"),
        (&file, "is a file"),
    ] {
        let arguments = json!({ "model_ids": [library.cube_id], "folder": folder });
        let error = server.tool_error(&library.alice.edit_token, "export_models", arguments).await;
        assert!(error.contains(expected), "{error}");
    }

    assert!(!missing.parent().unwrap().exists());
}

#[cfg(unix)]
#[tokio::test]
async fn library_folder_refused_through_symlink()
{
    use std::os::unix::fs::symlink;

    let library = library().await;
    let data = library.dir.path().join("library");

    // The folder for images is elsewhere in this library
    let images = library.file_path("images_elsewhere");
    std::fs::create_dir(&images).unwrap();
    let _ = std::fs::remove_dir_all(data.join("images"));
    symlink(&images, data.join("images")).unwrap();

    let link = library.file_path("link");
    symlink(&data, &link).unwrap();
    let dangling = library.file_path("dangling");
    symlink(data.join("not_there"), &dangling).unwrap();
    let server = library.desktop();

    for folder in [
        data.clone(),
        data.join("models"),
        data.join("new"),
        link.clone(),
        link.join("models"),
        link.join("new"),
        images.clone(),
        images.join("new"),
        library.file_path("..").join("library").join("new"),
    ] {
        let arguments = json!({ "model_ids": [library.cube_id], "folder": folder });
        let error = server.tool_error(&library.alice.edit_token, "export_models", arguments).await;
        assert!(error.contains("belongs to the library"), "{folder:?}: {error}");
    }

    let arguments = json!({ "model_ids": [library.cube_id], "folder": dangling });
    server.tool_error(&library.alice.edit_token, "export_models", arguments).await;

    assert!(!data.join("new").exists());
    assert!(!data.join("not_there").exists());
    assert!(!images.join("new").exists());
}

#[tokio::test]
async fn foreign_id_exports_nothing()
{
    let library = library().await;
    let server = library.desktop();
    let folder = library.file_path("prints");
    let ids = [library.cube_id, library.secret_id];

    for (tool, arguments) in [
        ("export_models", json!({ "model_ids": ids, "folder": folder })),
        ("open_in_slicer", json!({ "model_ids": ids })),
    ] {
        let error = server.tool_error(&library.alice.edit_token, tool, arguments).await;
        assert!(error.contains(&format!(" {} was not found", library.secret_id)), "{error}");
    }

    assert!(!folder.exists());
    assert!(server.launches().is_empty());
}

#[tokio::test]
async fn too_many_or_no_models_are_refused()
{
    let library = library().await;
    let server = library.desktop();

    for (tool, max) in [("export_models", 100), ("open_in_slicer", 20)] {
        for ids in [Vec::new(), (1..=max + 1).collect::<Vec<i64>>()] {
            let error = server.tool_error(&library.alice.edit_token, tool, json!({ "model_ids": ids })).await;
            assert!(error.contains(&format!("1 to {max} models")), "{error}");
        }
    }

    assert!(server.launches().is_empty());
}

#[tokio::test]
async fn slicer_defaults_to_setting()
{
    let library = library().await;
    let server = library.desktop();

    let output = server
        .tool_output(&library.alice.edit_token, "open_in_slicer", json!({ "model_ids": [library.cube_id] }))
        .await;

    assert_eq!(output["slicer"], "Custom");
    assert_eq!(output["models"], json!([{ "id": library.cube_id, "name": "cube" }]));
    let launches = server.launches();
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].slicer, "Custom");
    // A copy, not the file of the library
    assert!(launches[0].paths[0].starts_with(std::env::temp_dir()));
    assert!(!launches[0].paths[0].starts_with(library.dir.path()));
    assert_eq!(std::fs::read_to_string(&launches[0].paths[0]).unwrap(), common::stl(10.0));
    std::fs::remove_dir_all(launches[0].paths[0].parent().unwrap()).unwrap();

    let overview = server.tool_output(&library.alice.read_token, "library_overview", json!({})).await;
    assert_eq!(overview["default_slicer"], "Custom");
    assert!(overview["installed_slicers"].as_array().unwrap().contains(&json!("Custom")), "{overview}");
}

#[tokio::test]
async fn named_slicer_leaves_setting_alone()
{
    let library = library().await;
    library.state.configuration.lock().unwrap().slicer = Some(Slicer::SnapmakerOrca);
    let server = library.desktop();
    let arguments = json!({ "model_ids": [library.cube_id], "slicer": "Custom" });

    let output = server.tool_output(&library.alice.edit_token, "open_in_slicer", arguments).await;

    assert_eq!(output["slicer"], "Custom");
    assert_eq!(server.launches()[0].slicer, "Custom");
    let overview = server.tool_output(&library.alice.read_token, "library_overview", json!({})).await;
    assert_eq!(overview["default_slicer"], "SnapmakerOrca");
    std::fs::remove_dir_all(server.launches()[0].paths[0].parent().unwrap()).unwrap();
}

#[tokio::test]
async fn missing_slicer_lists_installed_ones()
{
    let library = library().await;
    let server = library.desktop();
    let arguments = json!({ "model_ids": [library.cube_id], "slicer": "SnapmakerOrca" });

    let error = server.tool_error(&library.alice.edit_token, "open_in_slicer", arguments).await;

    assert!(error.contains("SnapmakerOrca is not installed") && error.contains("Custom"), "{error}");
    assert!(server.launches().is_empty());

    // The custom slicer doesn't count when its program isn't there
    library.state.configuration.lock().unwrap().custom_slicer_path = library.file_path("gone").display().to_string();
    let server = library.desktop();
    let arguments = json!({ "model_ids": [library.cube_id] });
    let error = server.tool_error(&library.alice.edit_token, "open_in_slicer", arguments.clone()).await;
    assert!(error.contains("Custom, the slicer chosen in the settings"), "{error}");

    library.state.configuration.lock().unwrap().slicer = None;
    let server = library.desktop();
    let error = server.tool_error(&library.alice.edit_token, "open_in_slicer", arguments).await;
    assert!(error.contains("No slicer is chosen"), "{error}");
    assert!(server.launches().is_empty());
}

#[tokio::test]
async fn broken_launcher_is_an_error()
{
    let library = library().await;
    label_exports_as_printed(&library);
    let server = library.desktop();
    server.break_launcher();

    let error = server
        .tool_error(&library.alice.edit_token, "open_in_slicer", json!({ "model_ids": [library.cube_id] }))
        .await;

    assert!(error.contains("could not be started") && !error.contains("broke"), "{error}");
    assert!(!printed(&library, library.cube_id).await);
}

#[tokio::test]
async fn missing_file_opens_the_others()
{
    let library = library().await;
    let plate = library.model(&library.alice.user, library.plate_id).await.unwrap();
    std::fs::remove_file(service::export_service::get_model_path_for_blob(&plate.blob, &library.state)).unwrap();
    let server = library.desktop();
    let token = &library.alice.edit_token;

    let output = server
        .tool_output(token, "open_in_slicer", json!({ "model_ids": [library.plate_id, library.cube_id] }))
        .await;

    assert_eq!(output["models"], json!([{ "id": library.cube_id, "name": "cube" }]));
    assert_eq!(output["failed"][0]["id"], library.plate_id);
    assert_eq!(server.launches()[0].paths.len(), 1);
    std::fs::remove_dir_all(server.launches()[0].paths[0].parent().unwrap()).unwrap();

    let error = server.tool_error(token, "open_in_slicer", json!({ "model_ids": [library.plate_id] })).await;
    assert!(error.contains("Its file is missing"), "{error}");
    assert_eq!(server.launches().len(), 1);
}

#[tokio::test]
async fn printed_flag_follows_setting()
{
    let library = library().await;
    let token = &library.alice.edit_token;
    let folder = library.file_path("prints");
    let arguments = json!({ "model_ids": [library.cube_id], "folder": folder });

    let server = library.desktop();
    let output = export(&server, token, arguments.clone()).await;
    assert_eq!(output["marked_printed"], json!([]));
    assert!(!printed(&library, library.cube_id).await);
    assert!(server.changes().is_empty());

    label_exports_as_printed(&library);
    let server = library.desktop();
    let output = export(&server, token, arguments.clone()).await;
    assert_eq!(output["marked_printed"], json!([library.cube_id]));
    assert!(printed(&library, library.cube_id).await);
    assert_eq!(server.changes(), [library.alice.user.id]);

    // Already marked, so nothing changes
    let output = export(&server, token, arguments).await;
    assert_eq!(output["marked_printed"], json!([]));
    assert_eq!(server.changes().len(), 1);

    let output = server
        .tool_output(token, "open_in_slicer", json!({ "model_ids": [library.plate_id, library.cube_id] }))
        .await;
    assert_eq!(output["marked_printed"], json!([library.plate_id]));
    assert!(printed(&library, library.plate_id).await);
    let secret = model_db::get_models_via_ids(&library.state.db, &library.bob.user, vec![library.secret_id])
        .await
        .unwrap();
    assert!(!secret[0].flags.contains(ModelFlags::Printed));
    std::fs::remove_dir_all(server.launches()[0].paths[0].parent().unwrap()).unwrap();
}

#[tokio::test]
async fn read_only_export_never_marks_printed()
{
    let library = library().await;
    label_exports_as_printed(&library);
    let server = library.desktop();

    let output = export(&server, &library.alice.read_token, json!({ "model_ids": [library.cube_id] })).await;

    assert_eq!(output["marked_printed"], json!([]));
    assert!(!printed(&library, library.cube_id).await);
    assert!(server.changes().is_empty());
    std::fs::remove_dir_all(output["folder"].as_str().unwrap()).unwrap();

    let arguments = json!({ "model_ids": [library.cube_id] });
    server.tool_error(&library.alice.read_token, "open_in_slicer", arguments).await;
    assert!(server.launches().is_empty());
}

#[tokio::test]
async fn server_hides_desktop_tools()
{
    let library = library().await;
    let server = library.server();
    let token = &library.alice.delete_token;
    let tools = server.list_tools(token).await;

    for tool in ["export_models", "open_in_slicer"] {
        assert!(!tools.iter().any(|name| name == tool), "{tool}");

        let error = server.tool_error(token, tool, json!({ "model_ids": [library.cube_id] })).await;
        assert!(error.contains("not available"), "{error}");
    }

    let overview = server.tool_output(token, "library_overview", json!({})).await;
    assert!(overview.get("default_slicer").is_none() && overview.get("installed_slicers").is_none(), "{overview}");
    assert!(server.launches().is_empty());
}
