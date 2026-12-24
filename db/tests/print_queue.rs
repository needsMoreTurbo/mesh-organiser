use db::{
    blob_db,
    db_context::{DbContext, setup_db},
    model::{ModelFlags, NewQueueItem, QueueItem, QueueItemUpdate, QueuePlace, QueueStatus, User},
    model_db,
    print_queue_db::{self, QueueError},
    user_db,
};
use sqlx::{Row, sqlite::SqliteConnectOptions};
use tempfile::TempDir;

const OLD_TIME: &str = "2000-01-01T00:00:00Z";

async fn setup() -> (TempDir, DbContext, User, User)
{
    let dir = tempfile::tempdir().unwrap();
    let db = setup_db(&dir.path().join("db.sqlite"), &dir.path().join("backups")).await;
    let alice = add_user(&db, "alice").await;
    let bob = add_user(&db, "bob").await;

    (dir, db, alice, bob)
}

async fn add_user(db: &DbContext, name: &str) -> User
{
    let id = user_db::add_user(db, name, &format!("{name}@example.com"), "password").await.unwrap();

    user_db::get_user_by_id(db, id).await.unwrap().unwrap()
}

async fn add_model(db: &DbContext, user: &User, name: &str) -> i64
{
    let blob_id = blob_db::add_blob(db, &format!("{}-{name}", user.username), "stl", 1, None).await.unwrap();

    model_db::add_model(db, user, name, blob_id, None, Some(OLD_TIME)).await.unwrap()
}

fn new_item(model_id: i64) -> NewQueueItem
{
    NewQueueItem { model_id, quantity: 1, notes: None }
}

fn to_status(status: QueueStatus) -> QueueItemUpdate
{
    QueueItemUpdate { status: Some(status), ..Default::default() }
}

/// Queues the model `count` times at the back and returns the item ids
async fn queue(db: &DbContext, user: &User, model_id: i64, count: usize) -> Vec<i64>
{
    let items = (0..count).map(|_| new_item(model_id)).collect::<Vec<_>>();

    ids(&print_queue_db::add_to_queue(db, user, &items, QueuePlace::Back).await.unwrap())
}

async fn set_status(db: &DbContext, user: &User, id: i64, status: QueueStatus) -> QueueItem
{
    print_queue_db::update_queue_item(db, user, id, to_status(status)).await.unwrap()
}

fn ids(items: &[QueueItem]) -> Vec<i64>
{
    items.iter().map(|x| x.id).collect()
}

async fn queue_ids(db: &DbContext, user: &User) -> Vec<i64>
{
    ids(&print_queue_db::get_queue(db, user, true).await.unwrap())
}

/// Waiting item ids by position, after checking that the positions are exactly 1, 2, 3 and so on
async fn waiting_ids(db: &DbContext, user: &User) -> Vec<i64>
{
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT queue_id, queue_position FROM print_queue WHERE queue_user_id = ? AND queue_status = 0 ORDER BY queue_position",
    )
    .bind(user.id)
    .fetch_all(db)
    .await
    .unwrap();

    let positions = rows.iter().map(|x| x.1).collect::<Vec<_>>();
    assert_eq!(positions, (1..=rows.len() as i64).collect::<Vec<_>>());

    rows.into_iter().map(|x| x.0).collect()
}

/// Every stored value of the queue and the models, to check that nothing changed
async fn snapshot(db: &DbContext) -> Vec<String>
{
    sqlx::query(
        "SELECT json_array(queue_id, queue_user_id, queue_model_id, queue_position, queue_quantity, queue_notes, queue_status, queue_added, queue_finished) FROM print_queue
         UNION ALL
         SELECT json_array(model_id, model_name, model_url, model_desc, model_flags, model_last_modified) FROM models",
    )
    .fetch_all(db)
    .await
    .unwrap()
    .iter()
    .map(|row| row.get(0))
    .collect()
}

fn invalid_text<T>(result: Result<T, QueueError>) -> String
{
    match result
    {
        Err(QueueError::Invalid(text)) => text,
        Err(e) => panic!("expected Invalid, got {e:?}"),
        Ok(_) => panic!("expected Invalid, got a success"),
    }
}

fn is_not_found<T>(result: Result<T, QueueError>) -> bool
{
    matches!(result, Err(QueueError::NotFound))
}

