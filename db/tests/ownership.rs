use db::model::User;
use db::DbError;
use db::{blob_db, db_context::{self, DbContext}, group_db, label_db, model_db, user_db};
use sqlx::Row;
use tempfile::TempDir;

struct Owned
{
    user: User,
    model_ids: Vec<i64>,
    group_id: i64,
    label_id: i64,
}

struct Fixture
{
    db: DbContext,
    a: Owned,
    b: Owned,
    _dir: TempDir,
}

async fn create_owned(db: &DbContext, name: &str) -> Owned
{
    let user_id = user_db::add_user(db, name, &format!("{name}@example.com"), "password").await.unwrap();
    let user = user_db::get_user_by_id(db, user_id).await.unwrap().unwrap();
    let mut model_ids = Vec::new();

    for i in 0..2 {
        let blob_id = blob_db::add_blob(db, &format!("{name}{i}"), "stl", 1, None).await.unwrap();
        model_ids.push(model_db::add_model(db, &user, name, blob_id, None, None).await.unwrap());
    }

    let group_id = group_db::add_empty_group(db, &user, name, Some("2000-01-01T00:00:00Z")).await.unwrap();
    let label_id = label_db::add_label(db, &user, name, 0, Some("2000-01-01T00:00:00Z")).await.unwrap();

    Owned { user, model_ids, group_id, label_id }
}

async fn setup() -> Fixture
{
    let dir = tempfile::tempdir().unwrap();
    let db = db_context::setup_db(&dir.path().join("db.sqlite"), &dir.path().join("backups")).await;
    let a = create_owned(&db, "a").await;
    let b = create_owned(&db, "b").await;

    Fixture { db, a, b, _dir: dir }
}

async fn group_of(db: &DbContext, model_id: i64) -> Option<i64>
{
    sqlx::query("SELECT model_group_id FROM models WHERE model_id = ?")
        .bind(model_id)
        .fetch_one(db)
        .await
        .unwrap()
        .get(0)
}

async fn label_rows(db: &DbContext) -> Vec<(i64, i64)>
{
    sqlx::query_as("SELECT label_id, model_id FROM models_labels ORDER BY label_id, model_id")
        .fetch_all(db)
        .await
        .unwrap()
}

