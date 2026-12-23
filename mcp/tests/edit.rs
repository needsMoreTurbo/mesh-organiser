mod common;

use common::{TestLibrary, TestServer};
use db::{
    group_db, label_db,
    model::{Label, ModelFlags, ModelGroup, User},
    model_db, resource_db,
};
use serde_json::{Value, json};
use service::export_service;

const RED: i64 = 0xFF0000;

impl Fixture {
    async fn new() -> Self
    {
        let library = TestLibrary::new().await;
        let server = library.server();
        Fixture { library, server }
    }

    fn alice(&self) -> &User
    {
        &self.library.alice.user
    }

    fn bob(&self) -> &User
    {
        &self.library.bob.user
    }

    async fn ok(&self, name: &str, arguments: Value) -> Value
    {
        self.server.tool_output(&self.library.alice.delete_token, name, arguments).await
    }

    async fn err(&self, name: &str, arguments: Value) -> String
    {
        self.server.tool_error(&self.library.alice.delete_token, name, arguments).await
    }

    async fn label(&self, user: &User, name: &str) -> i64
    {
        label_db::add_label(&self.library.state.db, user, name, RED, None).await.unwrap()
    }

    async fn labels(&self, user: &User) -> Vec<Label>
    {
        label_db::get_labels(&self.library.state.db, user, false).await.unwrap()
    }

    async fn group(&self, user: &User, name: &str, model_ids: &[i64]) -> i64
    {
        let db = &self.library.state.db;
        let id = group_db::add_empty_group(db, user, name, None).await.unwrap();
        group_db::set_group_id_on_models(db, user, Some(id), model_ids.to_vec(), None).await.unwrap();
        id
    }

    async fn get_group(&self, user: &User, id: i64) -> Option<ModelGroup>
    {
        group_db::get_group_via_id(&self.library.state.db, user, id).await.unwrap()
    }

    async fn resource(&self, user: &User, name: &str) -> i64
    {
        resource_db::add_resource(&self.library.state.db, user, name, None).await.unwrap()
    }

    /// Everything about both libraries that a tool could change.
    async fn snapshot(&self) -> String
    {
        let db = &self.library.state.db;
        let mut snapshot = String::new();

        for user in [self.alice(), self.bob()] {
            let options = model_db::ModelFilterOptions { page: 1, page_size: 1000, ..Default::default() };
            let models = model_db::get_models(db, user, options).await.unwrap().items;
            let resources = resource_db::get_resources(db, user).await.unwrap();
            let group_resources = resource_db::get_group_id_to_resource_map(db, user).await.unwrap();
            let group_resources: Vec<_> = group_resources.iter().collect();
            let labels = self.labels(user).await;
            snapshot += &serde_json::to_string(&(models, labels, resources, group_resources)).unwrap();
        }

        snapshot
    }
}

struct Fixture {
    library: TestLibrary,
    server: TestServer,
}

#[tokio::test]
async fn partial_update_keeps_other_fields()
{
    let fixture = Fixture::new().await;
    let id = fixture.library.cube_id;
    let db = &fixture.library.state.db;
    let flags = || ModelFlags::Printed | ModelFlags::Favorite;
    model_db::edit_model(db, fixture.alice(), id, "Cube", Some("https://example.com/cube"), Some("Old"), flags(), None)
        .await
        .unwrap();
    let group = fixture.group(fixture.alice(), "Set", &[id]).await;
    let label = fixture.label(fixture.alice(), "Toys").await;
    label_db::add_labels_on_models(db, fixture.alice(), &[label], &[id], None).await.unwrap();

    let output = fixture.ok("update_models", json!({ "models": [{ "id": id, "description": "New" }] })).await;
    assert_eq!(output["updated"], json!([{ "id": id, "name": "Cube" }]));

    let model = fixture.library.model(fixture.alice(), id).await.unwrap();
    assert_eq!(model.name, "Cube");
    assert_eq!(model.link.as_deref(), Some("https://example.com/cube"));
    assert_eq!(model.description.as_deref(), Some("New"));
    assert_eq!(model.flags.bits(), flags().bits());
    assert_eq!(model.group.map(|group| group.id), Some(group));
    assert_eq!(model.labels.iter().map(|label| label.id).collect::<Vec<_>>(), [label]);

    fixture.ok("update_models", json!({ "models": [{ "id": id, "printed": false }] })).await;
    let model = fixture.library.model(fixture.alice(), id).await.unwrap();
    assert_eq!(model.flags.bits(), ModelFlags::Favorite.bits());
    assert_eq!(model.description.as_deref(), Some("New"));
}

