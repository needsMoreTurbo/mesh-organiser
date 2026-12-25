use std::collections::HashMap;

use db::{
    db_context::DbContext,
    group_db, label_db,
    model::{LabelMeta, Model, ModelFlags, ModelGroup, ResourceMeta, User},
    model_db, resource_db,
};
use rmcp::{
    Json, RoleServer, handler::server::wrapper::Parameters, service::RequestContext, tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{access::caller, dto::NamedRef, error::ToolError, server::MeshServer};

const MAX_MODELS_PER_UPDATE: usize = 100;
/// For each list of ids in one call
const MAX_IDS: usize = 100;
const MAX_MODEL_NAME: usize = 255;
const MAX_GROUP_NAME: usize = 255;
const MAX_LABEL_NAME: usize = 100;
const MAX_DESCRIPTION: usize = 10_000;
const MAX_LINK: usize = 2_000;
const DEFAULT_LABEL_COLOR: i64 = 0x3B82F6;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateModelsParams {
    /// The changes, at most one entry per model and 1 to 100 entries
    models: Vec<ModelUpdate>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ModelUpdate {
    /// Id of the model to change
    id: i64,
    /// New name, which can't be empty. Leave out to keep the current one
    name: Option<String>,
    /// New description, or "" to clear it. Leave out to keep the current one
    description: Option<String>,
    /// New http or https address of where the model comes from, or "" to clear it. Leave out to keep the current one
    link: Option<String>,
    /// Whether the model has been printed. Leave out to keep the current state
    printed: Option<bool>,
    /// Whether the model is a favorite. Leave out to keep the current state
    favorite: Option<bool>,
}

pub(super) struct CheckedUpdate {
    id: i64,
    name: Option<String>,
    /// Some(None) clears the link
    link: Option<Option<String>>,
    description: Option<String>,
    printed: Option<bool>,
    favorite: Option<bool>,
}

impl CheckedUpdate {
    /// Marks a model as printed and changes nothing else.
    pub(super) fn printed(id: i64) -> Self
    {
        CheckedUpdate { id, name: None, link: None, description: None, printed: Some(true), favorite: None }
    }

    pub(super) async fn apply(self, db: &DbContext, user: &User) -> Result<NamedRef, ToolError>
    {
        // edit_model overwrites every field, so fill in the current values. These are read as late as possible, because
        // the user may save something in the app while a call with many models runs
        let Some(model) = owned_models(db, user, &[self.id]).await?.pop() else {
            return Err(not_found("Model", &[self.id]));
        };

        let name = self.name.unwrap_or(model.name);
        let link = self.link.unwrap_or(model.link);
        let description = match self.description {
            Some(description) => Some(description).filter(|text| !text.is_empty()),
            None => model.description,
        };
        let mut flags = model.flags;

        if let Some(printed) = self.printed {
            flags.set(ModelFlags::Printed, printed);
        }

        if let Some(favorite) = self.favorite {
            flags.set(ModelFlags::Favorite, favorite);
        }

        model_db::edit_model(db, user, model.id, &name, link.as_deref(), description.as_deref(), flags, None).await?;
        Ok(NamedRef { id: model.id, name })
    }
}

#[derive(Serialize, JsonSchema)]
struct UpdatedModels {
    updated: Vec<NamedRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateLabelParams {
    /// Name of the new label. No other label may have it, ignoring case
    name: String,
    /// Color as "#RRGGBB". Blue when left out
    color: Option<String>,
    /// Id of an existing label to put the new one under, as a sub-label
    parent_label_id: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateLabelParams {
    /// Id of the label to change
    id: i64,
    /// New name. Leave out to keep the current one
    name: Option<String>,
    /// New color as "#RRGGBB". Leave out to keep the current one
    color: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct CreatedLabel {
    id: i64,
    name: String,
    /// "#RRGGBB"
    color: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<NamedRef>,
}

/// Leaves out parents, as a label can have any number of them and this doesn't change them
#[derive(Serialize, JsonSchema)]
struct UpdatedLabel {
    id: i64,
    name: String,
    /// "#RRGGBB"
    color: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LabelModelsParams {
    /// Ids of the models to change, at most 100
    model_ids: Vec<i64>,
    /// Ids of labels to put on all of these models, at most 100
    #[serde(default)]
    add_label_ids: Vec<i64>,
    /// Ids of labels to take off all of these models, at most 100
    #[serde(default)]
    remove_label_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct LabelledModels {
    models: Vec<LabelledModel>,
}

#[derive(Serialize, JsonSchema)]
struct LabelledModel {
    id: i64,
    name: String,
    /// All labels the model now has
    labels: Vec<NamedRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateGroupParams {
    /// Name of the new group
    name: String,
    /// Ids of the models to put in the group, 1 to 100
    model_ids: Vec<i64>,
    /// Id of a resource (project) to attach the group to. Leave out or 0 for none
    resource_id: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
struct CreatedGroup {
    id: i64,
    name: String,
    model_count: usize,
    resource: Option<NamedRef>,
    /// Groups that models were taken out of
    moved_from: Vec<SourceGroup>,
}

#[derive(Serialize, JsonSchema)]
struct SourceGroup {
    id: i64,
    name: String,
    models_moved: usize,
    /// No models are left in it, so it is gone from the library
    now_empty: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateGroupParams {
    /// Id of the group to change
    id: i64,
    /// New name. Leave out to keep the current one
    name: Option<String>,
    /// Id of the resource (project) to attach the group to, or 0 to detach it. Leave out to keep the current one
    resource_id: Option<i64>,
}

#[derive(Serialize, JsonSchema)]
struct EditedGroup {
    id: i64,
    name: String,
    resource: Option<NamedRef>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MoveModelsParams {
    /// Id of the existing group to move the models into
    group_id: i64,
    /// Ids of the models to move, 1 to 100
    model_ids: Vec<i64>,
}

#[derive(Serialize, JsonSchema)]
struct MovedModels {
    group: NamedRef,
    /// Number of models in the group now
    model_count: usize,
    /// Groups that models were taken out of
    moved_from: Vec<SourceGroup>,
}

/// The ids without duplicates, in the order they were given.
pub(super) fn unique(ids: &[i64]) -> Vec<i64>
{
    let mut unique = Vec::with_capacity(ids.len());

    for id in ids {
        if !unique.contains(id) {
            unique.push(*id);
        }
    }

    unique
}

pub(super) fn check_id_count(ids: &[i64], field: &str) -> Result<(), ToolError>
{
    if ids.len() > MAX_IDS {
        return Err(ToolError::new(format!("{field} takes at most {MAX_IDS} ids per call")));
    }

    Ok(())
}

pub(super) fn not_found(kind: &str, ids: &[i64]) -> ToolError
{
    let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
    let (plural, verb) = if ids.len() == 1 { ("", "was") } else { ("s", "were") };

    ToolError::new(format!("{kind}{plural} {list} {verb} not found; nothing was changed"))
}

/// The user's models in the order of `ids`, which must not have duplicates. Errors naming every id that isn't theirs.
pub(super) async fn owned_models(db: &DbContext, user: &User, ids: &[i64]) -> Result<Vec<Model>, ToolError>
{
    let mut found: HashMap<i64, Model> = model_db::get_models_via_ids(db, user, ids.to_vec())
        .await?
        .into_iter()
        .map(|model| (model.id, model))
        .collect();
    let missing: Vec<i64> = ids.iter().copied().filter(|id| !found.contains_key(id)).collect();

    if !missing.is_empty() {
        return Err(not_found("Model", &missing));
    }

    Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
}

/// Like `owned_models`, for labels.
pub(super) async fn owned_labels(db: &DbContext, user: &User, ids: &[i64]) -> Result<Vec<LabelMeta>, ToolError>
{
    let labels = label_db::get_labels(db, user, false).await?;
    let find = |id: &i64| labels.iter().find(|label| label.meta.id == *id).map(|label| label.meta.clone());
    let missing: Vec<i64> = ids.iter().copied().filter(|id| find(id).is_none()).collect();

    if !missing.is_empty() {
        return Err(not_found("Label", &missing));
    }

    Ok(ids.iter().filter_map(find).collect())
}

/// Like `owned_models`, for groups. A group without models counts as not existing, as in the app.
pub(super) async fn owned_groups(db: &DbContext, user: &User, ids: &[i64]) -> Result<Vec<ModelGroup>, ToolError>
{
    // search_groups lists a model without a group as if it were a group, with the negated model id
    if let Some(id) = ids.iter().find(|id| **id <= 0) {
        return Err(ToolError::new(match id.checked_neg().filter(|model| *model > 0) {
            Some(model) => format!(
                "{id} is not a group: it stands for the single model {model}. Use create_group with model_ids [{model}]"
            ),
            None => format!("{id} is not a group: group ids are positive"),
        }));
    }

    let mut groups = Vec::with_capacity(ids.len());
    let mut missing = Vec::new();

    for id in ids {
        match group_db::get_group_via_id(db, user, *id).await? {
            Some(group) => groups.push(group),
            None => missing.push(*id),
        }
    }

    if !missing.is_empty() {
        return Err(not_found("Group", &missing));
    }

    Ok(groups)
}

async fn owned_resource(db: &DbContext, user: &User, id: i64) -> Result<ResourceMeta, ToolError>
{
    resource_db::get_resource_meta_by_id(db, user, id)
        .await?
        .ok_or_else(|| not_found("Resource", &[id]))
}

/// For a write that failed after validation, when earlier writes of the same call went through.
pub(super) fn partly_applied(error: impl Into<ToolError>, applied: impl AsRef<str>) -> ToolError
{
    // Converting logs the detail
    let _: ToolError = error.into();

    ToolError::new(format!(
        "Something went wrong in Mesh Organiser partway through, and its log has the details. Already applied: {}",
        applied.as_ref()
    ))
}

fn id_list(ids: &[i64]) -> String
{
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
}

fn checked_name(name: &str, what: &str, max: usize) -> Result<String, ToolError>
{
    let name = name.trim();

    if name.is_empty() {
        return Err(ToolError::new(format!("A {what} name can't be empty")));
    }

    check_length(name, &format!("A {what} name"), max)?;
    Ok(name.to_string())
}

fn check_length(text: &str, what: &str, max: usize) -> Result<(), ToolError>
{
    if text.chars().count() > max {
        return Err(ToolError::new(format!("{what} can be at most {max} characters")));
    }

    Ok(())
}

/// The UI opens links, so only web addresses are accepted. None clears the link.
fn checked_link(link: &str) -> Result<Option<String>, ToolError>
{
    let link = link.trim();

    if link.is_empty() {
        return Ok(None);
    }

    check_length(link, "A link", MAX_LINK)?;

    let lower = link.to_ascii_lowercase();
    let rest = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));

    if rest.is_none_or(|rest| rest.is_empty() || rest.starts_with('/'))
        || link.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ToolError::new("A link must be a full http:// or https:// address, or \"\" to clear it"));
    }

    Ok(Some(link.to_string()))
}

fn parse_color(color: &str) -> Result<i64, ToolError>
{
    color
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .and_then(|hex| i64::from_str_radix(hex, 16).ok())
        .ok_or_else(|| ToolError::new("A color must be written as \"#RRGGBB\", for example \"#FF8800\""))
}

fn format_color(color: i64) -> String
{
    format!("#{:06X}", color & 0xFFFFFF)
}

/// Refuses a name that another label of the user already has, ignoring case.
async fn check_label_name_free(db: &DbContext, user: &User, name: &str, own_id: Option<i64>) -> Result<(), ToolError>
{
    let wanted = name.to_lowercase();
    let taken = label_db::get_labels(db, user, false)
        .await?
        .into_iter()
        .find(|label| Some(label.meta.id) != own_id && label.meta.name.to_lowercase() == wanted);

    match taken {
        Some(label) => Err(ToolError::new(format!(
            "A label named \"{}\" already exists, with id {}; nothing was changed", label.meta.name, label.meta.id
        ))),
        None => Ok(()),
    }
}

/// The groups that lose models when these are moved, leaving out the group they are moved to.
async fn source_groups(
    db: &DbContext,
    user: &User,
    models: &[Model],
    target: Option<i64>,
) -> Result<Vec<SourceGroup>, ToolError>
{
    let ids: Vec<i64> = models
        .iter()
        .filter_map(|model| model.group.as_ref().map(|group| group.id))
        .filter(|id| Some(*id) != target)
        .collect();
    let mut sources = Vec::new();

    for id in unique(&ids) {
        if let Some(group) = group_db::get_group_via_id(db, user, id).await? {
            let models_moved = ids.iter().filter(|other| **other == id).count();

            sources.push(SourceGroup {
                id,
                name: group.meta.name,
                models_moved,
                now_empty: models_moved == group.models.len(),
            });
        }
    }

    Ok(sources)
}

#[tool_router(router = edit_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Change the name, description, link, printed or favorite state of up to 100 models at once. Only the fields given are changed, and \"\" clears a description or link. If any entry is invalid, nothing is changed.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_models(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<UpdateModelsParams>,
    ) -> Result<Json<UpdatedModels>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let updates = params.models;

        if updates.is_empty() || updates.len() > MAX_MODELS_PER_UPDATE {
            return Err(ToolError::new(format!("Give between 1 and {MAX_MODELS_PER_UPDATE} models to change")));
        }

        let ids: Vec<i64> = updates.iter().map(|update| update.id).collect();

        if unique(&ids).len() != ids.len() {
            return Err(ToolError::new("A model is listed more than once. Put all its changes in one entry"));
        }

        let mut checked = Vec::with_capacity(updates.len());

        for update in updates {
            if update.name.is_none()
                && update.description.is_none()
                && update.link.is_none()
                && update.printed.is_none()
                && update.favorite.is_none()
            {
                return Err(ToolError::new(format!("There is nothing to change for model {}", update.id)));
            }

            let name = update.name.map(|name| checked_name(&name, "model", MAX_MODEL_NAME)).transpose()?;
            let link = update.link.map(|link| checked_link(&link)).transpose()?;

            if let Some(description) = &update.description {
                check_length(description, "A description", MAX_DESCRIPTION)?;
            }

            checked.push(CheckedUpdate {
                id: update.id,
                name,
                link,
                description: update.description,
                printed: update.printed,
                favorite: update.favorite,
            });
        }

        let _editing = self.shared.edit_lock.lock().await;
        owned_models(&db, user, &ids).await?;
        let mut updated: Vec<NamedRef> = Vec::with_capacity(checked.len());

        for update in checked {
            match update.apply(&db, user).await {
                Ok(model) => updated.push(model),
                Err(error) if updated.is_empty() => return Err(error),
                Err(error) => {
                    self.shared.host.library_changed(user.id);
                    let done: Vec<i64> = updated.iter().map(|model| model.id).collect();
                    return Err(partly_applied(error, format!("changes to models {}", id_list(&done))));
                }
            }
        }

        self.shared.host.library_changed(user.id);
        Ok(Json(UpdatedModels { updated }))
    }

    #[tool(
        description = "Create a label, optionally as a sub-label of another. Label names are unique ignoring case; use label_models to put the label on models.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_label(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<CreateLabelParams>,
    ) -> Result<Json<CreatedLabel>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let name = checked_name(&params.name, "label", MAX_LABEL_NAME)?;
        let color = params.color.as_deref().map(parse_color).transpose()?.unwrap_or(DEFAULT_LABEL_COLOR);

        let _editing = self.shared.edit_lock.lock().await;
        // A new label has no sub-labels, so putting it under another can't make a loop
        let parent = match params.parent_label_id {
            Some(id) => owned_labels(&db, user, &[id]).await?.pop(),
            None => None,
        };
        check_label_name_free(&db, user, &name, None).await?;

        let id = label_db::add_label(&db, user, &name, color, None).await?;

        if let Some(parent) = &parent
            && let Err(error) = label_db::add_childs_to_label(&db, user, parent.id, vec![id], None).await
        {
            self.shared.host.library_changed(user.id);
            return Err(partly_applied(error, format!("label {id} was created, maybe not under its parent")));
        }

        self.shared.host.library_changed(user.id);
        Ok(Json(CreatedLabel { id, name, color: format_color(color), parent: parent.as_ref().map(NamedRef::from) }))
    }

    #[tool(
        description = "Change the name or color of a label. The models that have it keep it.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_label(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<UpdateLabelParams>,
    ) -> Result<Json<UpdatedLabel>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;

        if params.name.is_none() && params.color.is_none() {
            return Err(ToolError::new("Give a new name or color"));
        }

        let name = params.name.map(|name| checked_name(&name, "label", MAX_LABEL_NAME)).transpose()?;
        let color = params.color.as_deref().map(parse_color).transpose()?;
        let _editing = self.shared.edit_lock.lock().await;
        let Some(label) = owned_labels(&db, user, &[params.id]).await?.pop() else {
            return Err(not_found("Label", &[params.id]));
        };

        if let Some(name) = &name {
            check_label_name_free(&db, user, name, Some(label.id)).await?;
        }

        let name = name.unwrap_or(label.name);
        let color = color.unwrap_or(label.color);
        label_db::edit_label(&db, user, label.id, &name, color, None).await?;

        self.shared.host.library_changed(user.id);
        Ok(Json(UpdatedLabel { id: label.id, name, color: format_color(color) }))
    }

    #[tool(
        description = "Add labels to and remove labels from one or more models. Every listed label is added to or removed from every listed model; find label ids with list_labels.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn label_models(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<LabelModelsParams>,
    ) -> Result<Json<LabelledModels>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        check_id_count(&params.model_ids, "model_ids")?;
        check_id_count(&params.add_label_ids, "add_label_ids")?;
        check_id_count(&params.remove_label_ids, "remove_label_ids")?;
        let model_ids = unique(&params.model_ids);
        let add = unique(&params.add_label_ids);
        let remove = unique(&params.remove_label_ids);

        if model_ids.is_empty() {
            return Err(ToolError::new("Give at least one model in model_ids"));
        }

        if add.is_empty() && remove.is_empty() {
            return Err(ToolError::new("Give at least one label in add_label_ids or remove_label_ids"));
        }

        if let Some(id) = add.iter().find(|id| remove.contains(id)) {
            return Err(ToolError::new(format!("Label {id} is in both add_label_ids and remove_label_ids")));
        }

        let _editing = self.shared.edit_lock.lock().await;
        let models = owned_models(&db, user, &model_ids).await?;
        owned_labels(&db, user, &[add.as_slice(), remove.as_slice()].concat()).await?;

        let has_label = |model: &Model, id: i64| model.labels.iter().any(|label| label.id == id);
        let mut applied = Vec::new();

        for label_id in add {
            // The database doesn't stop a label from being on a model twice
            let missing: Vec<i64> =
                models.iter().filter(|model| !has_label(model, label_id)).map(|model| model.id).collect();

            if missing.is_empty() {
                continue;
            }

            if let Err(error) = label_db::add_labels_on_models(&db, user, &[label_id], &missing, None).await {
                self.shared.host.library_changed(user.id);
                return Err(partly_applied(error, label_changes(&applied)));
            }

            applied.push(format!("added label {label_id}"));
        }

        let present: Vec<i64> =
            remove.into_iter().filter(|id| models.iter().any(|model| has_label(model, *id))).collect();

        if !present.is_empty()
            && let Err(error) = label_db::remove_labels_from_models(&db, user, &present, &model_ids, None).await
        {
            self.shared.host.library_changed(user.id);
            return Err(partly_applied(error, label_changes(&applied)));
        }

        self.shared.host.library_changed(user.id);

        let models = owned_models(&db, user, &model_ids).await?;
        Ok(Json(LabelledModels {
            models: models
                .into_iter()
                .map(|model| LabelledModel {
                    id: model.id,
                    labels: model.labels.iter().map(NamedRef::from).collect(),
                    name: model.name,
                })
                .collect(),
        }))
    }

    #[tool(
        description = "Create a group from one or more models. A model is in at most one group, so models already in a group are moved, and the result lists the groups that lost models. Groups without models are removed when the app restarts.",
        annotations(read_only_hint = false, destructive_hint = false, open_world_hint = false)
    )]
    async fn create_group(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<CreateGroupParams>,
    ) -> Result<Json<CreatedGroup>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let name = checked_name(&params.name, "group", MAX_GROUP_NAME)?;
        check_id_count(&params.model_ids, "model_ids")?;
        let model_ids = unique(&params.model_ids);

        if model_ids.is_empty() {
            return Err(ToolError::new("A group needs at least one model in model_ids"));
        }

        let _editing = self.shared.edit_lock.lock().await;
        let models = owned_models(&db, user, &model_ids).await?;
        let resource = match params.resource_id.filter(|id| *id != 0) {
            Some(id) => Some(owned_resource(&db, user, id).await?),
            None => None,
        };
        let moved_from = source_groups(&db, user, &models, None).await?;

        let id = group_db::add_empty_group(&db, user, &name, None).await?;

        if let Err(error) = group_db::set_group_id_on_models(&db, user, Some(id), model_ids.clone(), None).await {
            self.shared.host.library_changed(user.id);
            return Err(partly_applied(
                error,
                format!("group {id} was created, but the models may not have been moved into it"),
            ));
        }

        if let Some(resource) = &resource
            && let Err(error) = resource_db::set_resource_on_group(&db, user, Some(resource.id), id, None).await
        {
            self.shared.host.library_changed(user.id);
            return Err(partly_applied(
                error,
                format!("group {id} was created with the models, but maybe not attached to the resource"),
            ));
        }

        self.shared.host.library_changed(user.id);
        Ok(Json(CreatedGroup {
            id,
            name,
            model_count: model_ids.len(),
            resource: resource.as_ref().map(NamedRef::from),
            moved_from,
        }))
    }

    #[tool(
        description = "Rename a group, or attach it to or detach it from a resource (project). Use move_models_to_group to change which models are in it.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn update_group(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<UpdateGroupParams>,
    ) -> Result<Json<EditedGroup>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;

        if params.name.is_none() && params.resource_id.is_none() {
            return Err(ToolError::new("Give a new name or resource_id"));
        }

        let name = params.name.map(|name| checked_name(&name, "group", MAX_GROUP_NAME)).transpose()?;
        let _editing = self.shared.edit_lock.lock().await;
        let Some(group) = owned_groups(&db, user, &[params.id]).await?.pop() else {
            return Err(not_found("Group", &[params.id]));
        };
        // None keeps the resource, Some(None) detaches it
        let new_resource = match params.resource_id {
            Some(0) => Some(None),
            Some(id) => Some(Some(owned_resource(&db, user, id).await?)),
            None => None,
        };

        if let Some(name) = &name {
            group_db::edit_group(&db, user, params.id, name, None).await?;
        }

        if let Some(resource) = &new_resource {
            let resource_id = resource.as_ref().map(|resource| resource.id);

            if let Err(error) = resource_db::set_resource_on_group(&db, user, resource_id, params.id, None).await {
                if name.is_none() {
                    return Err(error.into());
                }

                self.shared.host.library_changed(user.id);
                return Err(partly_applied(error, "the new name"));
            }
        }

        self.shared.host.library_changed(user.id);
        let resource = new_resource.unwrap_or(group.resource);
        Ok(Json(EditedGroup {
            id: params.id,
            name: name.unwrap_or(group.meta.name),
            resource: resource.as_ref().map(NamedRef::from),
        }))
    }

    #[tool(
        description = "Move models into an existing group, taking them out of the group they were in. Single models can't be taken out of a group; ungroup dissolves the whole group, releasing all its models, and can't be undone. A group that loses all its models is removed, along with its name and project link.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = true, open_world_hint = false)
    )]
    async fn move_models_to_group(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(params): Parameters<MoveModelsParams>,
    ) -> Result<Json<MovedModels>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        check_id_count(&params.model_ids, "model_ids")?;
        let model_ids = unique(&params.model_ids);

        if model_ids.is_empty() {
            return Err(ToolError::new("Give at least one model in model_ids"));
        }

        let _editing = self.shared.edit_lock.lock().await;
        let Some(group) = owned_groups(&db, user, &[params.group_id]).await?.pop() else {
            return Err(not_found("Group", &[params.group_id]));
        };
        let models = owned_models(&db, user, &model_ids).await?;
        let moved_from = source_groups(&db, user, &models, Some(params.group_id)).await?;
        let moving: Vec<i64> = models
            .iter()
            .filter(|model| model.group.as_ref().is_none_or(|group| group.id != params.group_id))
            .map(|model| model.id)
            .collect();
        let model_count = group.models.len() + moving.len();

        if !moving.is_empty() {
            group_db::set_group_id_on_models(&db, user, Some(params.group_id), moving, None).await?;
        }

        self.shared.host.library_changed(user.id);
        Ok(Json(MovedModels { group: NamedRef::from(&group.meta), model_count, moved_from }))
    }
}

fn label_changes(applied: &[String]) -> String
{
    if applied.is_empty() {
        String::from("possibly part of the first change")
    } else {
        applied.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use db::DbError;
    use rmcp::model::IntoContents;

    use super::*;

    #[test]
    fn partial_failures_say_what_was_applied_without_details()
    {
        let error = partly_applied(DbError::Protocol("/secret/path".into()), "changes to models 1, 2");
        let text = format!("{:?}", error.into_contents());

        assert!(text.contains("Already applied: changes to models 1, 2"), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }
}
