//! The tools that only read the library.

mod common;

use base64::{Engine, engine::general_purpose::STANDARD};
use common::{TestLibrary, TestServer, TestUser};
use db::{blob_db, group_db, label_db, model_db, resource_db};
use serde_json::{Value, json};

fn ids(output: &Value, list: &str) -> Vec<i64>
{
    output[list].as_array().unwrap().iter().map(|item| item["id"].as_i64().unwrap()).collect()
}

fn names(list: &Value) -> Vec<&str>
{
    list.as_array().unwrap().iter().map(|item| item["name"].as_str().unwrap()).collect()
}

async fn label(library: &TestLibrary, user: &TestUser, name: &str, model_ids: &[i64]) -> i64
{
    let db = &library.state.db;
    let id = label_db::add_label(db, &user.user, name, 0x00FF00, None).await.unwrap();

    if !model_ids.is_empty() {
        label_db::add_labels_on_models(db, &user.user, &[id], model_ids, None).await.unwrap();
    }

    id
}

async fn group(library: &TestLibrary, user: &TestUser, name: &str, model_ids: &[i64]) -> i64
{
    let db = &library.state.db;
    let id = group_db::add_empty_group(db, &user.user, name, None).await.unwrap();
    group_db::set_group_id_on_models(db, &user.user, Some(id), model_ids.to_vec(), None).await.unwrap();
    id
}

/// Models without files, for tests that need many of them.
async fn add_models(library: &TestLibrary, count: usize) -> Vec<i64>
{
    let db = &library.state.db;
    let blob = blob_db::add_blob(db, &"a".repeat(64), "stl", 1, None).await.unwrap();
    let mut ids = Vec::new();

    for index in 0..count {
        let name = format!("filler {index:03}");
        ids.push(model_db::add_model(db, &library.alice.user, &name, blob, None, None).await.unwrap());
    }

    ids
}

#[tokio::test]
async fn search_models_finds_by_text_type_and_flags()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let db = &library.state.db;

    let output = server.tool_output(token, "search_models", json!({ "order_by": "name_asc" })).await;
    assert_eq!(ids(&output, "models"), [library.cube_id, library.plate_id]);
    assert_eq!(output["page"], 1);
    assert_eq!(output["page_size"], 25);
    assert_eq!(output["has_more"], false);

    let output = server.tool_output(token, "search_models", json!({ "text": "cub" })).await;
    assert_eq!(ids(&output, "models"), [library.cube_id]);

    let output = server.tool_output(token, "search_models", json!({ "file_types": ["3mf"] })).await;
    assert_eq!(ids(&output, "models"), [library.plate_id]);

    let flags = db::model::ModelFlags::Printed;
    model_db::edit_model(db, &library.alice.user, library.plate_id, "plate", None, None, flags, None).await.unwrap();

    let output = server.tool_output(token, "search_models", json!({ "printed_only": true })).await;
    assert_eq!(ids(&output, "models"), [library.plate_id]);

    let output = server.tool_output(token, "search_models", json!({ "favorites_only": true })).await;
    assert!(ids(&output, "models").is_empty());

    let in_group = group(&library, &library.alice, "set", &[library.cube_id]).await;
    let output = server.tool_output(token, "search_models", json!({ "group_ids": [in_group] })).await;
    assert_eq!(ids(&output, "models"), [library.cube_id]);
    assert_eq!(output["models"][0]["group"]["name"], "set");
}

#[tokio::test]
async fn label_filter_still_returns_all_labels()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let both = [library.cube_id, library.plate_id];

    let red = label(&library, &library.alice, "red", &both).await;
    label(&library, &library.alice, "blue", &both).await;

    for (order_by, expected) in [("name_asc", both), ("name_desc", [library.plate_id, library.cube_id])] {
        let arguments = json!({ "label_ids": [red], "order_by": order_by });
        let output = server.tool_output(token, "search_models", arguments.clone()).await;

        assert_eq!(ids(&output, "models"), expected);
        for model in output["models"].as_array().unwrap() {
            let mut labels = names(&model["labels"]);
            labels.sort();
            assert_eq!(labels, ["blue", "red"]);
        }

        assert_eq!(server.tool_output(token, "search_models", arguments).await, output);
    }

    // The order also holds from one page to the next
    let page = |page: u32| json!({ "label_ids": [red], "order_by": "name_desc", "page_size": 1, "page": page });
    let first = server.tool_output(token, "search_models", page(1)).await;
    let second = server.tool_output(token, "search_models", page(2)).await;
    assert_eq!(ids(&first, "models"), [library.plate_id]);
    assert_eq!(first["has_more"], true);
    assert_eq!(ids(&second, "models"), [library.cube_id]);
    assert_eq!(second["has_more"], false);
}