#[tokio::test]
async fn empty_string_clears_description()
{
    let fixture = Fixture::new().await;
    let id = fixture.library.cube_id;

    fixture
        .ok("update_models", json!({ "models": [{ "id": id, "description": "Text", "link": "http://example.com" }] }))
        .await;
    fixture.ok("update_models", json!({ "models": [{ "id": id, "description": "", "link": "" }] })).await;

    let model = fixture.library.model(fixture.alice(), id).await.unwrap();
    assert_eq!(model.description, None);
    assert_eq!(model.link, None);
    assert_eq!(model.name, "cube");
}

#[tokio::test]
async fn invalid_updates_change_nothing()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let before = fixture.snapshot().await;
    let valid = json!({ "id": cube, "name": "Changed" });

    for (second, expected) in [
        (json!({ "id": plate, "name": "  " }), "name can't be empty"),
        (json!({ "id": plate, "name": "x".repeat(256) }), "at most 255"),
        (json!({ "id": plate, "description": "x".repeat(10_001) }), "at most 10000"),
        (json!({ "id": plate, "link": "javascript:alert(1)" }), "http"),
        (json!({ "id": plate, "link": "file:///etc/passwd" }), "http"),
        (json!({ "id": plate, "link": "https://" }), "http"),
        (json!({ "id": plate }), "nothing to change"),
        (json!({ "id": cube, "printed": true }), "more than once"),
        (json!({ "id": plate, "nmae": "Typo" }), "nmae"),
    ] {
        let error = fixture.err("update_models", json!({ "models": [valid, second] })).await;
        assert!(error.contains(expected), "{error}");
    }

    let error = fixture.err("update_models", json!({ "models": [] })).await;
    assert!(error.contains("between 1 and 100"), "{error}");
    let many: Vec<Value> = (0..101).map(|id| json!({ "id": id, "printed": true })).collect();
    let error = fixture.err("update_models", json!({ "models": many })).await;
    assert!(error.contains("between 1 and 100"), "{error}");

    assert_eq!(fixture.snapshot().await, before);
    assert!(fixture.server.changes().is_empty());
}

#[tokio::test]
async fn bad_id_changes_nothing_and_is_named()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let before = fixture.snapshot().await;

    let error = fixture
        .err(
            "update_models",
            json!({ "models": [{ "id": cube, "name": "A" }, { "id": 900, "name": "B" }, { "id": 901, "name": "C" }] }),
        )
        .await;
    assert_eq!(error, "Models 900, 901 were not found; nothing was changed");

    let error = fixture.err("delete_models", json!({ "model_ids": [cube, 900] })).await;
    assert_eq!(error, "Model 900 was not found; nothing was changed");

    assert_eq!(fixture.snapshot().await, before);
}

