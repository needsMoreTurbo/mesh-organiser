use std::time::Duration;

use db::{group_db, label_db, model::Model, model_db};
use rmcp::{
    Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use service::export_service;
use tokio::sync::{Mutex, MutexGuard};

use super::edit::{check_id_count, owned_groups, owned_labels, owned_models, partly_applied, unique};
use crate::{access::caller, dto::NamedRef, error::ToolError, server::MeshServer};

const MAX_MODELS_PER_DELETE: usize = 100;
const MAX_IMPORT_WAIT: Duration = Duration::from_secs(30);

/// Keeps imports from running while the guard is held.
async fn lock_imports(import_mutex: &Mutex<()>, limit: Duration) -> Result<MutexGuard<'_, ()>, ToolError>
{
    tokio::time::timeout(limit, import_mutex.lock()).await.map_err(|_| {
        ToolError::new("An import or thumbnail run is in progress; nothing was deleted. Try again later")
    })
}

/// Model ids can be reused after a delete, so this tells whether an id still stands for the same model.
fn identities(models: &[Model]) -> Vec<(i64, String)>
{
    models.iter().map(|model| (model.id, model.unique_global_id.clone())).collect()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteModelsParams {
    /// Ids of the models to delete for good, 1 to 100
    model_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct DeletedModels {
    deleted: Vec<NamedRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UngroupParams {
    /// Ids of the groups to dissolve, 1 to 100
    group_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct Ungrouped {
    ungrouped: Vec<DissolvedGroup>,
}

#[derive(Serialize, JsonSchema)]
struct DissolvedGroup {
    id: i64,
    name: String,
    /// Number of models that are no longer in a group
    model_count: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteLabelParams {
    /// Id of the label to delete
    label_id: i64,
}

#[tool_router(router = delete_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Permanently delete up to 100 models, including the files stored in the library; this can't be undone. Original files of models that were imported by path (linked) stay on disk. If any id is not found, nothing is deleted.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn delete_models(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<DeleteModelsParams>,
    ) -> Result<Json<DeletedModels>, ToolError>
    {
        let user = &caller(&context)?.user;
        let app_state = self.app_state();

        if params.model_ids.is_empty() || params.model_ids.len() > MAX_MODELS_PER_DELETE {
            return Err(ToolError::new(format!("Give between 1 and {MAX_MODELS_PER_DELETE} models to delete")));
        }

        let ids = unique(&params.model_ids);
        let requested = identities(&owned_models(&app_state.db, user, &ids).await?);

        // An import adds a file before the model that uses it, which the cleanup must not see in between
        let _lock = lock_imports(&app_state.import_mutex, MAX_IMPORT_WAIT).await?;
        let _editing = self.shared.edit_lock.lock().await;

        // Look again, as the library may have changed while waiting
        let models = owned_models(&app_state.db, user, &ids).await?;

        if let Some(((id, _), _)) = requested.iter().zip(identities(&models)).find(|(before, now)| *before != now) {
            return Err(ToolError::new(format!("Model {id} changed while waiting; nothing was deleted")));
        }

        let deleted: Vec<NamedRef> =
            models.into_iter().map(|model| NamedRef { id: model.id, name: model.name }).collect();

        model_db::delete_models(&app_state.db, user, &ids).await?;
        let cleanup = export_service::delete_dead_blobs(&app_state).await;
        self.shared.host.library_changed(user.id);

        if let Err(error) = cleanup {
            let names: Vec<String> = deleted.iter().map(|model| format!("{} ({})", model.id, model.name)).collect();
            return Err(partly_applied(
                error,
                format!("deleted models {}, but some of their files may remain", names.join(", ")),
            ));
        }

        Ok(Json(DeletedModels { deleted }))
    }

    #[tool(
        description = "Dissolve whole groups. All their models are kept and end up in no group, but each group's name and project link are lost; this can't be undone.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn ungroup(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<UngroupParams>,
    ) -> Result<Json<Ungrouped>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        check_id_count(&params.group_ids, "group_ids")?;
        let ids = unique(&params.group_ids);

        if ids.is_empty() {
            return Err(ToolError::new("Give at least one group in group_ids"));
        }

        let _editing = self.shared.edit_lock.lock().await;
        let groups = owned_groups(&db, user, &ids).await?;
        let mut ungrouped: Vec<DissolvedGroup> = Vec::with_capacity(groups.len());

        for group in groups {
            if let Err(error) = group_db::delete_group(&db, user, group.meta.id).await {
                if ungrouped.is_empty() {
                    return Err(error.into());
                }

                self.shared.host.library_changed(user.id);
                let done: Vec<String> = ungrouped.iter().map(|group| group.id.to_string()).collect();
                return Err(partly_applied(error, format!("dissolved groups {}", done.join(", "))));
            }

            ungrouped.push(DissolvedGroup {
                id: group.meta.id,
                name: group.meta.name,
                model_count: group.models.len(),
            });
        }

        self.shared.host.library_changed(user.id);
        Ok(Json(Ungrouped { ungrouped }))
    }

    #[tool(
        description = "Delete a label. It comes off every model, its sub-labels become top-level, and its keywords are deleted; this can't be undone.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn delete_label(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<DeleteLabelParams>,
    ) -> Result<Json<NamedRef>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let _editing = self.shared.edit_lock.lock().await;
        let Some(label) = owned_labels(&db, user, &[params.label_id]).await?.pop() else {
            return Err(ToolError::not_found(format!("Label {}", params.label_id)));
        };

        label_db::delete_label(&db, user, params.label_id).await?;
        self.shared.host.library_changed(user.id);
        Ok(Json(NamedRef::from(&label)))
    }
}

#[cfg(test)]
mod tests {
    use rmcp::model::IntoContents;

    use super::*;

    #[tokio::test]
    async fn waiting_for_an_import_gives_up()
    {
        let mutex = Mutex::new(());
        let import = mutex.lock().await;

        let Err(error) = lock_imports(&mutex, Duration::from_millis(10)).await else {
            panic!("got the lock while it was held");
        };
        assert!(format!("{:?}", error.into_contents()).contains("nothing was deleted"));

        drop(import);
        assert!(lock_imports(&mutex, Duration::from_millis(10)).await.is_ok());
    }
}
