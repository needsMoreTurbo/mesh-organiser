mod common;

use common::{TestLibrary, TestServer};
use db::{model::ModelFlags, print_queue_db};
use serde_json::{Value, json};

struct Fixture {
    library: TestLibrary,
    server: TestServer,
}

impl Fixture {
    async fn new() -> Self
    {
        let library = TestLibrary::new().await;
        let server = library.server();
        Fixture { library, server }
    }

    async fn ok(&self, name: &str, arguments: Value) -> Value
    {
        self.server.tool_output(&self.library.alice.edit_token, name, arguments).await
    }

    async fn err(&self, name: &str, arguments: Value) -> String
    {
        self.server.tool_error(&self.library.alice.edit_token, name, arguments).await
    }

    /// Queues one entry per model and returns the item ids.
    async fn queue(&self, model_ids: &[i64]) -> Vec<i64>
    {
        let items: Vec<Value> = model_ids.iter().map(|id| json!({ "model_id": id })).collect();
        item_ids(&self.ok("queue_models", json!({ "items": items })).await)
    }

    async fn list(&self) -> Value
    {
        self.ok("list_print_queue", json!({ "include_finished": true })).await
    }

    async fn printed(&self, model_id: i64) -> bool
    {
        let model = self.library.model(&self.library.alice.user, model_id).await.unwrap();
        model.flags.contains(ModelFlags::Printed)
    }

    /// Both queues, as the database has them.
    async fn snapshot(&self) -> String
    {
        let db = &self.library.state.db;
        let alice = print_queue_db::get_queue(db, &self.library.alice.user, true).await.unwrap();
        let bob = print_queue_db::get_queue(db, &self.library.bob.user, true).await.unwrap();

        serde_json::to_string(&(alice, bob)).unwrap()
    }
}

fn item_ids(output: &Value) -> Vec<i64>
{
    output["items"].as_array().unwrap().iter().map(|item| item["item_id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn queue_then_list_in_order()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);

    let added = fixture
        .ok(
            "queue_models",
            json!({ "items": [{ "model_id": plate, "quantity": 3, "notes": " PETG " }, { "model_id": cube }] }),
        )
        .await;
    let ids = item_ids(&added);
    assert_eq!(ids.len(), 2);

    let listed = fixture.ok("list_print_queue", json!({})).await;
    assert_eq!(listed["items"], added["items"]);

    let first = &listed["items"][0];
    assert_eq!(first["item_id"], ids[0]);
    assert_eq!(first["model_id"], plate);
    assert_eq!(first["model_name"], "plate");
    assert_eq!(first["quantity"], 3);
    assert_eq!(first["notes"], "PETG");
    assert_eq!(first["status"], "waiting");
    assert_eq!(listed["items"][1]["model_name"], "cube");
    assert_eq!(listed["items"][1]["quantity"], 1);
    assert_eq!(listed["items"][1]["notes"], Value::Null);
    assert_eq!(fixture.server.changes(), [fixture.library.alice.user.id]);
}

#[tokio::test]
async fn long_queue_is_listed_in_pages()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let ids = fixture.queue(&[cube; 30]).await;
    let page = |arguments: Value| fixture.ok("list_print_queue", arguments);

    let first = page(json!({})).await;
    assert_eq!(item_ids(&first), ids[..25]);
    assert_eq!((&first["total"], &first["has_more"]), (&json!(30), &json!(true)));

    let second = page(json!({ "page": 2 })).await;
    assert_eq!(item_ids(&second), ids[25..]);
    assert_eq!(second["has_more"], false);

    assert_eq!(page(json!({ "page_size": 30 })).await["has_more"], false);
    assert_eq!(item_ids(&page(json!({ "page": 9 })).await), [] as [i64; 0]);
    assert!(fixture.err("list_print_queue", json!({ "page": 0 })).await.contains("page starts at 1"));
}

#[tokio::test]
async fn at_front_goes_first()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let back = fixture.queue(&[cube]).await;

    let front = fixture
        .ok("queue_models", json!({ "items": [{ "model_id": plate }, { "model_id": cube }], "at_front": true }))
        .await;
    let front = item_ids(&front);

    assert_eq!(item_ids(&fixture.list().await), [front[0], front[1], back[0]]);
}