#[tokio::test]
async fn foreign_ids_change_nothing_for_either_user()
{
    let fixture = Fixture::new().await;
    let (cube, plate, secret) = (fixture.library.cube_id, fixture.library.plate_id, fixture.library.secret_id);
    let own_label = fixture.label(fixture.alice(), "Mine").await;
    let own_group = fixture.group(fixture.alice(), "Mine", &[plate]).await;
    let own_resource = fixture.resource(fixture.alice(), "Mine").await;
    let label = fixture.label(fixture.bob(), "Theirs").await;
    let group = fixture.group(fixture.bob(), "Theirs", &[secret]).await;
    let resource = fixture.resource(fixture.bob(), "Theirs").await;
    label_db::add_labels_on_models(&fixture.library.state.db, fixture.bob(), &[label], &[secret], None)
        .await
        .unwrap();
    let before = fixture.snapshot().await;

    for (tool, arguments, id) in [
        ("update_models", json!({ "models": [{ "id": cube, "name": "A" }, { "id": secret, "name": "B" }] }), secret),
        ("create_label", json!({ "name": "New", "parent_label_id": label }), label),
        ("update_label", json!({ "id": label, "name": "New" }), label),
        ("label_models", json!({ "model_ids": [cube, secret], "add_label_ids": [own_label] }), secret),
        ("label_models", json!({ "model_ids": [cube], "add_label_ids": [own_label, label] }), label),
        ("label_models", json!({ "model_ids": [cube], "remove_label_ids": [label] }), label),
        ("create_group", json!({ "name": "New", "model_ids": [cube, secret] }), secret),
        ("create_group", json!({ "name": "New", "model_ids": [cube], "resource_id": resource }), resource),
        ("update_group", json!({ "id": group, "name": "New" }), group),
        ("update_group", json!({ "id": group, "resource_id": own_resource }), group),
        ("update_group", json!({ "id": own_group, "name": "New", "resource_id": resource }), resource),
        ("move_models_to_group", json!({ "group_id": group, "model_ids": [cube] }), group),
        ("move_models_to_group", json!({ "group_id": own_group, "model_ids": [cube, secret] }), secret),
        ("delete_models", json!({ "model_ids": [cube, secret] }), secret),
        ("ungroup", json!({ "group_ids": [own_group, group] }), group),
        ("delete_label", json!({ "label_id": label }), label),
    ] {
        let error = fixture.err(tool, arguments.clone()).await;
        assert!(error.contains(&format!(" {id} was not found; nothing was changed")), "{tool} {arguments}: {error}");
        assert_eq!(fixture.snapshot().await, before, "{tool} {arguments}");
    }

    assert!(fixture.server.changes().is_empty());
}

#[tokio::test]
async fn create_and_update_labels()
{
    let fixture = Fixture::new().await;

    let parent = fixture.ok("create_label", json!({ "name": " Toys ", "color": "#00ff7F" })).await;
    assert_eq!(parent["name"], "Toys");
    assert_eq!(parent["color"], "#00FF7F");
    let parent_id = parent["id"].as_i64().unwrap();

    let child = fixture.ok("create_label", json!({ "name": "Boats", "parent_label_id": parent_id })).await;
    assert_eq!(child["color"], "#3B82F6");
    assert_eq!(child["parent"], json!({ "id": parent_id, "name": "Toys" }));
    let child_id = child["id"].as_i64().unwrap();

    let labels = fixture.labels(fixture.alice()).await;
    let stored = labels.iter().find(|label| label.meta.id == parent_id).unwrap();
    assert_eq!(stored.meta.color, 0x00FF7F);
    assert_eq!(stored.children.iter().map(|label| label.id).collect::<Vec<_>>(), [child_id]);

    let error = fixture.err("create_label", json!({ "name": "TOYS" })).await;
    assert!(error.contains(&parent_id.to_string()) && error.contains("already"), "{error}");
    for (arguments, expected) in [
        (json!({ "name": "" }), "empty"),
        (json!({ "name": "x".repeat(101) }), "at most 100"),
        (json!({ "name": "A", "color": "red" }), "#RRGGBB"),
        (json!({ "name": "A", "color": "#+12345" }), "#RRGGBB"),
    ] {
        let error = fixture.err("create_label", arguments).await;
        assert!(error.contains(expected), "{error}");
    }

    let updated = fixture.ok("update_label", json!({ "id": parent_id, "name": "toys" })).await;
    assert_eq!(updated, json!({ "id": parent_id, "name": "toys", "color": "#00FF7F" }));
    let updated = fixture.ok("update_label", json!({ "id": parent_id, "color": "#000001" })).await;
    assert_eq!(updated, json!({ "id": parent_id, "name": "toys", "color": "#000001" }));

    let error = fixture.err("update_label", json!({ "id": child_id, "name": "Toys" })).await;
    assert!(error.contains("already"), "{error}");
    let error = fixture.err("update_label", json!({ "id": child_id })).await;
    assert!(error.contains("name or color"), "{error}");
    assert_eq!(fixture.labels(fixture.alice()).await.len(), 2);
}

