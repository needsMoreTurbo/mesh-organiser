use std::collections::HashMap;

use db::{
    db_context::DbContext,
    model::{NewQueueItem, QueueItem, QueueItemUpdate, QueuePlace, QueueStatus, User},
    model_db,
    print_queue_db::{self, QueueError},
};
use rmcp::{
    Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    edit::{check_id_count, not_found, owned_models, partly_applied, unique},
    read::page_bounds,
};
use crate::{access::caller, error::ToolError, server::MeshServer};

const MAX_ITEMS_PER_CALL: usize = 100;

#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Waiting,
    Printing,
    Done,
}

impl From<Status> for QueueStatus {
    fn from(status: Status) -> Self
    {
        match status {
            Status::Waiting => QueueStatus::Waiting,
            Status::Printing => QueueStatus::Printing,
            Status::Done => QueueStatus::Done,
        }
    }
}

impl From<QueueStatus> for Status {
    fn from(status: QueueStatus) -> Self
    {
        match status {
            QueueStatus::Waiting => Status::Waiting,
            QueueStatus::Printing => Status::Printing,
            QueueStatus::Done => Status::Done,
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum End {
    Front,
    Back,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveTo {
    /// To the front (printed next) or the back of the waiting items. Leave out when giving before_item_id
    place: Option<End>,
    /// Put the item right before this waiting item. Leave out when giving place
    before_item_id: Option<i64>,
}

impl MoveTo {
    fn place(&self) -> Result<QueuePlace, ToolError>
    {
        match (self.place, self.before_item_id) {
            (Some(End::Front), None) => Ok(QueuePlace::Front),
            (Some(End::Back), None) => Ok(QueuePlace::Back),
            (None, Some(id)) => Ok(QueuePlace::Before(id)),
            _ => Err(ToolError::new("move_to takes either place or before_item_id, exactly one of them")),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListQueueParams {
    /// Also list the 50 most recently finished items
    include_finished: Option<bool>,
    /// Starts at 1, which is the default
    page: Option<u32>,
    /// Defaults to 25. At most 100, larger values are lowered to that
    page_size: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueueModelsParams {
    /// What to add, in print order, 1 to 100 entries. A model may be listed more than once
    items: Vec<NewItem>,
    /// Put these before everything that is already waiting. They go to the back otherwise
    at_front: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NewItem {
    /// Id of the model to print
    model_id: i64,
    /// How many to print, 1 to 999. 1 when left out
    quantity: Option<i64>,
    /// For example color or material, at most 1000 characters
    notes: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateQueueItemParams {
    /// Id of the queue item (not of the model)
    item_id: i64,
    /// New quantity, 1 to 999. Leave out to keep the current one
    quantity: Option<i64>,
    /// New notes, or "" to clear them. Leave out to keep the current ones
    notes: Option<String>,
    /// "done" also marks the model as printed, which leaving "done" doesn't undo. A new status puts the item at the
    /// end of that status. Leave out to keep the current status
    status: Option<Status>,
    /// Change the place in the print order. Only for items that are waiting, or are set to waiting in this call
    move_to: Option<MoveTo>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemoveFromQueueParams {
    /// Ids of the queue items (not of models) to remove, 1 to 100
    item_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct QueueEntry {
    /// Id of this queue item, which the queue tools take
    item_id: i64,
    model_id: i64,
    model_name: String,
    quantity: i64,
    notes: Option<String>,
    status: Status,
    added: String,
    /// When it was set to done
    finished: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct QueueEntries {
    items: Vec<QueueEntry>,
}

#[derive(Serialize, JsonSchema)]
struct QueuePage {
    items: Vec<QueueEntry>,
    page: u32,
    page_size: u32,
    /// How many items there are on all pages
    total: usize,
    /// Whether the next page has more items
    has_more: bool,
}

impl QueueEntry {
    fn new(item: QueueItem, model_name: String) -> Self
    {
        QueueEntry {
            item_id: item.id,
            model_id: item.model_id,
            model_name,
            quantity: item.quantity,
            notes: item.notes,
            status: item.status.into(),
            added: item.added,
            finished: item.finished,
        }
    }
}

/// Adds the model names. An item whose model was deleted in the meantime is left out, as it is gone as well.
async fn entries(db: &DbContext, user: &User, items: Vec<QueueItem>) -> Result<Vec<QueueEntry>, ToolError>
{
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let ids: Vec<i64> = items.iter().map(|item| item.model_id).collect();
    let names: HashMap<i64, String> = model_db::get_models_via_ids(db, user, unique(&ids))
        .await?
        .into_iter()
        .map(|model| (model.id, model.name))
        .collect();

    Ok(items
        .into_iter()
        .filter_map(|item| names.get(&item.model_id).cloned().map(|name| QueueEntry::new(item, name)))
        .collect())
}

/// The user's items in the order of `ids`, which must not have duplicates. Errors naming every id that isn't theirs.
async fn owned_items(db: &DbContext, user: &User, ids: &[i64]) -> Result<Vec<QueueItem>, ToolError>
{
    let mut found: HashMap<i64, QueueItem> = print_queue_db::get_queue_items(db, user, ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let missing: Vec<i64> = ids.iter().copied().filter(|id| !found.contains_key(id)).collect();

    if !missing.is_empty() {
        return Err(not_found("Queue item", &missing));
    }

    Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
}

/// For an item that could not be moved after its other changes were saved.
fn move_failed(id: i64, error: QueueError) -> ToolError
{
    let applied = format!("changes to queue item {id}");

    match error {
        QueueError::Database(_) => partly_applied(error, applied),
        _ => ToolError::new(format!("The item was not moved: {error}. Already applied: {applied}")),
    }
}

/// The reply to a change that is already saved. A failure has to say so, or a retry would add items again.
fn after_change(
    reply: Result<Vec<QueueEntry>, ToolError>,
    applied: impl AsRef<str>,
) -> Result<Vec<QueueEntry>, ToolError>
{
    match reply {
        Ok(entries) if !entries.is_empty() => Ok(entries),
        Ok(_) => Err(partly_applied(ToolError::internal("Changed queue items can't be listed"), applied)),
        Err(error) => Err(partly_applied(error, applied)),
    }
}

#[tool_router(router = queue_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "List the print queue: the items being printed, then the waiting ones in the order they will be printed. \
Returns one page of at most 100; ask for the next page while has_more is true. item_id identifies an entry in the queue and is not the model_id.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_print_queue(
        &self,
        Parameters(params): Parameters<ListQueueParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<QueuePage>, ToolError>
    {
        let user = &caller(&context)?.user;
        let (page, page_size) = page_bounds(params.page, params.page_size)?;
        let db = self.app_state().db;
        let items = print_queue_db::get_queue(&db, user, params.include_finished.unwrap_or(false)).await?;

        let total = items.len();
        let offset = (page as usize - 1).saturating_mul(page_size as usize);
        let items: Vec<QueueItem> = items.into_iter().skip(offset).take(page_size as usize).collect();

        Ok(Json(QueuePage {
            has_more: offset.saturating_add(items.len()) < total,
            items: entries(&db, user, items).await?,
            page,
            page_size,
            total,
        }))
    }

    #[tool(
        description = "Add up to 100 models to the print queue. The order of the list is the print order. \
Returns the new items, whose item_id is not the model_id. If any entry is invalid, nothing is added.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn queue_models(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<QueueModelsParams>,
    ) -> Result<Json<QueueEntries>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;

        if params.items.is_empty() || params.items.len() > MAX_ITEMS_PER_CALL {
            return Err(ToolError::new(format!("Give between 1 and {MAX_ITEMS_PER_CALL} items to queue")));
        }

        let items: Vec<NewQueueItem> = params
            .items
            .into_iter()
            .map(|item| NewQueueItem {
                model_id: item.model_id,
                quantity: item.quantity.unwrap_or(1),
                notes: item.notes,
            })
            .collect();
        let model_ids: Vec<i64> = items.iter().map(|item| item.model_id).collect();
        let place = if params.at_front.unwrap_or(false) { QueuePlace::Front } else { QueuePlace::Back };

        let _editing = self.shared.edit_lock.lock().await;
        owned_models(&db, user, &unique(&model_ids)).await?;
        let added = print_queue_db::add_to_queue(&db, user, &items, place).await?;
        self.shared.host.library_changed(user.id);

        let ids: Vec<String> = added.iter().map(|item| item.id.to_string()).collect();
        let reply = entries(&db, user, added).await;

        Ok(Json(QueueEntries { items: after_change(reply, format!("added queue items {}", ids.join(", ")))? }))
    }

    #[tool(
        description = "Change one item of the print queue: quantity, notes, status or place in the print order. \
Status \"done\" also marks the model as printed, and leaving \"done\" keeps that mark. A new status puts the item \
at the end of that status, so back to waiting means the back of the list unless move_to is given. item_id is not the model_id.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_queue_item(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<UpdateQueueItemParams>,
    ) -> Result<Json<QueueEntry>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let id = params.item_id;
        let has_update = params.quantity.is_some() || params.notes.is_some() || params.status.is_some();
        let place = params.move_to.as_ref().map(MoveTo::place).transpose()?;

        if !has_update && place.is_none() {
            return Err(ToolError::new("Nothing to change: give quantity, notes, status or move_to"));
        }

        let before = match place {
            Some(QueuePlace::Before(before)) if before == id => {
                return Err(ToolError::new(format!("Item {id} can't be moved before itself")));
            }
            Some(QueuePlace::Before(before)) => Some(before),
            _ => None,
        };

        let _editing = self.shared.edit_lock.lock().await;
        let ids: Vec<i64> = [Some(id), before].into_iter().flatten().collect();
        let found = owned_items(&db, user, &ids).await?;

        if place.is_some() {
            let status = params.status.unwrap_or_else(|| found[0].status.into());

            if status != Status::Waiting {
                return Err(ToolError::new("Only items that are waiting can be moved; nothing was changed"));
            }

            if found.get(1).is_some_and(|before| before.status != QueueStatus::Waiting) {
                return Err(ToolError::new(
                    "An item can only be moved before one that is still waiting; nothing was changed",
                ));
            }
        }

        let mut item = found[0].clone();

        // The db checks quantity and notes before it changes anything
        if has_update {
            let update = QueueItemUpdate {
                quantity: params.quantity,
                notes: params.notes.map(Some),
                status: params.status.map(QueueStatus::from),
            };
            item = print_queue_db::update_queue_item(&db, user, id, update).await?;
        }

        if let Some(place) = place
            && let Err(error) = print_queue_db::move_queue_item(&db, user, id, place).await
        {
            if !has_update {
                return Err(error.into());
            }

            self.shared.host.library_changed(user.id);
            return Err(move_failed(id, error));
        }

        self.shared.host.library_changed(user.id);
        let reply = entries(&db, user, vec![item]).await;
        let mut reply = after_change(reply, format!("changes to queue item {id}"))?;

        Ok(Json(reply.remove(0)))
    }

    #[tool(
        description = "Take up to 100 items off the print queue. The models stay in the library. \
item_ids are not model ids.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn remove_from_queue(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<RemoveFromQueueParams>,
    ) -> Result<Json<QueueEntries>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        check_id_count(&params.item_ids, "item_ids")?;
        let ids = unique(&params.item_ids);

        if ids.is_empty() {
            return Err(ToolError::new("Give at least one item in item_ids"));
        }

        let _editing = self.shared.edit_lock.lock().await;
        let items = owned_items(&db, user, &ids).await?;
        let removed = entries(&db, user, items).await?;
        print_queue_db::remove_from_queue(&db, user, &ids).await?;
        self.shared.host.library_changed(user.id);

        Ok(Json(QueueEntries { items: removed }))
    }
}

#[cfg(test)]
mod tests {
    use db::DbError;
    use rmcp::model::IntoContents;

    use super::*;

    fn text(error: ToolError) -> String
    {
        format!("{:?}", error.into_contents())
    }

    #[test]
    fn failed_move_keeps_the_reason_and_says_what_was_applied()
    {
        for error in [QueueError::Invalid("No longer waiting".into()), QueueError::NotFound] {
            let reason = error.to_string();
            let message = text(move_failed(5, error));

            assert!(message.contains(&reason), "{message}");
            assert!(message.contains("Already applied: changes to queue item 5"), "{message}");
        }
    }

    #[test]
    fn database_error_during_move_stays_hidden()
    {
        let message = text(move_failed(5, QueueError::Database(DbError::Protocol("internal detail".into()))));

        assert!(!message.contains("internal detail"), "{message}");
        assert!(message.contains("Already applied: changes to queue item 5"), "{message}");
    }

    #[test]
    fn failed_reply_says_the_change_was_applied()
    {
        for reply in [Err(ToolError::internal("internal detail")), Ok(Vec::new())] {
            let Err(error) = after_change(reply, "added queue items 5") else {
                panic!("got a reply");
            };
            let message = text(error);

            assert!(!message.contains("internal detail"), "{message}");
            assert!(message.contains("Already applied: added queue items 5"), "{message}");
        }
    }
}