#[tokio::test]
async fn items_keep_their_order()
{
    let (_dir, db, alice, bob) = setup().await;
    let (a, b, c) = (add_model(&db, &alice, "a").await, add_model(&db, &alice, "b").await, add_model(&db, &alice, "c").await);

    let items = [
        NewQueueItem { model_id: c, quantity: 3, notes: Some("  0.2 mm ".into()) },
        NewQueueItem { model_id: a, quantity: 1, notes: Some("   ".into()) },
    ];
    let first = print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Back).await.unwrap();
    let second = print_queue_db::add_to_queue(&db, &alice, &[new_item(b)], QueuePlace::Back).await.unwrap();

    assert_eq!(first[0].quantity, 3);
    assert_eq!(first[0].notes.as_deref(), Some("0.2 mm"));
    assert_eq!(first[1].notes, None);
    assert!(first[0].status == QueueStatus::Waiting);
    assert!(first[0].finished.is_none());

    let stored = print_queue_db::get_queue(&db, &alice, false).await.unwrap();
    assert_eq!(stored.iter().map(|x| x.model_id).collect::<Vec<_>>(), vec![c, a, b]);
    assert_eq!(ids(&stored), vec![first[0].id, first[1].id, second[0].id]);
    assert_eq!(serde_json::to_value(&stored[0]).unwrap(), serde_json::to_value(&first[0]).unwrap());

    // Printing comes first in the order it was started, then waiting, then finished
    let extra = queue(&db, &alice, a, 2).await;
    set_status(&db, &alice, second[0].id, QueueStatus::Printing).await;
    set_status(&db, &alice, first[0].id, QueueStatus::Printing).await;
    set_status(&db, &alice, extra[0], QueueStatus::Done).await;

    assert_eq!(queue_ids(&db, &alice).await, vec![second[0].id, first[0].id, first[1].id, extra[1], extra[0]]);
    assert_eq!(waiting_ids(&db, &alice).await, vec![first[1].id, extra[1]]);
    assert_eq!(print_queue_db::get_queue(&db, &alice, false).await.unwrap().len(), 4);

    let counts = print_queue_db::get_queue_counts(&db, &alice).await.unwrap();
    assert_eq!((counts.waiting, counts.printing), (2, 2));

    let counts = print_queue_db::get_queue_counts(&db, &bob).await.unwrap();
    assert_eq!((counts.waiting, counts.printing), (0, 0));
}

#[tokio::test]
async fn add_at_front_keeps_given_order()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let old = queue(&db, &alice, model, 2).await;

    let items = [new_item(model), new_item(model)];
    let front = ids(&print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Front).await.unwrap());
    assert_eq!(waiting_ids(&db, &alice).await, vec![front[0], front[1], old[0], old[1]]);

    let before = ids(&print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Before(old[1])).await.unwrap());
    assert_eq!(waiting_ids(&db, &alice).await, vec![front[0], front[1], old[0], before[0], before[1], old[1]]);
}