#[tokio::test]
async fn items_can_be_changed_and_moved()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let ids = fixture.queue(&[cube, plate, cube]).await;
    let (a, b, c) = (ids[0], ids[1], ids[2]);

    let item = fixture.ok("update_queue_item", json!({ "item_id": c, "move_to": { "place": "front" } })).await;
    assert_eq!(item["model_name"], "cube");
    assert_eq!(item_ids(&fixture.list().await), [c, a, b]);

    fixture.ok("update_queue_item", json!({ "item_id": c, "move_to": { "place": "back" } })).await;
    assert_eq!(item_ids(&fixture.list().await), [a, b, c]);

    fixture.ok("update_queue_item", json!({ "item_id": c, "move_to": { "before_item_id": b } })).await;
    assert_eq!(item_ids(&fixture.list().await), [a, c, b]);

    let item = fixture.ok("update_queue_item", json!({ "item_id": a, "quantity": 5, "notes": "red" })).await;
    assert_eq!((&item["quantity"], &item["notes"]), (&json!(5), &json!("red")));
    let item = fixture.ok("update_queue_item", json!({ "item_id": a, "notes": "" })).await;
    assert_eq!((&item["quantity"], &item["notes"]), (&json!(5), &Value::Null));

    fixture.ok("update_queue_item", json!({ "item_id": a, "status": "printing" })).await;
    let item = fixture
        .ok("update_queue_item", json!({ "item_id": a, "status": "waiting", "move_to": { "before_item_id": b } }))
        .await;
    assert_eq!(item["status"], "waiting");
    assert_eq!(item_ids(&fixture.list().await), [c, a, b]);

    let removed = fixture.ok("remove_from_queue", json!({ "item_ids": [b, c, b] })).await;
    assert_eq!(item_ids(&removed), [b, c]);
    assert_eq!(removed["items"][0]["model_name"], "plate");
    assert_eq!(item_ids(&fixture.list().await), [a]);
    assert!(fixture.library.model(&fixture.library.alice.user, plate).await.is_some());
}

#[tokio::test]
async fn done_marks_printed_and_leaves_queue()
{
    let fixture = Fixture::new().await;
    let (cube, plate) = (fixture.library.cube_id, fixture.library.plate_id);
    let ids = fixture.queue(&[cube, plate]).await;

    let item = fixture.ok("update_queue_item", json!({ "item_id": ids[0], "status": "done" })).await;
    assert_eq!(item["status"], "done");
    assert!(item["finished"].is_string());
    assert!(fixture.printed(cube).await);
    assert!(!fixture.printed(plate).await);

    assert_eq!(item_ids(&fixture.ok("list_print_queue", json!({})).await), [ids[1]]);
    assert_eq!(item_ids(&fixture.list().await), [ids[1], ids[0]]);
}

#[tokio::test]
async fn bad_ids_are_all_named_and_nothing_changes()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let ids = fixture.queue(&[cube]).await;
    let before = fixture.snapshot().await;
    let changes = fixture.server.changes();

    for (name, arguments, expected) in [
        ("queue_models", json!({ "items": [{ "model_id": 901 }, { "model_id": cube }, { "model_id": 902 }] }), "901, 902"),
        ("remove_from_queue", json!({ "item_ids": [901, ids[0], 902] }), "901, 902"),
        ("update_queue_item", json!({ "item_id": 901, "quantity": 2 }), "901"),
        ("update_queue_item", json!({ "item_id": 901, "move_to": { "before_item_id": 902 } }), "901, 902"),
        (
            "update_queue_item",
            json!({ "item_id": ids[0], "quantity": 2, "move_to": { "before_item_id": 902 } }),
            "902",
        ),
    ] {
        let error = fixture.err(name, arguments).await;
        assert!(error.contains(expected) && error.contains("not found"), "{error}");
    }

    assert_eq!(fixture.snapshot().await, before);
    assert_eq!(fixture.server.changes(), changes);
}