#[tokio::test]
async fn page_size_is_capped_at_100()
{
    let library = TestLibrary::new().await;
    add_models(&library, 99).await;
    let server = library.server();
    let token = &library.alice.read_token;

    let output = server.tool_output(token, "search_models", json!({ "page_size": 5000 })).await;
    assert_eq!(output["page_size"], 100);
    assert_eq!(ids(&output, "models").len(), 100);
    assert_eq!(output["has_more"], true);

    let output = server.tool_output(token, "search_models", json!({ "page_size": 5000, "page": 2 })).await;
    assert_eq!(ids(&output, "models").len(), 1);
    assert_eq!(output["has_more"], false);

    // Far beyond the end is empty, not a crash
    for tool in ["search_models", "search_groups"] {
        let output = server.tool_output(token, tool, json!({ "page": u32::MAX, "page_size": 100 })).await;
        assert_eq!(output["has_more"], false);
    }
}

#[tokio::test]
async fn page_zero_is_an_error()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;

    for tool in ["search_models", "search_groups"] {
        let error = server.tool_error(token, tool, json!({ "page": 0 })).await;
        assert!(error.contains("page starts at 1"), "{error}");
        let error = server.tool_error(token, tool, json!({ "page_size": 0 })).await;
        assert!(error.contains("page_size"), "{error}");
    }

    let error = server.tool_error(token, "search_models", json!({ "labels": [1] })).await;
    assert!(error.contains("labels"), "{error}");
}

#[tokio::test]
async fn get_model_has_print_settings_of_3mf_files()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let db = &library.state.db;
    let flags = db::model::ModelFlags::Favorite;
    let (link, description) = (Some("https://example.com/plate"), Some("A flat thing"));
    model_db::edit_model(db, &library.alice.user, library.plate_id, "plate", link, description, flags, None)
        .await
        .unwrap();

    let output = server.tool_output(token, "get_model", json!({ "model_id": library.plate_id })).await;
    assert_eq!(output["name"], "plate");
    assert_eq!(output["description"], "A flat thing");
    assert_eq!(output["link"], "https://example.com/plate");
    assert_eq!(output["favorite"], true);
    assert_eq!(output["file_type"], "3mf");
    assert_eq!(output["print_settings"]["material_type"], "PLA");
    assert_eq!(output["print_settings"]["supports_enabled"], true);
    let layer_height = output["print_settings"]["layer_height"].as_f64().unwrap();
    assert!((layer_height - 0.2).abs() < 0.001);
    assert_eq!(output["note"], Value::Null);

    let output = server.tool_output(token, "get_model", json!({ "model_id": library.cube_id })).await;
    assert_eq!(output["print_settings"], Value::Null);
    assert_eq!(output["note"], Value::Null);
}

#[tokio::test]
async fn get_model_still_works_when_print_settings_cannot_be_read()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let mut entries = common::threemf_entries(40.0);
    entries.pop();
    let path = library.file_path("bare.3mf");
    common::write_zip(&path, &entries).await;
    let id = library.import(&library.alice.user, &path).await[0];

    let output = server.tool_output(&library.alice.read_token, "get_model", json!({ "model_id": id })).await;
    assert_eq!(output["name"], "bare");
    assert_eq!(output["print_settings"], Value::Null);
    assert!(output["note"].as_str().unwrap().contains("print settings"));
}

