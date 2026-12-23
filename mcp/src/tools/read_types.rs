//! Parameters and results of the tools in read.rs.

use db::{group_db::GroupOrderBy, model::FileType, model_db::ModelOrderBy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::dto::{GroupSummary, LabelSummary, ModelSummary, ResourceSummary};

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum SortOrder {
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
    Smallest,
    Largest,
    RecentlyModified,
    LeastRecentlyModified,
}

impl From<SortOrder> for ModelOrderBy {
    fn from(order: SortOrder) -> Self
    {
        match order {
            SortOrder::Newest => ModelOrderBy::AddedDesc,
            SortOrder::Oldest => ModelOrderBy::AddedAsc,
            SortOrder::NameAsc => ModelOrderBy::NameAsc,
            SortOrder::NameDesc => ModelOrderBy::NameDesc,
            SortOrder::Smallest => ModelOrderBy::SizeAsc,
            SortOrder::Largest => ModelOrderBy::SizeDesc,
            SortOrder::RecentlyModified => ModelOrderBy::ModifiedDesc,
            SortOrder::LeastRecentlyModified => ModelOrderBy::ModifiedAsc,
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(super) enum GroupSortOrder {
    Newest,
    Oldest,
    NameAsc,
    NameDesc,
    RecentlyModified,
    LeastRecentlyModified,
}

impl From<GroupSortOrder> for GroupOrderBy {
    fn from(order: GroupSortOrder) -> Self
    {
        match order {
            GroupSortOrder::Newest => GroupOrderBy::CreatedDesc,
            GroupSortOrder::Oldest => GroupOrderBy::CreatedAsc,
            GroupSortOrder::NameAsc => GroupOrderBy::NameAsc,
            GroupSortOrder::NameDesc => GroupOrderBy::NameDesc,
            GroupSortOrder::RecentlyModified => GroupOrderBy::ModifiedDesc,
            GroupSortOrder::LeastRecentlyModified => GroupOrderBy::ModifiedAsc,
        }
    }
}

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum FileKind {
    Stl,
    Obj,
    Step,
    #[serde(rename = "3mf")]
    Threemf,
    Gcode,
}

impl From<FileKind> for FileType {
    fn from(kind: FileKind) -> Self
    {
        match kind {
            FileKind::Stl => FileType::Stl,
            FileKind::Obj => FileType::Obj,
            FileKind::Step => FileType::Step,
            FileKind::Threemf => FileType::Threemf,
            FileKind::Gcode => FileType::Gcode,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchModelsParams {
    /// Only models with this text in their name, description or group name. % and _ act as wildcards
    pub text: Option<String>,
    /// Only models with at least one of these labels (ids from list_labels). Sub-labels are not included unless listed.
    /// An empty list filters nothing
    pub label_ids: Option<Vec<i64>>,
    /// Only models in one of these groups. An empty list filters nothing
    pub group_ids: Option<Vec<i64>>,
    /// Only models with one of these file types
    pub file_types: Option<Vec<FileKind>>,
    /// Set to true to only get models marked as printed. There is no filter for unprinted models
    pub printed_only: Option<bool>,
    /// Set to true to only get favorite models
    pub favorites_only: Option<bool>,
    /// Set to true to only get models that have no label
    pub unlabelled_only: Option<bool>,
    /// Set to true to only get models that are in no group
    pub ungrouped_only: Option<bool>,
    /// Defaults to newest (most recently added first)
    pub order_by: Option<SortOrder>,
    /// Starts at 1, which is the default
    pub page: Option<u32>,
    /// Defaults to 25. At most 100, larger values are lowered to that
    pub page_size: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct SearchModelsResult {
    pub models: Vec<ModelSummary>,
    pub page: u32,
    pub page_size: u32,
    /// Whether the next page has more models
    pub has_more: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetModelParams {
    /// Id of the model
    pub model_id: i64,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct PrintSettings {
    /// In millimeters
    pub nozzle_diameter: Option<f32>,
    /// In millimeters
    pub layer_height: Option<f32>,
    pub material_type: Option<String>,
    pub supports_enabled: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ModelDetails {
    #[serde(flatten)]
    pub model: ModelSummary,
    /// Slicer settings saved in the file. Only 3MF files have them
    pub print_settings: Option<PrintSettings>,
    /// Why something is missing
    pub note: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewThumbnailsParams {
    /// Ids of 1 to 6 models
    pub model_ids: Vec<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchGroupsParams {
    /// Only groups with this text in their name, or in the name or description of one of their models.
    /// % and _ act as wildcards
    pub text: Option<String>,
    /// Only groups with a model that has at least one of these labels. Sub-labels are not included unless listed.
    /// An empty list filters nothing
    pub label_ids: Option<Vec<i64>>,
    /// Only groups of this resource (project), with an id from list_resources
    pub resource_id: Option<i64>,
    /// Also return models that are in no group, each as an entry with a negative id. That is not a group id:
    /// the positive number is the model id, usable for example in the model_ids of create_group
    pub include_ungrouped: Option<bool>,
    /// Defaults to newest (most recently created first)
    pub order_by: Option<GroupSortOrder>,
    /// Starts at 1, which is the default
    pub page: Option<u32>,
    /// Defaults to 25. At most 100, larger values are lowered to that
    pub page_size: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct SearchGroupsResult {
    pub groups: Vec<GroupSummary>,
    pub page: u32,
    pub page_size: u32,
    /// Number of matches on all pages together
    pub total: usize,
    pub has_more: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct GetGroupParams {
    /// Id of the group
    pub group_id: i64,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct GroupDetails {
    #[serde(flatten)]
    pub group: GroupSummary,
    pub models: Vec<ModelSummary>,
    /// Set when not all models are listed
    pub note: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct LabelList {
    pub labels: Vec<LabelSummary>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct ResourceList {
    pub resources: Vec<ResourceSummary>,
}
