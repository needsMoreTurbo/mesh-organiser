use std::fmt;

use itertools::{Itertools, join};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction, sqlite::SqliteRow};

use crate::{
    DbError,
    db_context::DbContext,
    model::{ModelFlags, NewQueueItem, QueueCounts, QueueItem, QueueItemUpdate, QueuePlace, QueueStatus, User},
    time_now,
};

const MAX_QUANTITY: i64 = 999;
const MAX_NOTES_LENGTH: usize = 1000;
const MAX_UNFINISHED_ITEMS: usize = 1000;
const MAX_LISTED_FINISHED_ITEMS: i64 = 50;

const ITEM_COLUMNS: &str = "queue_id, queue_model_id, queue_quantity, queue_notes, queue_status, queue_added, queue_finished";

#[derive(Debug)]
pub enum QueueError {
    /// The item or model doesn't exist, or belongs to another user
    NotFound,
    /// The text can be shown to users
    Invalid(String),
    Database(DbError),
}

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueueError::NotFound => write!(f, "Queue item or model not found"),
            QueueError::Invalid(text) => write!(f, "{}", text),
            QueueError::Database(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for QueueError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueueError::Database(e) => Some(e),
            _ => None,
        }
    }
}

impl From<DbError> for QueueError {
    fn from(value: DbError) -> Self {
        QueueError::Database(value)
    }
}

fn invalid<T>(text: impl Into<String>) -> Result<T, QueueError> {
    Err(QueueError::Invalid(text.into()))
}

fn check_quantity(quantity: i64) -> Result<(), QueueError> {
    if !(1..=MAX_QUANTITY).contains(&quantity) {
        return invalid(format!("Quantity must be between 1 and {}", MAX_QUANTITY));
    }

    Ok(())
}

/// Trims the notes. Empty notes become None.
fn clean_notes(notes: Option<&str>) -> Result<Option<String>, QueueError> {
    let notes = notes.unwrap_or_default().trim();

    if notes.chars().count() > MAX_NOTES_LENGTH {
        return invalid(format!("Notes can be at most {} characters long", MAX_NOTES_LENGTH));
    }

    Ok((!notes.is_empty()).then(|| notes.to_string()))
}

fn read_item(row: &SqliteRow) -> Result<QueueItem, DbError> {
    Ok(QueueItem {
        id: row.try_get("queue_id")?,
        model_id: row.try_get("queue_model_id")?,
        quantity: row.try_get("queue_quantity")?,
        notes: row.try_get("queue_notes")?,
        status: QueueStatus::from(row.try_get::<i64, _>("queue_status")?),
        added: row.try_get("queue_added")?,
        finished: row.try_get("queue_finished")?,
    })
}

/// Takes the write lock right away. A transaction that reads before it writes could otherwise
/// fail with "database is locked", or change an order that is no longer current.
async fn begin(db: &DbContext) -> Result<Transaction<'static, Sqlite>, DbError> {
    db.begin_with("BEGIN IMMEDIATE").await
}

async fn find_item(conn: &mut SqliteConnection, user: &User, id: i64) -> Result<QueueItem, QueueError> {
    let query = format!("SELECT {} FROM print_queue WHERE queue_id = ? AND queue_user_id = ?", ITEM_COLUMNS);

    let row = sqlx::query(&query)
        .bind(id)
        .bind(user.id)
        .fetch_optional(conn)
        .await?
        .ok_or(QueueError::NotFound)?;

    Ok(read_item(&row)?)
}

async fn get_waiting_ids(conn: &mut SqliteConnection, user: &User) -> Result<Vec<i64>, DbError> {
    sqlx::query_scalar("SELECT queue_id FROM print_queue WHERE queue_user_id = ? AND queue_status = ? ORDER BY queue_position, queue_id")
        .bind(user.id)
        .bind(QueueStatus::Waiting as i64)
        .fetch_all(conn)
        .await
}