#[tokio::test]
async fn never_returns_other_users_models()
{
    let library = TestLibrary::new().await;
    let secret_label = label(&library, &library.bob, "bobs", &[library.secret_id]).await;
    let secret_group = group(&library, &library.bob, "bobs group", &[library.secret_id]).await;
    resource_db::add_resource(&library.state.db, &library.bob.user, "bobs project", None).await.unwrap();
    let server = library.server();
    let token = &library.alice.read_token;

    for arguments in [
        json!({}),
        json!({ "text": "secret" }),
        json!({ "label_ids": [secret_label] }),
        json!({ "group_ids": [secret_group] }),
    ] {
        let output = server.tool_output(token, "search_models", arguments.clone()).await;
        assert!(!ids(&output, "models").contains(&library.secret_id), "{arguments}");

        // search_groups has no group_ids filter
        if arguments.get("group_ids").is_none() {
            let output = server.tool_output(token, "search_groups", arguments.clone()).await;
            assert!(!ids(&output, "groups").contains(&secret_group), "{arguments}");
        }
    }

    for tool in ["list_labels", "list_resources", "search_groups"] {
        let output = server.tool_output(token, tool, json!({})).await.to_string();
        assert!(!output.contains("bobs"), "{tool}: {output}");
    }

    let error = server.tool_error(token, "get_model", json!({ "model_id": library.secret_id })).await;
    assert_eq!(error, format!("Model {} was not found", library.secret_id));

    let arguments = json!({ "model_ids": [library.cube_id, library.secret_id, 999] });
    let result = server.call_tool(token, "view_thumbnails", arguments).await;
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    let error = result["content"][0]["text"].as_str().unwrap();
    assert_eq!(error, format!("Models {}, 999 were not found", library.secret_id));
}

#[tokio::test]
async fn get_group_never_shows_another_users_group()
{
    let library = TestLibrary::new().await;
    let secret_group = group(&library, &library.bob, "bobs group", &[library.secret_id]).await;
    let server = library.server();

    for id in [secret_group, 999] {
        let error = server.tool_error(&library.alice.read_token, "get_group", json!({ "group_id": id })).await;
        assert_eq!(error, format!("Group {id} was not found"));
    }

    let output = server.tool_output(&library.bob.read_token, "get_group", json!({ "group_id": secret_group })).await;
    assert_eq!(output["name"], "bobs group");
}

#[tokio::test]
async fn groups_are_searched_and_opened()
{
    let library = TestLibrary::new().await;
    let db = &library.state.db;
    let both = [library.cube_id, library.plate_id];
    let red = label(&library, &library.alice, "red", &[library.cube_id]).await;
    let set = group(&library, &library.alice, "set", &both).await;
    let project = resource_db::add_resource(db, &library.alice.user, "project", None).await.unwrap();
    resource_db::set_resource_on_group(db, &library.alice.user, Some(project), set, None).await.unwrap();
    let loose = add_models(&library, 1).await[0];
    label_db::add_labels_on_models(db, &library.alice.user, &[red], &[loose], None).await.unwrap();
    label(&library, &library.alice, "blue", &[loose]).await;
    let server = library.server();
    let token = &library.alice.read_token;

    let output = server.tool_output(token, "search_groups", json!({})).await;
    assert_eq!(ids(&output, "groups"), [set]);
    assert_eq!(output["total"], 1);
    assert_eq!(output["groups"][0]["model_count"], 2);
    assert_eq!(output["groups"][0]["resource"]["name"], "project");
    assert!(output["groups"][0].get("models").is_none());

    // The whole group counts, not only the model that matched
    let output = server.tool_output(token, "search_groups", json!({ "label_ids": [red] })).await;
    assert_eq!(output["groups"][0]["model_count"], 2);

    let arguments = json!({ "label_ids": [red], "include_ungrouped": true, "order_by": "name_asc" });
    let output = server.tool_output(token, "search_groups", arguments).await;
    assert_eq!(ids(&output, "groups"), [-loose, set]);
    let mut labels = names(&output["groups"][0]["labels"]);
    labels.sort();
    assert_eq!(labels, ["blue", "red"]);

    let arguments = json!({ "resource_id": project, "include_ungrouped": true });
    let output = server.tool_output(token, "search_groups", arguments).await;
    assert_eq!(ids(&output, "groups"), [set]);

    let output = server.tool_output(token, "get_group", json!({ "group_id": set })).await;
    assert_eq!(output["name"], "set");
    assert_eq!(output["model_count"], 2);
    assert_eq!(output["models"].as_array().unwrap().len(), 2);
    assert_eq!(output["models"][0]["group"]["id"], set);
    assert_eq!(output["note"], Value::Null);

    let error = server.tool_error(token, "get_group", json!({ "group_id": -loose })).await;
    assert!(error.contains("get_model"), "{error}");
}

