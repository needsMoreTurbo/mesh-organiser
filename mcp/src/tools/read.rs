use std::collections::HashMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use db::{
    group_db::{self, GroupFilterOptions},
    label_db,
    model::{FileType, Model, ModelFlags, User},
    model_db::{self, ModelFilterOptions},
    print_queue_db, resource_db,
};
use rmcp::{
    Json, RoleServer,
    handler::server::wrapper::Parameters,
    model::{CallToolResult, ContentBlock},
    service::RequestContext,
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Serialize;
use service::{AppState, export_service, threemf_service};

use super::{
    export::{SlicerName, detect_slicers},
    read_types::*,
};
use crate::{
    access::{access_name, caller},
    dto::{GroupSummary, LabelSummary, ModelSummary, NamedRef, ResourceSummary},
    error::ToolError,
    server::MeshServer,
};

const DEFAULT_PAGE_SIZE: u32 = 25;
const MAX_PAGE_SIZE: u32 = 100;
const MAX_THUMBNAILS: usize = 6;
const MAX_GROUP_MODELS: usize = 100;

#[derive(Serialize, JsonSchema)]
struct LibraryOverview {
    user_name: String,
    /// What this token may do: "read-only", "edit" (includes importing) or "delete" (everything)
    access: &'static str,
    model_count: usize,
    printed_model_count: usize,
    favorite_model_count: usize,
    group_count: usize,
    label_count: usize,
    resource_count: usize,
    /// Items in the print queue that are waiting
    queued_count: usize,
    /// Items in the print queue that are being printed
    printing_count: usize,
    /// Whether files on the user's computer can be imported by path
    can_import_local_files: bool,
    /// Whether files can be uploaded through a one-time link
    can_create_upload_links: bool,
    /// The slicer chosen in Settings, which open_in_slicer uses unless told otherwise. It may not be installed.
    /// Only given where slicers can be opened
    #[serde(skip_serializing_if = "Option::is_none")]
    default_slicer: Option<SlicerName>,
    /// Slicers that open_in_slicer can open. Only given where slicers can be opened
    #[serde(skip_serializing_if = "Option::is_none")]
    installed_slicers: Option<Vec<SlicerName>>,
}

/// Page number and size to use, from what the client asked for.
pub(super) fn page_bounds(page: Option<u32>, page_size: Option<u32>) -> Result<(u32, u32), ToolError>
{
    let page = page.unwrap_or(1);
    let page_size = page_size.unwrap_or(DEFAULT_PAGE_SIZE).min(MAX_PAGE_SIZE);

    if page == 0 {
        return Err(ToolError::new("page starts at 1"));
    }

    if page_size == 0 {
        return Err(ToolError::new("page_size must be at least 1"));
    }

    Ok((page, page_size))
}

/// search_groups gives models without a group a negative id, which no other tool takes.
fn negative_group_id(id: i64) -> ToolError
{
    ToolError::new(format!(
        "Negative ids are not group ids, they stand for models without a group. \
This one is model id {}, which get_model and the model_ids of create_group accept",
        id.unsigned_abs()
    ))
}

/// An empty list of ids doesn't filter anything.
fn non_empty<T>(list: Option<Vec<T>>) -> Option<Vec<T>>
{
    list.filter(|list| !list.is_empty())
}

/// The models with these ids, in the same order, with all of their labels. Ids the user doesn't have are skipped.
async fn models_in_order(app_state: &AppState, user: &User, ids: &[i64]) -> Result<Vec<Model>, ToolError>
{
    let models = model_db::get_models_via_ids(&app_state.db, user, ids.to_vec()).await?;
    let mut models: HashMap<i64, Model> = models.into_iter().map(|model| (model.id, model)).collect();

    Ok(ids.iter().filter_map(|id| models.remove(id)).collect())
}

async fn print_settings(model: &Model, app_state: &AppState) -> (Option<PrintSettings>, Option<String>)
{
    if !model.blob.to_file_type().is_3mf() {
        return (None, None);
    }

    match threemf_service::extract_metadata(model, app_state).await {
        Ok(metadata) => {
            let settings = PrintSettings {
                nozzle_diameter: metadata.nozzle_diameter,
                layer_height: metadata.layer_height,
                material_type: metadata.material_type,
                supports_enabled: metadata.supports_enabled,
            };
            (Some(settings), None)
        }
        // Many 3MF files have no slicer settings, so this is not worth failing the call over
        Err(error) => {
            eprintln!("No print settings for model {}: {:?}", model.id, error);
            (None, Some(String::from("No print settings could be read from this 3MF file")))
        }
    }
}

#[tool_router(router = read_tools, vis = "pub(crate)")]
impl MeshServer {
    #[tool(
        description = "Get the size of the library, whose library it is, and what this connection is allowed to do",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn library_overview(&self, context: RequestContext<RoleServer>) -> Result<Json<LibraryOverview>, ToolError>
    {
        let caller = caller(&context)?;
        let user = &caller.user;
        let app_state = self.app_state();
        let capabilities = self.shared.host.capabilities();
        let mut default_slicer = None;
        let mut installed_slicers = None;

        if capabilities.local_files {
            let configuration = app_state.get_configuration();
            default_slicer = configuration.slicer.map(SlicerName::from);
            // The rest of the overview is still worth having when this fails, which is logged
            installed_slicers = detect_slicers(configuration.custom_slicer_path).await.ok();
        }

        let db = app_state.db;
        let queue = print_queue_db::get_queue_counts(&db, user).await?;

        Ok(Json(LibraryOverview {
            user_name: user.username.clone(),
            access: access_name(caller.access),
            model_count: model_db::get_model_count(&db, user, None).await?,
            printed_model_count: model_db::get_model_count(&db, user, Some(ModelFlags::Printed)).await?,
            favorite_model_count: model_db::get_model_count(&db, user, Some(ModelFlags::Favorite)).await?,
            group_count: group_db::get_group_count(&db, user, false).await?,
            label_count: label_db::get_labels(&db, user, false).await?.len(),
            resource_count: resource_db::get_resources(&db, user).await?.len(),
            queued_count: queue.waiting,
            printing_count: queue.printing,
            can_import_local_files: capabilities.local_files,
            can_create_upload_links: capabilities.one_time_links,
            default_slicer,
            installed_slicers,
        }))
    }

    #[tool(
        description = "Search and list models, filtered by text, labels, groups, file type, printed, favorite, unlabelled or ungrouped. \
Returns one page of at most 100; ask for the next page while has_more is true. When labelling or grouping what unlabelled_only or \
ungrouped_only returns, results shift as models drop out, so keep requesting page 1 until it comes back empty.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_models(
        &self,
        Parameters(params): Parameters<SearchModelsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<SearchModelsResult>, ToolError>
    {
        let user = &caller(&context)?.user;
        let app_state = self.app_state();
        let (page, page_size) = page_bounds(params.page, params.page_size)?;

        let mut flags = ModelFlags::empty();
        flags.set(ModelFlags::Printed, params.printed_only.unwrap_or(false));
        flags.set(ModelFlags::Favorite, params.favorites_only.unwrap_or(false));
        flags.set(ModelFlags::Unlabelled, params.unlabelled_only.unwrap_or(false));
        flags.set(ModelFlags::Ungrouped, params.ungrouped_only.unwrap_or(false));

        let label_ids = non_empty(params.label_ids);
        let filtered_on_labels = label_ids.is_some();
        let order_by = params.order_by.unwrap_or(SortOrder::Newest);
        let text = params.text.filter(|text| !text.is_empty());
        let group_ids = non_empty(params.group_ids);
        if let Some(id) = group_ids.iter().flatten().find(|id| **id < 0) {
            return Err(negative_group_id(*id));
        }
        let file_types = non_empty(params.file_types)
            .map(|kinds| kinds.into_iter().map(FileType::from).collect::<Vec<_>>());

        let options = |page: u32, page_size: u32| ModelFilterOptions {
            model_ids: None,
            group_ids: group_ids.clone(),
            label_ids: label_ids.clone(),
            order_by: Some(order_by.into()),
            text_search: text.clone(),
            // Matches models that have all of these flags, so no flags matches every model
            model_flags: Some(flags),
            file_types: file_types.clone(),
            page,
            page_size,
        };

        let mut models = model_db::get_models(&app_state.db, user, options(page, page_size)).await?.items;

        // A full page may be the last one, so look for the first model after it
        let next = page.checked_mul(page_size).and_then(|seen| seen.checked_add(1));
        let has_more = match next {
            Some(next) if models.len() == page_size as usize => {
                !model_db::get_models(&app_state.db, user, options(next, 1)).await?.items.is_empty()
            }
            _ => false,
        };

        // Filtering on labels leaves out the other labels of each model
        if filtered_on_labels {
            let ids: Vec<i64> = models.iter().map(|model| model.id).collect();
            models = models_in_order(&app_state, user, &ids).await?;
        }

        Ok(Json(SearchModelsResult {
            models: models.iter().map(ModelSummary::from).collect(),
            page,
            page_size,
            has_more,
        }))
    }

    #[tool(
        description = "Get everything known about one model, including description, link, labels, group and, for 3MF files, the print settings",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_model(
        &self,
        Parameters(params): Parameters<GetModelParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<ModelDetails>, ToolError>
    {
        let user = &caller(&context)?.user;
        let app_state = self.app_state();

        let model = models_in_order(&app_state, user, &[params.model_id])
            .await?
            .pop()
            .ok_or_else(|| ToolError::not_found(format!("Model {}", params.model_id)))?;

        let (print_settings, note) = print_settings(&model, &app_state).await;

        Ok(Json(ModelDetails { model: ModelSummary::from(&model), print_settings, note }))
    }

    #[tool(
        description = "Look at the preview images of up to 6 models, to tell them apart or describe them by appearance. \
Each image follows a line with the model id and name.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn view_thumbnails(
        &self,
        Parameters(params): Parameters<ViewThumbnailsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ToolError>
    {
        let user = &caller(&context)?.user;
        let app_state = self.app_state();

        let mut ids = Vec::new();
        for id in params.model_ids {
            if !ids.contains(&id) {
                ids.push(id);
            }

            // Too many already, so the rest doesn't matter
            if ids.len() > MAX_THUMBNAILS {
                break;
            }
        }

        if ids.is_empty() || ids.len() > MAX_THUMBNAILS {
            return Err(ToolError::new(format!("model_ids must have 1 to {MAX_THUMBNAILS} different ids")));
        }

        let models = models_in_order(&app_state, user, &ids).await?;
        let missing: Vec<String> = ids
            .iter()
            .filter(|id| !models.iter().any(|model| model.id == **id))
            .map(|id| id.to_string())
            .collect();

        match missing.as_slice() {
            [] => {}
            [id] => return Err(ToolError::not_found(format!("Model {id}"))),
            _ => return Err(ToolError::new(format!("Models {} were not found", missing.join(", ")))),
        }

        let mut content = Vec::new();

        // Thumbnails are generated at 400x400, so they can be sent as they are
        for model in models {
            content.push(ContentBlock::text(format!("Model {}: {}", model.id, model.name)));
            let path = export_service::get_image_path_for_blob(&model.blob, &app_state);

            content.push(match tokio::fs::read(path).await {
                Ok(png) => ContentBlock::image(STANDARD.encode(png), "image/png"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ContentBlock::text("This model has no thumbnail")
                }
                Err(error) => return Err(ToolError::internal(error)),
            });
        }

        Ok(CallToolResult::success(content))
    }

    #[tool(
        description = "Search and list groups of models, filtered by text, labels or resource. Returns one page of at most 100 \
with the number of models in each; use get_group to see the models.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn search_groups(
        &self,
        Parameters(params): Parameters<SearchGroupsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<SearchGroupsResult>, ToolError>
    {
        let user = &caller(&context)?.user;
        let app_state = self.app_state();
        let (page, page_size) = page_bounds(params.page, params.page_size)?;
        let label_ids = non_empty(params.label_ids);
        let filtered_on_labels = label_ids.is_some();

        // The db reads all groups either way, and paging here gives the total as well
        let options = GroupFilterOptions {
            label_ids,
            order_by: Some(params.order_by.unwrap_or(GroupSortOrder::Newest).into()),
            text_search: params.text.filter(|text| !text.is_empty()),
            include_ungrouped_models: params.include_ungrouped.unwrap_or(false),
            page: 1,
            page_size: u32::MAX,
            ..Default::default()
        };

        let mut groups = group_db::get_groups(&app_state.db, user, options).await?.items;

        if let Some(resource_id) = params.resource_id {
            groups.retain(|group| group.resource.as_ref().is_some_and(|resource| resource.id == resource_id));
        }

        let total = groups.len();
        let offset = (page as usize - 1).saturating_mul(page_size as usize);
        let mut groups: Vec<_> = groups.into_iter().skip(offset).take(page_size as usize).collect();

        // Groups are complete after a label filter, but ungrouped models only have the labels that matched
        if filtered_on_labels {
            let ids: Vec<i64> = groups.iter().filter(|group| group.meta.id < 0).map(|group| -group.meta.id).collect();

            for model in models_in_order(&app_state, user, &ids).await? {
                if let Some(group) = groups.iter_mut().find(|group| group.meta.id == -model.id) {
                    group.labels = model.labels;
                }
            }
        }

        Ok(Json(SearchGroupsResult {
            groups: groups.iter().map(GroupSummary::from).collect(),
            page,
            page_size,
            total,
            has_more: offset.saturating_add(groups.len()) < total,
        }))
    }

    #[tool(
        description = "Get a group and up to 100 of its models. For larger groups, page through them with search_models and group_ids.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn get_group(
        &self,
        Parameters(params): Parameters<GetGroupParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<Json<GroupDetails>, ToolError>
    {
        let user = &caller(&context)?.user;
        let db = self.app_state().db;
        let id = params.group_id;

        if id < 0 {
            return Err(negative_group_id(id));
        }

        let group = group_db::get_group_via_id(&db, user, id)
            .await?
            .ok_or_else(|| ToolError::not_found(format!("Group {id}")))?;

        let summary = GroupSummary::from(&group);
        let group_ref = NamedRef::from(&group.meta);

        let models = group
            .models
            .iter()
            .take(MAX_GROUP_MODELS)
            // The db leaves out the group of models that are listed inside of one
            .map(|model| ModelSummary { group: Some(group_ref.clone()), ..ModelSummary::from(model) })
            .collect();

        let note = (group.models.len() > MAX_GROUP_MODELS).then(|| {
            format!("Only the first {MAX_GROUP_MODELS} models are listed. Use search_models with group_ids [{id}] to page through all of them")
        });

        Ok(Json(GroupDetails { group: summary, models, note }))
    }

    #[tool(
        description = "List all labels with their ids, sub-labels and number of models",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_labels(&self, context: RequestContext<RoleServer>) -> Result<Json<LabelList>, ToolError>
    {
        let user = &caller(&context)?.user;
        let labels = label_db::get_labels(&self.app_state().db, user, false).await?;

        Ok(Json(LabelList { labels: labels.iter().map(LabelSummary::from).collect() }))
    }

    #[tool(
        description = "List all resources (projects that groups can belong to). Use search_groups with resource_id to see the groups of one",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn list_resources(&self, context: RequestContext<RoleServer>) -> Result<Json<ResourceList>, ToolError>
    {
        let user = &caller(&context)?.user;
        let resources = resource_db::get_resources(&self.app_state().db, user).await?;

        Ok(Json(ResourceList { resources: resources.iter().map(ResourceSummary::from).collect() }))
    }
}