/// Numbers the items 1, 2, 3 and so on, in the order given
async fn set_positions(conn: &mut SqliteConnection, user: &User, ids: &[i64]) -> Result<(), DbError> {
    // The plus keeps SQLite from using the user's index, so that it looks up each item by its id instead
    sqlx::query(
        "UPDATE print_queue SET queue_position = new_order.key + 1 FROM json_each(?) AS new_order
         WHERE queue_id = new_order.value AND +queue_user_id = ? AND queue_position <> new_order.key + 1",
    )
    .bind(format!("[{}]", join(ids, ",")))
    .bind(user.id)
    .execute(conn)
    .await?;

    Ok(())
}

async fn renumber_waiting(conn: &mut SqliteConnection, user: &User) -> Result<(), DbError> {
    let ids = get_waiting_ids(&mut *conn, user).await?;

    set_positions(conn, user, &ids).await
}

/// The index in `waiting` that `place` points to
async fn find_index(conn: &mut SqliteConnection, user: &User, waiting: &[i64], place: QueuePlace) -> Result<usize, QueueError> {
    let target = match place {
        QueuePlace::Front => return Ok(0),
        QueuePlace::Back => return Ok(waiting.len()),
        QueuePlace::Before(target) => target,
    };

    if let Some(index) = waiting.iter().position(|x| *x == target) {
        return Ok(index);
    }

    find_item(conn, user, target).await?;
    invalid("Items can only be placed in front of an item that is still waiting")
}

async fn check_unfinished_limit(conn: &mut SqliteConnection, user: &User, extra: usize) -> Result<(), QueueError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM print_queue WHERE queue_user_id = ? AND queue_status <> ?")
        .bind(user.id)
        .bind(QueueStatus::Done as i64)
        .fetch_one(conn)
        .await?;

    if count as usize + extra > MAX_UNFINISHED_ITEMS {
        return invalid(format!("The print queue can hold at most {} unfinished items", MAX_UNFINISHED_ITEMS));
    }

    Ok(())
}

/// Returns printing items, then waiting items, then the most recently finished items if asked for
pub async fn get_queue(db: &DbContext, user: &User, include_finished: bool) -> Result<Vec<QueueItem>, QueueError> {
    let finished_limit = if include_finished { MAX_LISTED_FINISHED_ITEMS } else { 0 };

    // One query, so that an item changing status in the meantime isn't listed twice or left out.
    // The position breaks ties between items finished in the same second
    let query = format!(
        "SELECT {} FROM print_queue
         WHERE queue_user_id = ?1 AND (queue_status <> ?2 OR queue_id IN (
             SELECT queue_id FROM print_queue WHERE queue_user_id = ?1 AND queue_status = ?2
             ORDER BY queue_finished DESC, queue_position DESC LIMIT ?4
         ))
         ORDER BY
             CASE queue_status WHEN ?3 THEN 0 WHEN ?2 THEN 2 ELSE 1 END,
             CASE WHEN queue_status = ?2 THEN queue_finished END DESC,
             CASE WHEN queue_status = ?2 THEN -queue_position ELSE queue_position END,
             queue_id",
        ITEM_COLUMNS
    );

    let rows = sqlx::query(&query)
        .bind(user.id)
        .bind(QueueStatus::Done as i64)
        .bind(QueueStatus::Printing as i64)
        .bind(finished_limit)
        .fetch_all(db)
        .await?;

    Ok(rows.iter().map(read_item).collect::<Result<_, _>>()?)
}

/// The user's items with these ids, in no particular order. Ids without such an item are left out
pub async fn get_queue_items(db: &DbContext, user: &User, ids: &[i64]) -> Result<Vec<QueueItem>, QueueError> {
    let query = format!(
        "SELECT {} FROM print_queue WHERE queue_user_id = ? AND queue_id IN (SELECT value FROM json_each(?))",
        ITEM_COLUMNS
    );

    let rows = sqlx::query(&query)
        .bind(user.id)
        .bind(format!("[{}]", join(ids, ",")))
        .fetch_all(db)
        .await?;

    Ok(rows.iter().map(read_item).collect::<Result<_, _>>()?)
}