#[tokio::test]
async fn labelling_twice_adds_one_row()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let toys = fixture.label(fixture.alice(), "Toys").await;
    let boats = fixture.label(fixture.alice(), "Boats").await;

    let arguments = json!({ "model_ids": [cube, cube], "add_label_ids": [toys, toys] });
    fixture.ok("label_models", arguments.clone()).await;
    fixture.ok("label_models", arguments).await;
    // One of the two models already has one of the labels
    let output = fixture
        .ok("label_models", json!({ "model_ids": [cube, plate], "add_label_ids": [toys, boats] }))
        .await;

    for id in [cube, plate] {
        let model = fixture.library.model(fixture.alice(), id).await.unwrap();
        let mut labels: Vec<i64> = model.labels.iter().map(|label| label.id).collect();
        labels.sort();
        assert_eq!(labels, [toys, boats]);
    }
    assert_eq!(output["models"].as_array().unwrap().len(), 2);
    assert_eq!(output["models"][0]["labels"].as_array().unwrap().len(), 2);

    fixture.ok("label_models", json!({ "model_ids": [cube, plate], "remove_label_ids": [toys] })).await;
    let model = fixture.library.model(fixture.alice(), cube).await.unwrap();
    assert_eq!(model.labels.iter().map(|label| label.id).collect::<Vec<_>>(), [boats]);
}

#[tokio::test]
async fn label_models_refuses_unclear_requests()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let toys = fixture.label(fixture.alice(), "Toys").await;
    let before = fixture.snapshot().await;

    for (arguments, expected) in [
        (json!({ "model_ids": [cube], "add_label_ids": [toys], "remove_label_ids": [toys] }), "both"),
        (json!({ "model_ids": [cube] }), "add_label_ids or remove_label_ids"),
        (json!({ "model_ids": [], "add_label_ids": [toys] }), "model_ids"),
    ] {
        let error = fixture.err("label_models", arguments).await;
        assert!(error.contains(expected), "{error}");
    }

    assert_eq!(fixture.snapshot().await, before);
}

#[tokio::test]
async fn create_group_requires_models()
{
    let fixture = Fixture::new().await;

    let error = fixture.err("create_group", json!({ "name": "Empty", "model_ids": [] })).await;
    assert!(error.contains("at least one"), "{error}");
    let error = fixture.err("create_group", json!({ "name": " ", "model_ids": [fixture.library.cube_id] })).await;
    assert!(error.contains("empty"), "{error}");
    assert_eq!(group_db::get_group_count(&fixture.library.state.db, fixture.alice(), false).await.unwrap(), 0);
}

#[tokio::test]
async fn create_group_reports_where_models_came_from()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let old = fixture.group(fixture.alice(), "Old", &[cube]).await;
    let resource = fixture.resource(fixture.alice(), "Project").await;

    let output = fixture
        .ok("create_group", json!({ "name": "New", "model_ids": [cube, plate], "resource_id": resource }))
        .await;
    let id = output["id"].as_i64().unwrap();
    assert_eq!(output["model_count"], 2);
    assert_eq!(output["resource"], json!({ "id": resource, "name": "Project" }));
    assert_eq!(output["moved_from"], json!([{ "id": old, "name": "Old", "models_moved": 1, "now_empty": true }]));

    let group = fixture.get_group(fixture.alice(), id).await.unwrap();
    assert_eq!(group.models.len(), 2);
    assert_eq!(group.resource.unwrap().id, resource);
}