#[tokio::test]
async fn move_front_back_and_before()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let q = queue(&db, &alice, model, 5).await;

    for (id, place, expected) in [
        (q[2], QueuePlace::Front, [2, 0, 1, 3, 4]),
        (q[0], QueuePlace::Back, [2, 1, 3, 4, 0]),
        (q[4], QueuePlace::Before(q[1]), [2, 4, 1, 3, 0]),
        (q[2], QueuePlace::Before(q[3]), [4, 1, 2, 3, 0]),
        (q[1], QueuePlace::Before(q[1]), [4, 1, 2, 3, 0]),
        (q[4], QueuePlace::Front, [4, 1, 2, 3, 0]),
    ]
    {
        print_queue_db::move_queue_item(&db, &alice, id, place).await.unwrap();
        assert_eq!(waiting_ids(&db, &alice).await, expected.map(|x| q[x]).to_vec());
    }

    // Only waiting items can be moved or be moved in front of
    set_status(&db, &alice, q[0], QueueStatus::Printing).await;
    set_status(&db, &alice, q[1], QueueStatus::Done).await;
    let before = snapshot(&db).await;

    for id in [q[0], q[1]]
    {
        for place in [QueuePlace::Front, QueuePlace::Before(id)]
        {
            invalid_text(print_queue_db::move_queue_item(&db, &alice, id, place).await);
        }

        invalid_text(print_queue_db::move_queue_item(&db, &alice, q[2], QueuePlace::Before(id)).await);
        invalid_text(print_queue_db::add_to_queue(&db, &alice, &[new_item(model)], QueuePlace::Before(id)).await);
    }

    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moves_at_the_same_time_leave_no_ties()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let q = queue(&db, &alice, model, 28).await;
    let (moved, finished, removed) = (&q[..20], &q[20..24], &q[24..]);

    // Of every 8 tasks, 5 move an item and the others add, finish and remove one
    let tasks = (0..32).map(|i| {
        let (db, alice, round) = (db.clone(), alice.clone(), i / 8);
        let index = round * 5 + i % 8;
        let (id, target) = (moved[index % 20], moved[(index + 7) % 20]);
        let (to_finish, to_remove) = (finished[round], removed[round]);

        tokio::spawn(async move {
            match i % 8
            {
                0 | 3 => print_queue_db::move_queue_item(&db, &alice, id, QueuePlace::Front).await?,
                1 => print_queue_db::move_queue_item(&db, &alice, id, QueuePlace::Back).await?,
                2 | 4 => print_queue_db::move_queue_item(&db, &alice, id, QueuePlace::Before(target)).await?,
                5 => return Ok(ids(&print_queue_db::add_to_queue(&db, &alice, &[new_item(model)], QueuePlace::Before(target)).await?)),
                6 => drop(print_queue_db::update_queue_item(&db, &alice, to_finish, to_status(QueueStatus::Done)).await?),
                _ => print_queue_db::remove_from_queue(&db, &alice, &[to_remove]).await?,
            }

            Ok::<_, QueueError>(Vec::new())
        })
    }).collect::<Vec<_>>();

    let mut expected = moved.to_vec();

    for task in tasks
    {
        expected.extend(task.await.unwrap().unwrap());
    }

    let mut waiting = waiting_ids(&db, &alice).await;
    waiting.sort();
    expected.sort();
    assert_eq!(expected.len(), 24);
    assert_eq!(waiting, expected);

    let mut all = queue_ids(&db, &alice).await;
    all.sort();
    expected.extend(finished);
    expected.sort();
    assert_eq!(all, expected);
}

#[tokio::test]
async fn same_model_can_be_queued_twice()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;

    let mut q = queue(&db, &alice, model, 2).await;
    q.extend(queue(&db, &alice, model, 1).await);

    assert_eq!(waiting_ids(&db, &alice).await, q);

    set_status(&db, &alice, q[1], QueueStatus::Done).await;
    assert_eq!(waiting_ids(&db, &alice).await, vec![q[0], q[2]]);
}

#[tokio::test]
async fn done_marks_only_the_printed_flag()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let other = add_model(&db, &alice, "b").await;
    model_db::edit_model(&db, &alice, model, "name", Some("link"), Some("desc"), ModelFlags::Favorite, Some(OLD_TIME)).await.unwrap();
    let q = queue(&db, &alice, model, 3).await;

    set_status(&db, &alice, q[0], QueueStatus::Printing).await;
    let models = model_db::get_models_via_ids(&db, &alice, vec![model]).await.unwrap();
    assert!(!models[0].flags.contains(ModelFlags::Printed));
    assert_eq!(models[0].last_modified, OLD_TIME);

    let item = set_status(&db, &alice, q[1], QueueStatus::Done).await;
    assert!(item.status == QueueStatus::Done);
    assert!(item.finished.is_some());
    assert_eq!(waiting_ids(&db, &alice).await, vec![q[2]]);

    let models = model_db::get_models_via_ids(&db, &alice, vec![model]).await.unwrap();
    assert_eq!(models[0].flags.bits(), (ModelFlags::Printed | ModelFlags::Favorite).bits());
    assert_eq!(models[0].name, "name");
    assert_eq!(models[0].link.as_deref(), Some("link"));
    assert_eq!(models[0].description.as_deref(), Some("desc"));
    assert_ne!(models[0].last_modified, OLD_TIME);

    let models = model_db::get_models_via_ids(&db, &alice, vec![other]).await.unwrap();
    assert!(models[0].flags.is_empty());
    assert_eq!(models[0].last_modified, OLD_TIME);

    // Moving it back keeps the mark
    set_status(&db, &alice, q[1], QueueStatus::Waiting).await;
    let models = model_db::get_models_via_ids(&db, &alice, vec![model]).await.unwrap();
    assert!(models[0].flags.contains(ModelFlags::Printed));
}