#[tokio::test]
async fn get_group_shows_at_most_100_models()
{
    let library = TestLibrary::new().await;
    let models = add_models(&library, 101).await;
    let big = group(&library, &library.alice, "big", &models).await;
    let server = library.server();

    let output = server.tool_output(&library.alice.read_token, "get_group", json!({ "group_id": big })).await;
    assert_eq!(output["model_count"], 101);
    assert_eq!(output["models"].as_array().unwrap().len(), 100);
    assert!(output["note"].as_str().unwrap().contains("search_models"));
}

#[tokio::test]
async fn labels_and_resources_are_listed()
{
    let library = TestLibrary::new().await;
    let db = &library.state.db;
    let toys = label(&library, &library.alice, "toys", &[library.cube_id]).await;
    let boats = label(&library, &library.alice, "boats", &[library.plate_id]).await;
    label_db::add_childs_to_label(db, &library.alice.user, toys, vec![boats], None).await.unwrap();
    resource_db::add_resource(db, &library.alice.user, "project", None).await.unwrap();
    let server = library.server();
    let token = &library.alice.read_token;

    let output = server.tool_output(token, "list_labels", json!({})).await;
    let labels = &output["labels"];
    assert_eq!(names(labels), ["boats", "toys"]);
    assert_eq!(labels[0]["has_parent"], true);
    assert_eq!(labels[1]["has_parent"], false);
    assert_eq!(labels[1]["model_count"], 2);
    assert_eq!(names(&labels[1]["sub_labels"]), ["boats"]);
    assert_eq!(labels[1]["color"], "#00FF00");

    let output = server.tool_output(token, "list_resources", json!({})).await;
    assert_eq!(names(&output["resources"]), ["project"]);
    assert_eq!(output["resources"][0]["completed"], false);
}

#[tokio::test]
async fn thumbnails_return_png_and_note_missing()
{
    let library = TestLibrary::new().await;
    library.generate_thumbnail(&library.alice.user, library.cube_id).await;
    let server = library.server();

    let (cube, plate) = (library.cube_id, library.plate_id);
    let arguments = json!({ "model_ids": [cube, plate, cube] });
    let result = server.call_tool(&library.alice.read_token, "view_thumbnails", arguments).await;
    assert_ne!(result["isError"], true, "{result}");

    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 4, "{result}");
    assert_eq!(content[0]["text"], format!("Model {cube}: cube"));
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let png = STANDARD.decode(content[1]["data"].as_str().unwrap()).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    // Thumbnails are small enough to be sent as they are
    let side = |start: usize| u32::from_be_bytes(png[start..start + 4].try_into().unwrap());
    assert!(side(16) <= 512 && side(20) <= 512);
    eprintln!("Thumbnail: {}x{}, {} bytes", side(16), side(20), png.len());
    assert_eq!(content[2]["text"], format!("Model {plate}: plate"));
    assert_eq!(content[3]["text"], "This model has no thumbnail");
}

#[tokio::test]
async fn seven_thumbnails_is_an_error()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;

    let arguments = json!({ "model_ids": [1, 2, 3, 4, 5, 6, 7] });
    let error = server.tool_error(token, "view_thumbnails", arguments).await;
    assert!(error.contains('6'), "{error}");

    let error = server.tool_error(token, "view_thumbnails", json!({ "model_ids": [] })).await;
    assert!(error.contains("model_ids"), "{error}");
}