#[tokio::test]
async fn update_group_sets_and_clears_the_resource()
{
    let fixture = Fixture::new().await;
    let id = fixture.group(fixture.alice(), "Set", &[fixture.library.cube_id]).await;
    let resource = fixture.resource(fixture.alice(), "Project").await;

    let output = fixture.ok("update_group", json!({ "id": id, "resource_id": resource })).await;
    assert_eq!(output, json!({ "id": id, "name": "Set", "resource": { "id": resource, "name": "Project" } }));

    fixture.ok("update_group", json!({ "id": id, "name": "Renamed" })).await;
    let group = fixture.get_group(fixture.alice(), id).await.unwrap();
    assert_eq!(group.meta.name, "Renamed");
    assert_eq!(group.meta.resource_id, Some(resource));

    let output = fixture.ok("update_group", json!({ "id": id, "resource_id": 0 })).await;
    assert_eq!(output, json!({ "id": id, "name": "Renamed", "resource": null }));
    assert_eq!(fixture.get_group(fixture.alice(), id).await.unwrap().meta.resource_id, None);

    let error = fixture.err("update_group", json!({ "id": id })).await;
    assert!(error.contains("name or resource_id"), "{error}");
}

#[tokio::test]
async fn move_models_to_group_moves_only_what_is_elsewhere()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let from = fixture.group(fixture.alice(), "From", &[cube]).await;
    let to = fixture.group(fixture.alice(), "To", &[plate]).await;

    let output = fixture.ok("move_models_to_group", json!({ "group_id": to, "model_ids": [cube, plate] })).await;
    assert_eq!(output["group"], json!({ "id": to, "name": "To" }));
    assert_eq!(output["model_count"], 2);
    assert_eq!(output["moved_from"], json!([{ "id": from, "name": "From", "models_moved": 1, "now_empty": true }]));
    assert_eq!(fixture.get_group(fixture.alice(), to).await.unwrap().models.len(), 2);

    let error = fixture.err("move_models_to_group", json!({ "group_id": to, "model_ids": [] })).await;
    assert!(error.contains("at least one"), "{error}");
}

#[tokio::test]
async fn ungroup_keeps_models()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let id = fixture.group(fixture.alice(), "Set", &[cube, plate]).await;

    let output = fixture.ok("ungroup", json!({ "group_ids": [id] })).await;
    assert_eq!(output["ungrouped"], json!([{ "id": id, "name": "Set", "model_count": 2 }]));

    assert!(fixture.get_group(fixture.alice(), id).await.is_none());
    for model in [cube, plate] {
        assert!(fixture.library.model(fixture.alice(), model).await.unwrap().group.is_none());
    }
}

#[tokio::test]
async fn delete_models_removes_files_but_keeps_shared_ones()
{
    let fixture = Fixture::new().await;
    let library = &fixture.library;
    let cube = library.cube_id;
    let shared_file = library.write_stl("shared", 40.0);
    let shared = library.import(fixture.alice(), &shared_file).await[0];
    let bobs = library.import(fixture.bob(), &shared_file).await[0];
    library.generate_thumbnail(fixture.alice(), cube).await;

    let cube_blob = library.model(fixture.alice(), cube).await.unwrap().blob;
    let shared_blob = library.model(fixture.alice(), shared).await.unwrap().blob;
    let cube_file = export_service::get_model_path_for_blob(&cube_blob, &library.state);
    let cube_image = export_service::get_image_path_for_blob(&cube_blob, &library.state);
    let shared_path = export_service::get_model_path_for_blob(&shared_blob, &library.state);
    assert!(cube_file.exists() && cube_image.exists() && shared_path.exists());

    let output = fixture.ok("delete_models", json!({ "model_ids": [cube, shared, cube] })).await;
    assert_eq!(output["deleted"], json!([{ "id": cube, "name": "cube" }, { "id": shared, "name": "shared" }]));

    assert!(library.model(fixture.alice(), cube).await.is_none());
    assert!(!cube_file.exists() && !cube_image.exists());
    assert!(shared_path.exists());
    assert!(library.model(fixture.bob(), bobs).await.is_some());

    let error = fixture.err("delete_models", json!({ "model_ids": [] })).await;
    assert!(error.contains("between 1 and 100"), "{error}");
    let error = fixture.err("delete_models", json!({ "model_ids": (0..101).collect::<Vec<i64>>() })).await;
    assert!(error.contains("between 1 and 100"), "{error}");
}