pub async fn get_queue_counts(db: &DbContext, user: &User) -> Result<QueueCounts, QueueError> {
    let row = sqlx::query(
        "SELECT COUNT(CASE WHEN queue_status = ? THEN 1 END) AS waiting, COUNT(CASE WHEN queue_status = ? THEN 1 END) AS printing
         FROM print_queue WHERE queue_user_id = ?",
    )
    .bind(QueueStatus::Waiting as i64)
    .bind(QueueStatus::Printing as i64)
    .bind(user.id)
    .fetch_one(db)
    .await?;

    Ok(QueueCounts {
        waiting: row.try_get::<i64, _>("waiting")? as usize,
        printing: row.try_get::<i64, _>("printing")? as usize,
    })
}

/// Adds either all items or none. They stay in the order given, wherever they are placed.
pub async fn add_to_queue(db: &DbContext, user: &User, items: &[NewQueueItem], place: QueuePlace) -> Result<Vec<QueueItem>, QueueError> {
    if items.is_empty() {
        return invalid("Choose at least one model to add to the print queue");
    }

    let mut notes = Vec::with_capacity(items.len());

    for item in items {
        check_quantity(item.quantity)?;
        notes.push(clean_notes(item.notes.as_deref())?);
    }

    let mut tx = begin(db).await?;

    let model_ids = items.iter().map(|x| x.model_id).unique().collect::<Vec<_>>();
    let owned_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM models WHERE model_user_id = ? AND model_id IN (SELECT value FROM json_each(?))")
        .bind(user.id)
        .bind(format!("[{}]", join(&model_ids, ",")))
        .fetch_one(&mut *tx)
        .await?;

    if owned_count as usize != model_ids.len() {
        return Err(QueueError::NotFound);
    }

    check_unfinished_limit(&mut tx, user, items.len()).await?;

    let mut waiting = get_waiting_ids(&mut tx, user).await?;
    let index = find_index(&mut tx, user, &waiting, place).await?;
    let now = time_now();
    let mut added = Vec::with_capacity(items.len());

    for (item, notes) in items.iter().zip(notes) {
        let result = sqlx::query(
            "INSERT INTO print_queue (queue_user_id, queue_model_id, queue_position, queue_quantity, queue_notes, queue_status, queue_added) VALUES (?, ?, 0, ?, ?, ?, ?)",
        )
        .bind(user.id)
        .bind(item.model_id)
        .bind(item.quantity)
        .bind(&notes)
        .bind(QueueStatus::Waiting as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        added.push(QueueItem {
            id: result.last_insert_rowid(),
            model_id: item.model_id,
            quantity: item.quantity,
            notes,
            status: QueueStatus::Waiting,
            added: now.clone(),
            finished: None,
        });
    }

    waiting.splice(index..index, added.iter().map(|x| x.id));
    set_positions(&mut tx, user, &waiting).await?;
    tx.commit().await?;

    Ok(added)
}

/// Finishing an item also marks its model as printed. Moving it back doesn't remove that mark.
pub async fn update_queue_item(db: &DbContext, user: &User, id: i64, update: QueueItemUpdate) -> Result<QueueItem, QueueError> {
    if let Some(quantity) = update.quantity {
        check_quantity(quantity)?;
    }

    let notes = match &update.notes {
        Some(notes) => Some(clean_notes(notes.as_deref())?),
        None => None,
    };

    let mut tx = begin(db).await?;
    let mut item = find_item(&mut tx, user, id).await?;

    item.quantity = update.quantity.unwrap_or(item.quantity);
    item.notes = notes.unwrap_or(item.notes);

    sqlx::query("UPDATE print_queue SET queue_quantity = ?, queue_notes = ? WHERE queue_id = ? AND queue_user_id = ?")
        .bind(item.quantity)
        .bind(&item.notes)
        .bind(id)
        .bind(user.id)
        .execute(&mut *tx)
        .await?;

    if let Some(status) = update.status.filter(|x| *x != item.status) {
        change_status(&mut tx, user, &mut item, status).await?;
    }

    tx.commit().await?;

    Ok(item)
}

async fn change_status(conn: &mut SqliteConnection, user: &User, item: &mut QueueItem, status: QueueStatus) -> Result<(), QueueError> {
    if item.status == QueueStatus::Done {
        check_unfinished_limit(&mut *conn, user, 1).await?;
    }

    let now = time_now();
    item.status = status;
    item.finished = (status == QueueStatus::Done).then(|| now.clone());

    // The item goes after all others that already have the new status
    sqlx::query(
        "UPDATE print_queue SET queue_status = ?1, queue_finished = ?2, queue_position = (
             SELECT COALESCE(MAX(queue_position), 0) + 1 FROM print_queue WHERE queue_user_id = ?4 AND queue_status = ?1
         )
         WHERE queue_id = ?3 AND queue_user_id = ?4",
    )
    .bind(status as i64)
    .bind(&item.finished)
    .bind(item.id)
    .bind(user.id)
    .execute(&mut *conn)
    .await?;

    if status == QueueStatus::Done {
        // Unlike edit_model, this can't undo a change made to the model's other fields in the meantime
        sqlx::query("UPDATE models SET model_flags = model_flags | ?, model_last_modified = ? WHERE model_id = ? AND model_user_id = ?")
            .bind(ModelFlags::Printed.bits() as i64)
            .bind(&now)
            .bind(item.model_id)
            .bind(user.id)
            .execute(&mut *conn)
            .await?;
    }

    Ok(renumber_waiting(conn, user).await?)
}

