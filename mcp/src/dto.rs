//! What tools return. These leave out file hashes, paths on disk and sync ids on purpose,
//! so never return the types of the db crate directly.

use db::model::{Label, LabelMeta, Model, ModelFlags, ModelGroup, ModelGroupMeta, ResourceFlags, ResourceMeta};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub(crate) struct NamedRef {
    pub id: i64,
    pub name: String,
}

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub(crate) struct ModelSummary {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub link: Option<String>,
    /// For example "stl" or "3mf"
    pub file_type: String,
    pub size_bytes: i64,
    pub printed: bool,
    pub favorite: bool,
    pub group: Option<NamedRef>,
    pub labels: Vec<NamedRef>,
    pub added: String,
    pub last_modified: String,
}

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub(crate) struct GroupSummary {
    pub id: i64,
    pub name: String,
    pub model_count: usize,
    /// Labels on any of the models in this group
    pub labels: Vec<NamedRef>,
    pub resource: Option<NamedRef>,
    pub created: String,
    pub last_modified: String,
}

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub(crate) struct LabelSummary {
    pub id: i64,
    pub name: String,
    /// "#RRGGBB"
    pub color: String,
    /// Counts label assignments including those of sub-labels, so it may exceed the number of models
    pub model_count: i64,
    /// Whether this is a sub-label of another label
    pub has_parent: bool,
    pub sub_labels: Vec<NamedRef>,
}

#[derive(Serialize, JsonSchema, Clone, Debug)]
pub(crate) struct ResourceSummary {
    pub id: i64,
    pub name: String,
    pub completed: bool,
    pub created: String,
    pub last_modified: String,
}

impl From<&LabelMeta> for NamedRef {
    fn from(label: &LabelMeta) -> Self
    {
        NamedRef { id: label.id, name: label.name.clone() }
    }
}

impl From<&ModelGroupMeta> for NamedRef {
    fn from(group: &ModelGroupMeta) -> Self
    {
        NamedRef { id: group.id, name: group.name.clone() }
    }
}

impl From<&ResourceMeta> for NamedRef {
    fn from(resource: &ResourceMeta) -> Self
    {
        NamedRef { id: resource.id, name: resource.name.clone() }
    }
}

impl From<&Model> for ModelSummary {
    fn from(model: &Model) -> Self
    {
        ModelSummary {
            id: model.id,
            name: model.name.clone(),
            description: model.description.clone(),
            link: model.link.clone(),
            // Some files are compressed for storage, which is of no interest to the user
            file_type: model.blob.filetype.trim_end_matches(".zip").to_string(),
            size_bytes: model.blob.size,
            printed: model.flags.contains(ModelFlags::Printed),
            favorite: model.flags.contains(ModelFlags::Favorite),
            group: model.group.as_ref().map(NamedRef::from),
            labels: model.labels.iter().map(NamedRef::from).collect(),
            added: model.added.clone(),
            last_modified: model.last_modified.clone(),
        }
    }
}

impl From<&ModelGroup> for GroupSummary {
    fn from(group: &ModelGroup) -> Self
    {
        GroupSummary {
            id: group.meta.id,
            name: group.meta.name.clone(),
            model_count: group.models.len(),
            labels: group.labels.iter().map(NamedRef::from).collect(),
            resource: group.resource.as_ref().map(NamedRef::from),
            created: group.meta.created.clone(),
            last_modified: group.meta.last_modified.clone(),
        }
    }
}

impl From<&Label> for LabelSummary {
    fn from(label: &Label) -> Self
    {
        LabelSummary {
            id: label.meta.id,
            name: label.meta.name.clone(),
            color: format!("#{:06X}", label.meta.color & 0xFFFFFF),
            model_count: label.model_count,
            has_parent: label.has_parent,
            sub_labels: label.children.iter().map(NamedRef::from).collect(),
        }
    }
}

impl From<&ResourceMeta> for ResourceSummary {
    fn from(resource: &ResourceMeta) -> Self
    {
        ResourceSummary {
            id: resource.id,
            name: resource.name.clone(),
            completed: resource.flags.contains(ResourceFlags::Completed),
            created: resource.created.clone(),
            last_modified: resource.last_modified.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use db::model::Blob;

    use super::*;

    #[test]
    fn summaries_leave_out_hashes_paths_and_sync_ids()
    {
        let secret = || String::from("SECRET");
        let resource = ResourceMeta {
            id: 4,
            name: "Project".into(),
            flags: ResourceFlags::Completed,
            created: "2026-01-01".into(),
            last_modified: "2026-01-02".into(),
            unique_global_id: secret(),
        };
        let group = ModelGroupMeta {
            id: 3,
            name: "Set".into(),
            created: "2026-01-01".into(),
            last_modified: "2026-01-02".into(),
            resource_id: Some(4),
            unique_global_id: secret(),
        };
        let label = LabelMeta {
            id: 2,
            name: "Toys".into(),
            color: 0x00FF7F,
            unique_global_id: secret(),
            last_modified: "2026-01-02".into(),
        };
        let model = Model {
            id: 1,
            name: "Boat".into(),
            blob: Blob {
                id: 99,
                sha256: secret(),
                filetype: "stl.zip".into(),
                size: 1234,
                added: "2026-01-01".into(),
                disk_path: Some(secret()),
            },
            link: None,
            description: None,
            added: "2026-01-01".into(),
            last_modified: "2026-01-02".into(),
            group: Some(group.clone()),
            labels: vec![label.clone()],
            flags: ModelFlags::Favorite,
            unique_global_id: secret(),
        };

        let model_summary = ModelSummary::from(&model);
        assert_eq!(model_summary.file_type, "stl");
        assert!(model_summary.favorite && !model_summary.printed);

        let group_summary = GroupSummary::from(&ModelGroup {
            models: vec![model],
            labels: vec![label.clone()],
            resource: Some(resource.clone()),
            ..ModelGroup::from_meta(group)
        });
        assert_eq!(group_summary.model_count, 1);

        let label_summary = LabelSummary::from(&Label {
            meta: label.clone(),
            children: vec![label.clone()],
            effective_labels: vec![label],
            has_parent: false,
            model_count: 5,
            group_count: 0,
            self_model_count: 0,
            self_group_count: 0,
        });
        assert_eq!(label_summary.color, "#00FF7F");

        let resource_summary = ResourceSummary::from(&resource);
        assert!(resource_summary.completed);

        for json in [
            serde_json::to_string(&model_summary),
            serde_json::to_string(&group_summary),
            serde_json::to_string(&label_summary),
            serde_json::to_string(&resource_summary),
        ] {
            let json = json.unwrap();
            assert!(!json.contains("SECRET"), "{json}");
        }
    }
}