#[tokio::test]
async fn delete_label_returns_its_name_and_keeps_models()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let toys = fixture.label(fixture.alice(), "Toys").await;
    label_db::add_labels_on_models(&fixture.library.state.db, fixture.alice(), &[toys], &[cube], None)
        .await
        .unwrap();

    let output = fixture.ok("delete_label", json!({ "label_id": toys })).await;
    assert_eq!(output, json!({ "id": toys, "name": "Toys" }));
    assert!(fixture.labels(fixture.alice()).await.is_empty());
    assert!(fixture.library.model(fixture.alice(), cube).await.unwrap().labels.is_empty());
}

#[tokio::test]
async fn library_changed_fires_once_per_successful_call()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let id = fixture.library.alice.user.id;
    let label = fixture.ok("create_label", json!({ "name": "A" })).await["id"].clone();
    fixture.ok("update_label", json!({ "id": label, "name": "B" })).await;
    fixture
        .ok("update_models", json!({ "models": [{ "id": cube, "printed": true }, { "id": plate, "printed": true }] }))
        .await;
    fixture.ok("label_models", json!({ "model_ids": [cube, plate], "add_label_ids": [label] })).await;
    let group = fixture.ok("create_group", json!({ "name": "G", "model_ids": [cube] })).await["id"].clone();
    fixture.ok("update_group", json!({ "id": group, "name": "H" })).await;
    fixture.ok("move_models_to_group", json!({ "group_id": group, "model_ids": [plate] })).await;
    fixture.ok("ungroup", json!({ "group_ids": [group] })).await;
    fixture.ok("delete_label", json!({ "label_id": label })).await;
    fixture.ok("delete_models", json!({ "model_ids": [cube, plate] })).await;

    assert_eq!(fixture.server.changes(), vec![id; 10]);

    fixture.err("delete_models", json!({ "model_ids": [cube] })).await;
    assert_eq!(fixture.server.changes().len(), 10);
}

#[tokio::test]
async fn ids_that_are_not_groups_are_refused()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let group = fixture.group(fixture.alice(), "Set", &[plate]).await;
    let before = fixture.snapshot().await;
    // search_groups lists a model without a group under its negated id
    let loose = -cube;
    let expected = format!(
        "{loose} is not a group: it stands for the single model {cube}. Use create_group with model_ids [{cube}]"
    );

    for (tool, arguments) in [
        ("update_group", json!({ "id": loose, "name": "New" })),
        ("update_group", json!({ "id": loose, "resource_id": 0 })),
        ("move_models_to_group", json!({ "group_id": loose, "model_ids": [plate] })),
        ("ungroup", json!({ "group_ids": [group, loose] })),
    ] {
        assert_eq!(fixture.err(tool, arguments).await, expected, "{tool}");
    }

    let error = fixture.err("update_group", json!({ "id": 0, "name": "New" })).await;
    assert!(error.contains("0 is not a group"), "{error}");

    assert_eq!(fixture.snapshot().await, before);
    assert!(fixture.server.changes().is_empty());
}

#[tokio::test]
async fn delete_models_refuses_a_model_that_was_replaced_while_waiting()
{
    let fixture = Fixture::new().await;
    let library = &fixture.library;
    let db = &library.state.db;
    let old = library.import(fixture.alice(), &library.write_stl("old", 40.0)).await[0];
    let blob_id = library.model(fixture.alice(), library.plate_id).await.unwrap().blob.id;
    let import = library.state.import_mutex.lock().await;

    let replace = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        model_db::delete_models(db, fixture.alice(), &[old]).await.unwrap();
        let new = model_db::add_model(db, fixture.alice(), "newcomer", blob_id, None, None).await.unwrap();
        drop(import);
        new
    };
    let (error, new) =
        tokio::join!(fixture.err("delete_models", json!({ "model_ids": [library.cube_id, old] })), replace);

    assert_eq!(new, old, "the id should be reused for this test to mean anything");
    assert_eq!(error, format!("Model {old} changed while waiting; nothing was deleted"));
    assert_eq!(library.model(fixture.alice(), new).await.unwrap().name, "newcomer");
    assert!(library.model(fixture.alice(), library.cube_id).await.is_some());
    assert!(fixture.server.changes().is_empty());
}

