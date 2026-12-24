use db::{
    model::{NewQueueItem, QueueCounts, QueueItem, QueueItemUpdate, QueuePlace},
    print_queue_db,
};
use tauri::State;

use crate::{error::ApplicationError, tauri_app_state::TauriAppState};

#[tauri::command]
pub async fn get_queue(
    include_finished: Option<bool>,
    state: State<'_, TauriAppState>,
) -> Result<Vec<QueueItem>, ApplicationError> {
    let items = print_queue_db::get_queue(
        &state.app_state.db,
        &state.get_current_user(),
        include_finished.unwrap_or(false),
    )
    .await?;

    Ok(items)
}

#[tauri::command]
pub async fn get_queue_counts(
    state: State<'_, TauriAppState>,
) -> Result<QueueCounts, ApplicationError> {
    let counts =
        print_queue_db::get_queue_counts(&state.app_state.db, &state.get_current_user()).await?;

    Ok(counts)
}

#[tauri::command]
pub async fn add_to_queue(
    items: Vec<NewQueueItem>,
    place: QueuePlace,
    state: State<'_, TauriAppState>,
) -> Result<Vec<QueueItem>, ApplicationError> {
    let added = print_queue_db::add_to_queue(
        &state.app_state.db,
        &state.get_current_user(),
        &items,
        place,
    )
    .await?;

    Ok(added)
}

#[tauri::command]
pub async fn update_queue_item(
    id: i64,
    update: QueueItemUpdate,
    state: State<'_, TauriAppState>,
) -> Result<QueueItem, ApplicationError> {
    let item = print_queue_db::update_queue_item(
        &state.app_state.db,
        &state.get_current_user(),
        id,
        update,
    )
    .await?;

    Ok(item)
}

#[tauri::command]
pub async fn move_queue_item(
    id: i64,
    place: QueuePlace,
    state: State<'_, TauriAppState>,
) -> Result<(), ApplicationError> {
    print_queue_db::move_queue_item(&state.app_state.db, &state.get_current_user(), id, place)
        .await?;

    Ok(())
}

#[tauri::command]
pub async fn remove_from_queue(
    ids: Vec<i64>,
    state: State<'_, TauriAppState>,
) -> Result<(), ApplicationError> {
    print_queue_db::remove_from_queue(&state.app_state.db, &state.get_current_user(), &ids)
        .await?;

    Ok(())
}

#[tauri::command]
pub async fn clear_finished_queue(
    state: State<'_, TauriAppState>,
) -> Result<u64, ApplicationError> {
    let removed =
        print_queue_db::clear_finished(&state.app_state.db, &state.get_current_user()).await?;

    Ok(removed)
}