pub async fn move_queue_item(db: &DbContext, user: &User, id: i64, place: QueuePlace) -> Result<(), QueueError> {
    let mut tx = begin(db).await?;

    if find_item(&mut tx, user, id).await?.status != QueueStatus::Waiting {
        return invalid("Only items that are still waiting can be moved");
    }

    if place == QueuePlace::Before(id) {
        return Ok(());
    }

    let mut waiting = get_waiting_ids(&mut tx, user).await?;
    waiting.retain(|x| *x != id);

    let index = find_index(&mut tx, user, &waiting, place).await?;
    waiting.insert(index, id);

    set_positions(&mut tx, user, &waiting).await?;
    tx.commit().await?;

    Ok(())
}

/// Removes either all items or none
pub async fn remove_from_queue(db: &DbContext, user: &User, ids: &[i64]) -> Result<(), QueueError> {
    if ids.is_empty() {
        return invalid("Choose at least one item to remove from the print queue");
    }

    let ids = ids.iter().unique().collect::<Vec<_>>();
    let mut tx = begin(db).await?;

    let result = sqlx::query("DELETE FROM print_queue WHERE queue_user_id = ? AND queue_id IN (SELECT value FROM json_each(?))")
        .bind(user.id)
        .bind(format!("[{}]", join(&ids, ",")))
        .execute(&mut *tx)
        .await?;

    // Returning without a commit rolls the removal back
    if result.rows_affected() as usize != ids.len() {
        return Err(QueueError::NotFound);
    }

    renumber_waiting(&mut tx, user).await?;
    tx.commit().await?;

    Ok(())
}

/// Returns how many items were removed, including those too old to be listed
pub async fn clear_finished(db: &DbContext, user: &User) -> Result<u64, QueueError> {
    let result = sqlx::query("DELETE FROM print_queue WHERE queue_user_id = ? AND queue_status = ?")
        .bind(user.id)
        .bind(QueueStatus::Done as i64)
        .execute(db)
        .await?;

    Ok(result.rows_affected())
}
