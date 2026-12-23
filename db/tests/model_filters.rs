use db::{
    blob_db,
    db_context::{DbContext, setup_db},
    label_db,
    model::{ModelFlags, User},
    model_db::{self, ModelFilterOptions, ModelOrderBy},
    group_db, user_db,
};
use tempfile::TempDir;

/// A user with models that all have the same name, size and timestamps.
async fn setup(count: usize) -> (TempDir, DbContext, User, Vec<i64>)
{
    let dir = tempfile::tempdir().unwrap();
    let db = setup_db(&dir.path().join("db.sqlite"), &dir.path().join("backups")).await;
    let id = user_db::add_user(&db, "alice", "alice@example.com", "password").await.unwrap();
    let user = user_db::get_user_by_id(&db, id).await.unwrap().unwrap();
    let blob = blob_db::add_blob(&db, &"a".repeat(64), "stl", 1, None).await.unwrap();
    let mut models = Vec::new();

    for _ in 0..count {
        models.push(model_db::add_model(&db, &user, "same", blob, None, None).await.unwrap());
    }

    sqlx::query("UPDATE models SET model_added = '2026-01-01', model_last_modified = '2026-01-01'")
        .execute(&db)
        .await
        .unwrap();

    (dir, db, user, models)
}

async fn find(db: &DbContext, user: &User, options: ModelFilterOptions) -> Vec<i64>
{
    model_db::get_models(db, user, options).await.unwrap().items.into_iter().map(|model| model.id).collect()
}

fn filtered(flags: ModelFlags) -> ModelFilterOptions
{
    ModelFilterOptions { model_flags: Some(flags), page: 1, page_size: 100, ..Default::default() }
}

#[tokio::test]
async fn unlabelled_and_ungrouped_models_can_be_filtered()
{
    let (_dir, db, user, models) = setup(4).await;
    let label = label_db::add_label(&db, &user, "label", 0, None).await.unwrap();
    label_db::add_labels_on_models(&db, &user, &[label], &models[..2], None).await.unwrap();
    let group = group_db::add_empty_group(&db, &user, "group", None).await.unwrap();
    group_db::set_group_id_on_models(&db, &user, Some(group), vec![models[1], models[2]], None).await.unwrap();

    assert_eq!(find(&db, &user, filtered(ModelFlags::Unlabelled)).await, [models[2], models[3]]);
    assert_eq!(find(&db, &user, filtered(ModelFlags::Ungrouped)).await, [models[0], models[3]]);
    assert_eq!(find(&db, &user, filtered(ModelFlags::Unlabelled | ModelFlags::Ungrouped)).await, [models[3]]);

    // Together with the flags that are stored on models
    assert!(find(&db, &user, filtered(ModelFlags::Unlabelled | ModelFlags::Printed)).await.is_empty());
    model_db::edit_model(&db, &user, models[3], "same", None, None, ModelFlags::Printed, None).await.unwrap();
    assert_eq!(find(&db, &user, filtered(ModelFlags::Unlabelled | ModelFlags::Printed)).await, [models[3]]);
}

#[tokio::test]
async fn pages_of_equal_models_contain_every_model_once()
{
    let (_dir, db, user, models) = setup(7).await;
    let orders = || {
        use ModelOrderBy::*;
        [AddedAsc, AddedDesc, NameAsc, NameDesc, SizeAsc, SizeDesc, ModifiedAsc, ModifiedDesc]
    };

    for (index, _) in orders().iter().enumerate() {
        let mut seen = Vec::new();

        for page in 1..=4 {
            let options = ModelFilterOptions {
                order_by: orders().into_iter().nth(index),
                page,
                page_size: 2,
                ..Default::default()
            };
            seen.extend(find(&db, &user, options).await);
        }

        assert_eq!(seen, models, "order {index}");
    }
}