async fn timestamps(db: &DbContext) -> Vec<String>
{
    sqlx::query("SELECT group_last_modified FROM models_group UNION ALL SELECT label_last_modified FROM labels")
        .fetch_all(db)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn cannot_group_foreign_model()
{
    let f = setup().await;
    group_db::set_group_id_on_models(&f.db, &f.b.user, Some(f.b.group_id), vec![f.b.model_ids[0]], Some("2000-01-01T00:00:00Z")).await.unwrap();
    let before = timestamps(&f.db).await;
    let ids = vec![f.a.model_ids[0], f.b.model_ids[0]];

    assert!(matches!(group_db::set_group_id_on_models(&f.db, &f.a.user, Some(f.a.group_id), ids.clone(), None).await, Err(DbError::RowNotFound)));
    assert!(matches!(group_db::set_group_id_on_models(&f.db, &f.a.user, None, ids, None).await, Err(DbError::RowNotFound)));

    assert_eq!(group_of(&f.db, f.a.model_ids[0]).await, None);
    assert_eq!(group_of(&f.db, f.b.model_ids[0]).await, Some(f.b.group_id));
    assert_eq!(timestamps(&f.db).await, before);
}

#[tokio::test]
async fn cannot_use_foreign_group()
{
    let f = setup().await;
    let before = timestamps(&f.db).await;

    assert!(matches!(group_db::set_group_id_on_models(&f.db, &f.a.user, Some(f.b.group_id), vec![f.a.model_ids[0]], None).await, Err(DbError::RowNotFound)));

    assert_eq!(group_of(&f.db, f.a.model_ids[0]).await, None);
    assert_eq!(timestamps(&f.db).await, before);
}

#[tokio::test]
async fn cannot_label_foreign_model()
{
    let f = setup().await;
    let before = timestamps(&f.db).await;
    let ids = [f.a.model_ids[0], f.b.model_ids[0]];

    assert!(matches!(label_db::add_labels_on_models(&f.db, &f.a.user, &[f.a.label_id], &ids, None).await, Err(DbError::RowNotFound)));

    assert_eq!(label_rows(&f.db).await, vec![]);
    assert_eq!(timestamps(&f.db).await, before);
}

#[tokio::test]
async fn cannot_use_foreign_label()
{
    let f = setup().await;
    let before = timestamps(&f.db).await;
    let labels = [f.a.label_id, f.b.label_id];

    assert!(matches!(label_db::add_labels_on_models(&f.db, &f.a.user, &labels, &[f.a.model_ids[0]], None).await, Err(DbError::RowNotFound)));

    assert_eq!(label_rows(&f.db).await, vec![]);
    assert_eq!(timestamps(&f.db).await, before);
}

#[tokio::test]
async fn set_labels_keeps_the_old_ones_when_refused()
{
    let f = setup().await;
    let model_id = f.a.model_ids[0];
    let other = label_db::add_label(&f.db, &f.a.user, "other", 0, None).await.unwrap();
    label_db::set_labels_on_model(&f.db, &f.a.user, model_id, &[f.a.label_id], None).await.unwrap();
    let rows = label_rows(&f.db).await;
    let before = timestamps(&f.db).await;

    for refused in [f.b.label_id, 9999] {
        assert!(matches!(label_db::set_labels_on_model(&f.db, &f.a.user, model_id, &[other, refused], None).await, Err(DbError::RowNotFound)));
    }

    assert!(matches!(label_db::set_labels_on_model(&f.db, &f.b.user, model_id, &[f.b.label_id], None).await, Err(DbError::RowNotFound)));
    assert_eq!(label_rows(&f.db).await, rows);
    assert_eq!(timestamps(&f.db).await, before);

    label_db::set_labels_on_model(&f.db, &f.a.user, model_id, &[other, other], None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![(other, model_id)]);
    label_db::set_labels_on_model(&f.db, &f.a.user, model_id, &[], None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![]);
}

#[tokio::test]
async fn cannot_unlabel_foreign_model()
{
    let f = setup().await;

    // The foreign model carries the caller's label, so only the model check can protect the row.
    for model_id in [f.a.model_ids[0], f.b.model_ids[0]] {
        sqlx::query("INSERT INTO models_labels (label_id, model_id) VALUES (?, ?)")
            .bind(f.a.label_id)
            .bind(model_id)
            .execute(&f.db)
            .await
            .unwrap();
    }

    let rows = label_rows(&f.db).await;
    let before = timestamps(&f.db).await;
    let ids = [f.a.model_ids[0], f.b.model_ids[0]];

    assert!(matches!(label_db::remove_labels_from_models(&f.db, &f.a.user, &[f.a.label_id], &ids, None).await, Err(DbError::RowNotFound)));

    assert_eq!(label_rows(&f.db).await, rows);
    assert_eq!(timestamps(&f.db).await, before);
}

#[tokio::test]
async fn owner_can_group_and_label()
{
    let f = setup().await;
    let (first, second) = (f.a.model_ids[0], f.a.model_ids[1]);
    let ids = vec![first, second, first];

    model_db::ensure_models_owned(&f.db, &f.a.user, &ids).await.unwrap();
    model_db::ensure_models_owned(&f.db, &f.a.user, &[]).await.unwrap();

    group_db::set_group_id_on_models(&f.db, &f.a.user, Some(f.a.group_id), ids.clone(), None).await.unwrap();
    assert_eq!(group_of(&f.db, first).await, Some(f.a.group_id));
    assert_eq!(group_of(&f.db, second).await, Some(f.a.group_id));

    group_db::set_group_id_on_models(&f.db, &f.a.user, None, ids.clone(), None).await.unwrap();
    assert_eq!(group_of(&f.db, first).await, None);
    group_db::set_group_id_on_models(&f.db, &f.a.user, None, vec![], None).await.unwrap();

    label_db::add_labels_on_models(&f.db, &f.a.user, &[f.a.label_id], &ids, None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![(f.a.label_id, first), (f.a.label_id, second)]);

    label_db::add_labels_on_models(&f.db, &f.a.user, &[], &ids, None).await.unwrap();
    label_db::add_labels_on_models(&f.db, &f.a.user, &[f.a.label_id], &[], None).await.unwrap();
    label_db::remove_labels_from_models(&f.db, &f.a.user, &[f.a.label_id], &[], None).await.unwrap();
    label_db::remove_labels_from_models(&f.db, &f.a.user, &[f.a.label_id], &ids, None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![]);

    let labels = [f.a.label_id, f.a.label_id];
    label_db::add_labels_on_models(&f.db, &f.a.user, &labels, &ids, None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![(f.a.label_id, first), (f.a.label_id, second)]);
    label_db::remove_labels_from_models(&f.db, &f.a.user, &labels, &ids, None).await.unwrap();
    assert_eq!(label_rows(&f.db).await, vec![]);
}

async fn child_labels(db: &DbContext, parent: i64) -> Vec<i64>
{
    sqlx::query("SELECT child_label_id FROM labels_labels WHERE parent_label_id = ? ORDER BY child_label_id")
        .bind(parent)
        .fetch_all(db)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn refused_sub_labels_leave_the_current_ones()
{
    let f = setup().await;
    let parent = f.a.label_id;
    let first = label_db::add_label(&f.db, &f.a.user, "first", 0, None).await.unwrap();
    let second = label_db::add_label(&f.db, &f.a.user, "second", 0, None).await.unwrap();

    label_db::set_childs_on_label(&f.db, &f.a.user, parent, &[first], None).await.unwrap();

    assert!(label_db::set_childs_on_label(&f.db, &f.a.user, parent, &[second, f.b.label_id], None).await.is_err());
    assert!(label_db::set_childs_on_label(&f.db, &f.b.user, parent, &[], None).await.is_err());
    assert_eq!(child_labels(&f.db, parent).await, [first]);

    label_db::set_childs_on_label(&f.db, &f.a.user, parent, &[second, second], None).await.unwrap();
    assert_eq!(child_labels(&f.db, parent).await, [second]);

    label_db::set_childs_on_label(&f.db, &f.a.user, parent, &[], None).await.unwrap();
    assert!(child_labels(&f.db, parent).await.is_empty());
}