#[tokio::test]
async fn done_twice_keeps_first_time()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let id = queue(&db, &alice, model, 1).await[0];
    set_status(&db, &alice, id, QueueStatus::Done).await;

    sqlx::query("UPDATE print_queue SET queue_finished = ?").bind(OLD_TIME).execute(&db).await.unwrap();
    model_db::edit_model(&db, &alice, model, "a", None, None, ModelFlags::empty(), Some(OLD_TIME)).await.unwrap();
    let before = snapshot(&db).await;

    let item = set_status(&db, &alice, id, QueueStatus::Done).await;

    assert_eq!(item.finished.as_deref(), Some(OLD_TIME));
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn back_to_waiting_goes_last()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let q = queue(&db, &alice, model, 4).await;

    set_status(&db, &alice, q[0], QueueStatus::Done).await;
    set_status(&db, &alice, q[1], QueueStatus::Printing).await;

    let item = set_status(&db, &alice, q[0], QueueStatus::Waiting).await;
    assert!(item.finished.is_none());
    set_status(&db, &alice, q[1], QueueStatus::Waiting).await;
    assert_eq!(waiting_ids(&db, &alice).await, vec![q[2], q[3], q[0], q[1]]);

    // Already waiting, so it stays where it is
    set_status(&db, &alice, q[2], QueueStatus::Waiting).await;
    assert_eq!(waiting_ids(&db, &alice).await, vec![q[2], q[3], q[0], q[1]]);

    set_status(&db, &alice, q[3], QueueStatus::Done).await;
    assert!(set_status(&db, &alice, q[3], QueueStatus::Printing).await.finished.is_none());
}

#[tokio::test]
async fn foreign_model_or_item_is_not_found_and_changes_nothing()
{
    let (_dir, db, alice, bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let bobs_model = add_model(&db, &bob, "b").await;
    let mine = queue(&db, &alice, model, 2).await;
    let bobs = queue(&db, &bob, bobs_model, 2).await;
    let bobs_done = queue(&db, &bob, bobs_model, 1).await[0];
    set_status(&db, &bob, bobs_done, QueueStatus::Done).await;
    let before = snapshot(&db).await;

    for id in [bobs_model, 9999]
    {
        let items = [new_item(model), new_item(id)];
        assert!(is_not_found(print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Back).await));
    }

    for id in [bobs[0], bobs_done, 9999]
    {
        let edit = QueueItemUpdate { quantity: Some(5), notes: Some(Some("x".into())), status: None };

        assert!(is_not_found(print_queue_db::add_to_queue(&db, &alice, &[new_item(model)], QueuePlace::Before(id)).await));
        assert!(is_not_found(print_queue_db::update_queue_item(&db, &alice, id, edit).await));
        assert!(is_not_found(print_queue_db::update_queue_item(&db, &alice, id, to_status(QueueStatus::Done)).await));
        assert!(is_not_found(print_queue_db::update_queue_item(&db, &alice, id, QueueItemUpdate::default()).await));
        assert!(is_not_found(print_queue_db::move_queue_item(&db, &alice, id, QueuePlace::Front).await));
        assert!(is_not_found(print_queue_db::move_queue_item(&db, &alice, mine[0], QueuePlace::Before(id)).await));
        assert!(is_not_found(print_queue_db::remove_from_queue(&db, &alice, &[mine[0], id]).await));
    }

    assert_eq!(print_queue_db::clear_finished(&db, &alice).await.unwrap(), 0);
    assert_eq!(snapshot(&db).await, before);
    assert_eq!(queue_ids(&db, &alice).await, mine);

    // Changing one queue leaves the other alone
    print_queue_db::remove_from_queue(&db, &alice, &[mine[0], mine[0]]).await.unwrap();
    assert_eq!(waiting_ids(&db, &alice).await, vec![mine[1]]);
    assert_eq!(waiting_ids(&db, &bob).await, bobs);
    assert_eq!(print_queue_db::clear_finished(&db, &bob).await.unwrap(), 1);
}