#[tokio::test]
async fn id_lists_are_capped()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let group = fixture.group(fixture.alice(), "Set", &[cube]).await;
    let many = vec![cube; 101];
    let before = fixture.snapshot().await;

    for (tool, arguments, field) in [
        ("label_models", json!({ "model_ids": many, "add_label_ids": [1] }), "model_ids"),
        ("label_models", json!({ "model_ids": [cube], "add_label_ids": many }), "add_label_ids"),
        ("label_models", json!({ "model_ids": [cube], "remove_label_ids": many }), "remove_label_ids"),
        ("create_group", json!({ "name": "New", "model_ids": many }), "model_ids"),
        ("move_models_to_group", json!({ "group_id": group, "model_ids": many }), "model_ids"),
        ("ungroup", json!({ "group_ids": vec![group; 101] }), "group_ids"),
    ] {
        let error = fixture.err(tool, arguments).await;
        assert_eq!(error, format!("{field} takes at most 100 ids per call"), "{tool}");
    }

    assert_eq!(fixture.snapshot().await, before);
}

#[tokio::test]
async fn simultaneous_model_updates_both_survive()
{
    let fixture = Fixture::new().await;
    let id = fixture.library.cube_id;

    for round in 0..10 {
        let (description, link) = (format!("Round {round}"), format!("https://example.com/{round}"));
        tokio::join!(
            fixture.ok("update_models", json!({ "models": [{ "id": id, "description": description }] })),
            fixture.ok("update_models", json!({ "models": [{ "id": id, "link": link }] })),
        );

        let model = fixture.library.model(fixture.alice(), id).await.unwrap();
        assert_eq!(model.description, Some(description));
        assert_eq!(model.link, Some(link));
    }
}

#[tokio::test]
async fn saving_in_the_app_during_a_large_update_is_kept()
{
    let fixture = Fixture::new().await;
    let library = &fixture.library;
    let db = &library.state.db;
    let blob_id = library.model(fixture.alice(), library.cube_id).await.unwrap().blob.id;
    let mut ids = Vec::new();

    for _ in 0..100 {
        ids.push(model_db::add_model(db, fixture.alice(), "model", blob_id, None, None).await.unwrap());
    }

    let updates: Vec<Value> = ids.iter().map(|id| json!({ "id": id, "printed": true })).collect();
    let (first, last) = (ids[0], ids[99]);
    let save = async {
        while library.model(fixture.alice(), first).await.unwrap().flags.is_empty() {}
        model_db::edit_model(db, fixture.alice(), last, "model", None, Some("Saved"), ModelFlags::empty(), None)
            .await
            .unwrap();
    };
    tokio::join!(fixture.ok("update_models", json!({ "models": updates })), save);

    let model = library.model(fixture.alice(), last).await.unwrap();
    assert_eq!(model.description.as_deref(), Some("Saved"));
    assert_eq!(model.flags.bits(), ModelFlags::Printed.bits());
}

#[tokio::test]
async fn simultaneous_labelling_adds_one_row()
{
    let fixture = Fixture::new().await;
    let id = fixture.library.cube_id;

    for round in 0..10 {
        let label = fixture.label(fixture.alice(), &format!("Label {round}")).await;
        let arguments = json!({ "model_ids": [id], "add_label_ids": [label] });
        tokio::join!(fixture.ok("label_models", arguments.clone()), fixture.ok("label_models", arguments));

        let model = fixture.library.model(fixture.alice(), id).await.unwrap();
        assert_eq!(model.labels.iter().filter(|found| found.id == label).count(), 1);
    }
}

#[tokio::test]
async fn simultaneous_labels_with_one_name_create_one()
{
    let fixture = Fixture::new().await;
    let token = &fixture.library.alice.edit_token;

    for round in 0..10 {
        let arguments = json!({ "name": format!("Label {round}") });
        let (first, second) = tokio::join!(
            fixture.server.call_tool(token, "create_label", arguments.clone()),
            fixture.server.call_tool(token, "create_label", arguments),
        );

        assert_eq!([first, second].iter().filter(|result| result["isError"] == true).count(), 1);
        assert_eq!(fixture.labels(fixture.alice()).await.len(), round + 1);
    }
}