#[tokio::test]
async fn invalid_calls_change_nothing()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let ids = fixture.queue(&[cube, cube, cube]).await;
    let (a, b, printing) = (ids[0], ids[1], ids[2]);
    fixture.ok("update_queue_item", json!({ "item_id": printing, "status": "printing" })).await;
    let before = fixture.snapshot().await;
    let changes = fixture.server.changes();
    let front = json!({ "place": "front" });
    let many_models = vec![json!({ "model_id": cube }); 101];

    for (name, arguments, expected) in [
        ("queue_models", json!({ "items": [] }), "between 1 and 100"),
        ("queue_models", json!({ "items": many_models }), "between 1 and 100"),
        ("queue_models", json!({ "items": [{ "model_id": cube }, { "model_id": cube, "quantity": 0 }] }), "Quantity"),
        ("queue_models", json!({ "items": [{ "model_id": cube, "notes": "x".repeat(1001) }] }), "Notes"),
        ("remove_from_queue", json!({ "item_ids": [] }), "at least one"),
        ("remove_from_queue", json!({ "item_ids": vec![a; 101] }), "at most 100"),
        ("update_queue_item", json!({ "item_id": a }), "Nothing to change"),
        ("update_queue_item", json!({ "item_id": a, "quantity": 1000, "move_to": { "place": "back" } }), "Quantity"),
        ("update_queue_item", json!({ "item_id": a, "status": "done", "move_to": front }), "waiting"),
        ("update_queue_item", json!({ "item_id": printing, "quantity": 2, "move_to": front }), "waiting"),
        ("update_queue_item", json!({ "item_id": a, "move_to": {} }), "either place or before_item_id"),
        (
            "update_queue_item",
            json!({ "item_id": a, "move_to": { "place": "front", "before_item_id": b } }),
            "either place or before_item_id",
        ),
        ("update_queue_item", json!({ "item_id": a, "quantity": 2, "move_to": { "before_item_id": a } }), "itself"),
        (
            "update_queue_item",
            json!({ "item_id": a, "quantity": 2, "move_to": { "before_item_id": printing } }),
            "still waiting",
        ),
    ] {
        let error = fixture.err(name, arguments).await;
        assert!(error.contains(expected), "{name}: {error}");
    }

    assert_eq!(fixture.snapshot().await, before);
    assert_eq!(fixture.server.changes(), changes);
}

#[tokio::test]
async fn other_users_items_are_not_found()
{
    let fixture = Fixture::new().await;
    let bob = &fixture.library.bob.edit_token;
    let secret = fixture.library.secret_id;
    let theirs = fixture
        .server
        .tool_output(bob, "queue_models", json!({ "items": [{ "model_id": secret }] }))
        .await;
    let theirs = item_ids(&theirs)[0];
    let mine = fixture.queue(&[fixture.library.cube_id]).await[0];
    let before = fixture.snapshot().await;

    for (name, arguments, id) in [
        ("queue_models", json!({ "items": [{ "model_id": secret }] }), secret),
        ("update_queue_item", json!({ "item_id": theirs, "status": "done" }), theirs),
        ("update_queue_item", json!({ "item_id": mine, "move_to": { "before_item_id": theirs } }), theirs),
        ("remove_from_queue", json!({ "item_ids": [mine, theirs] }), theirs),
    ] {
        let error = fixture.err(name, arguments).await;
        assert!(error.contains(&format!(" {id} was not found")), "{error}");
    }

    assert_eq!(item_ids(&fixture.list().await), [mine]);
    assert_eq!(fixture.snapshot().await, before);
}

#[tokio::test]
async fn read_only_token_can_list_but_not_change()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let id = fixture.queue(&[cube]).await[0];
    let token = &fixture.library.alice.read_token;
    let before = fixture.snapshot().await;

    let listed = fixture.server.tool_output(token, "list_print_queue", json!({})).await;
    assert_eq!(item_ids(&listed), [id]);

    for (name, arguments) in [
        ("queue_models", json!({ "items": [{ "model_id": cube }] })),
        ("update_queue_item", json!({ "item_id": id, "status": "done" })),
        ("remove_from_queue", json!({ "item_ids": [id] })),
    ] {
        let error = fixture.server.tool_error(token, name, arguments).await;
        assert!(error.contains("read-only"), "{error}");
    }

    assert_eq!(fixture.snapshot().await, before);
}

#[tokio::test]
async fn overview_counts_queue()
{
    let fixture = Fixture::new().await;
    let cube = fixture.library.cube_id;
    let ids = fixture.queue(&[cube, cube, cube, cube]).await;
    fixture.ok("update_queue_item", json!({ "item_id": ids[0], "status": "printing" })).await;
    fixture.ok("update_queue_item", json!({ "item_id": ids[1], "status": "done" })).await;

    let overview = fixture.ok("library_overview", json!({})).await;

    assert_eq!(overview["queued_count"], 2);
    assert_eq!(overview["printing_count"], 1);
}