#[tokio::test]
async fn limits_are_enforced()
{
    let (_dir, db, alice, bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let bobs_model = add_model(&db, &bob, "b").await;
    let id = queue(&db, &alice, model, 1).await[0];
    let before = snapshot(&db).await;

    for quantity in [0, -1, 1000, i64::MAX]
    {
        let items = [new_item(model), NewQueueItem { model_id: model, quantity, notes: None }];
        let text = invalid_text(print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Back).await);
        assert_eq!(text, "Quantity must be between 1 and 999");

        let update = QueueItemUpdate { quantity: Some(quantity), ..Default::default() };
        invalid_text(print_queue_db::update_queue_item(&db, &alice, id, update).await);
    }

    let long = "é".repeat(1001);
    let items = [NewQueueItem { model_id: model, quantity: 1, notes: Some(long.clone()) }];
    invalid_text(print_queue_db::add_to_queue(&db, &alice, &items, QueuePlace::Back).await);
    let update = QueueItemUpdate { notes: Some(Some(long)), ..Default::default() };
    invalid_text(print_queue_db::update_queue_item(&db, &alice, id, update).await);

    invalid_text(print_queue_db::add_to_queue(&db, &alice, &[], QueuePlace::Back).await);
    invalid_text(print_queue_db::remove_from_queue(&db, &alice, &[]).await);
    assert_eq!(snapshot(&db).await, before);

    let update = QueueItemUpdate { quantity: Some(999), notes: Some(Some(format!(" {} ", "é".repeat(1000)))), status: None };
    let item = print_queue_db::update_queue_item(&db, &alice, id, update).await.unwrap();
    assert_eq!(item.quantity, 999);
    assert_eq!(item.notes.unwrap().chars().count(), 1000);

    // Printing items count towards the limit, finished items don't
    set_status(&db, &alice, id, QueueStatus::Printing).await;
    let done = queue(&db, &alice, model, 1).await[0];
    set_status(&db, &alice, done, QueueStatus::Done).await;
    queue(&db, &alice, model, 998).await;
    let before = snapshot(&db).await;
    invalid_text(print_queue_db::add_to_queue(&db, &alice, &[new_item(model), new_item(model)], QueuePlace::Back).await);
    assert_eq!(snapshot(&db).await, before);

    let last = queue(&db, &alice, model, 1).await[0];
    let before = snapshot(&db).await;
    invalid_text(print_queue_db::add_to_queue(&db, &alice, &[new_item(model)], QueuePlace::Back).await);
    // The refused status also undoes the quantity and notes sent with it
    let update = QueueItemUpdate { quantity: Some(7), notes: Some(Some("again".into())), status: Some(QueueStatus::Waiting) };
    invalid_text(print_queue_db::update_queue_item(&db, &alice, done, update).await);
    invalid_text(print_queue_db::update_queue_item(&db, &alice, done, to_status(QueueStatus::Printing)).await);
    assert_eq!(snapshot(&db).await, before);

    // A full queue still allows other changes, and doesn't limit anyone else
    set_status(&db, &alice, id, QueueStatus::Waiting).await;
    set_status(&db, &alice, last, QueueStatus::Done).await;
    set_status(&db, &alice, done, QueueStatus::Waiting).await;
    queue(&db, &bob, bobs_model, 1).await;
}

#[tokio::test]
async fn deleting_a_model_removes_its_items()
{
    let (_dir, db, alice, _bob) = setup().await;
    let (a, b) = (add_model(&db, &alice, "a").await, add_model(&db, &alice, "b").await);
    let gone = queue(&db, &alice, a, 2).await;
    let kept = queue(&db, &alice, b, 2).await;
    set_status(&db, &alice, gone[1], QueueStatus::Done).await;

    model_db::delete_model(&db, &alice, a).await.unwrap();
    assert_eq!(queue_ids(&db, &alice).await, kept);

    // The gap left behind is closed by the next change
    let added = queue(&db, &alice, b, 1).await;
    assert_eq!(waiting_ids(&db, &alice).await, vec![kept[0], kept[1], added[0]]);
}