#[tokio::test]
async fn output_has_no_hashes_or_paths()
{
    let library = TestLibrary::new().await;
    let db = &library.state.db;
    let user = &library.alice.user;
    library.generate_thumbnail(user, library.cube_id).await;
    let red = label(&library, &library.alice, "red", &[library.cube_id, library.plate_id]).await;
    let set = group(&library, &library.alice, "set", &[library.cube_id]).await;
    let project = resource_db::add_resource(db, user, "project", None).await.unwrap();
    resource_db::set_resource_on_group(db, user, Some(project), set, None).await.unwrap();

    let mut secrets = vec![String::from("sync-token"), library.dir.path().to_str().unwrap().to_string()];
    for id in [library.cube_id, library.plate_id] {
        let model = library.model(user, id).await.unwrap();
        secrets.extend([model.blob.sha256, model.unique_global_id]);
        secrets.extend(model.labels.into_iter().map(|label| label.unique_global_id));
        secrets.extend(model.group.map(|group| group.unique_global_id));
    }
    secrets.extend(resource_db::get_resources(db, user).await.unwrap().into_iter().map(|r| r.unique_global_id));

    let server: TestServer = library.server();
    let token = &library.alice.read_token;

    for (tool, arguments) in [
        ("search_models", json!({ "label_ids": [red] })),
        ("get_model", json!({ "model_id": library.plate_id })),
        ("view_thumbnails", json!({ "model_ids": [library.cube_id] })),
        ("search_groups", json!({ "include_ungrouped": true })),
        ("get_group", json!({ "group_id": set })),
        ("list_labels", json!({})),
        ("list_resources", json!({})),
    ] {
        let result = server.call_tool(token, tool, arguments).await;
        assert_ne!(result["isError"], true, "{tool}: {result}");

        let text = result.to_string();
        for secret in &secrets {
            assert!(!secret.is_empty() && !text.contains(secret.as_str()), "{tool} shows {secret}");
        }
    }
}

#[tokio::test]
async fn unlabelled_and_ungrouped_models_can_be_searched()
{
    let library = TestLibrary::new().await;
    label(&library, &library.alice, "red", &[library.cube_id]).await;
    group(&library, &library.alice, "set", &[library.plate_id]).await;
    let server = library.server();
    let token = &library.alice.read_token;

    let output = server.tool_output(token, "search_models", json!({ "unlabelled_only": true })).await;
    assert_eq!(ids(&output, "models"), [library.plate_id]);
    let output = server.tool_output(token, "search_models", json!({ "ungrouped_only": true })).await;
    assert_eq!(ids(&output, "models"), [library.cube_id]);
    let arguments = json!({ "unlabelled_only": true, "ungrouped_only": true });
    assert!(ids(&server.tool_output(token, "search_models", arguments).await, "models").is_empty());
}

#[tokio::test]
async fn pages_together_contain_everything_once()
{
    let library = TestLibrary::new().await;
    let db = &library.state.db;
    let mut models = vec![library.cube_id, library.plate_id];
    models.extend(add_models(&library, 7).await);
    for id in &models {
        model_db::edit_model(db, &library.alice.user, *id, "same", None, None, Default::default(), Some("2026-01-01"))
            .await
            .unwrap();
    }
    let server = library.server();
    let token = &library.alice.read_token;

    for tool in ["search_models", "search_groups"] {
        for order_by in ["newest", "name_asc", "recently_modified"] {
            let mut seen = Vec::new();

            for page in 1..=5 {
                let mut arguments = json!({ "order_by": order_by, "page": page, "page_size": 2 });
                if tool == "search_groups" {
                    arguments["include_ungrouped"] = json!(true);
                }
                let output = server.tool_output(token, tool, arguments).await;
                let list = if tool == "search_groups" { "groups" } else { "models" };
                seen.extend(ids(&output, list).into_iter().map(i64::abs));
            }

            seen.sort();
            let mut expected = models.clone();
            expected.sort();
            assert_eq!(seen, expected, "{tool} {order_by}");
        }
    }
}

#[tokio::test]
async fn negative_group_ids_are_explained()
{
    let library = TestLibrary::new().await;
    let server = library.server();
    let token = &library.alice.read_token;
    let cube = library.cube_id;

    for (tool, arguments) in [
        ("search_models", json!({ "group_ids": [-cube] })),
        ("get_group", json!({ "group_id": -cube })),
    ] {
        let error = server.tool_error(token, tool, arguments).await;
        assert!(error.contains("not group ids"), "{error}");
        assert!(error.contains(&format!("model id {cube}")) && error.contains("create_group"), "{error}");
    }
}