#[tokio::test]
async fn finished_list_is_capped()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let q = queue(&db, &alice, model, 53).await;

    for id in &q[..52]
    {
        set_status(&db, &alice, *id, QueueStatus::Done).await;
    }

    // Finished most recently, although it was finished first
    sqlx::query("UPDATE print_queue SET queue_finished = '2999-01-01T00:00:00Z' WHERE queue_id = ?").bind(q[0]).execute(&db).await.unwrap();

    let mut expected = vec![q[52], q[0]];
    expected.extend(q[3..52].iter().rev());
    assert_eq!(queue_ids(&db, &alice).await, expected);
    assert_eq!(ids(&print_queue_db::get_queue(&db, &alice, false).await.unwrap()), vec![q[52]]);

    assert_eq!(print_queue_db::clear_finished(&db, &alice).await.unwrap(), 52);
    assert_eq!(queue_ids(&db, &alice).await, vec![q[52]]);
}

#[tokio::test]
async fn old_database_upgrades()
{
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");

    let mut old = sqlx::migrate!("./migrations");
    old.migrations = old.migrations.iter().filter(|x| x.version < 20261225000000).cloned().collect::<Vec<_>>().into();

    let db = DbContext::connect_with(SqliteConnectOptions::new().filename(&path).create_if_missing(true)).await.unwrap();
    old.run(&db).await.unwrap();
    assert!(sqlx::query("SELECT * FROM print_queue").fetch_all(&db).await.is_err());
    let alice = add_user(&db, "alice").await;
    let model = add_model(&db, &alice, "a").await;
    db.close().await;

    let db = setup_db(&path, &dir.path().join("backups")).await;
    assert!(print_queue_db::get_queue(&db, &alice, true).await.unwrap().is_empty());
    let q = queue(&db, &alice, model, 1).await;
    assert_eq!(waiting_ids(&db, &alice).await, q);
}

#[tokio::test]
async fn left_out_notes_differ_from_null_notes()
{
    let (_dir, db, alice, _bob) = setup().await;
    let model = add_model(&db, &alice, "a").await;
    let id = queue(&db, &alice, model, 1).await[0];

    for (json, quantity, notes) in [
        (r#"{"notes":" blue "}"#, 1, Some("blue")),
        (r#"{"quantity":2}"#, 2, Some("blue")),
        (r#"{}"#, 2, Some("blue")),
        (r#"{"notes":null}"#, 2, None),
    ]
    {
        let update: QueueItemUpdate = serde_json::from_str(json).unwrap();
        let item = print_queue_db::update_queue_item(&db, &alice, id, update).await.unwrap();
        assert_eq!((item.quantity, item.notes.as_deref()), (quantity, notes), "{json}");

        let stored = print_queue_db::get_queue(&db, &alice, false).await.unwrap();
        assert_eq!((stored[0].quantity, stored[0].notes.as_deref()), (quantity, notes), "{json}");
    }

    let new: NewQueueItem = serde_json::from_str(r#"{"model_id":4}"#).unwrap();
    assert_eq!((new.model_id, new.quantity, new.notes), (4, 1, None));

    let update: QueueItemUpdate = serde_json::from_str(r#"{"status":"Printing"}"#).unwrap();
    assert!(update.status == Some(QueueStatus::Printing));

    for (place, json) in [(QueuePlace::Front, r#""Front""#), (QueuePlace::Back, r#""Back""#), (QueuePlace::Before(12), r#"{"Before":12}"#)]
    {
        assert_eq!(serde_json::to_string(&place).unwrap(), json);
        assert!(serde_json::from_str::<QueuePlace>(json).unwrap() == place);
    }
}

#[tokio::test]
async fn get_items_returns_only_own_existing_ones()
{
    let (_dir, db, alice, bob) = setup().await;
    let mine = queue(&db, &alice, add_model(&db, &alice, "cube").await, 2).await;
    let theirs = queue(&db, &bob, add_model(&db, &bob, "secret").await, 1).await;
    set_status(&db, &alice, mine[0], QueueStatus::Done).await;
    let before = snapshot(&db).await;

    let items = print_queue_db::get_queue_items(&db, &alice, &[mine[1], theirs[0], 999, mine[0], mine[1]]).await.unwrap();

    let mut found = ids(&items);
    found.sort();
    assert_eq!(found, mine);
    assert!(print_queue_db::get_queue_items(&db, &alice, &[]).await.unwrap().is_empty());
    assert_eq!(snapshot(&db).await, before);
}
