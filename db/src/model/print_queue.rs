use serde::{Deserialize, Deserializer, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStatus {
    Waiting = 0,
    Printing = 1,
    Done = 2,
}

impl From<i64> for QueueStatus {
    fn from(value: i64) -> Self {
        match value {
            1 => QueueStatus::Printing,
            2 => QueueStatus::Done,
            _ => QueueStatus::Waiting,
        }
    }
}

#[derive(Serialize, Clone, Debug)]
pub struct QueueItem {
    pub id: i64,
    pub model_id: i64,
    pub quantity: i64,
    pub notes: Option<String>,
    pub status: QueueStatus,
    pub added: String,
    pub finished: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct NewQueueItem {
    pub model_id: i64,
    #[serde(default = "default_quantity")]
    pub quantity: i64,
    pub notes: Option<String>,
}

fn default_quantity() -> i64 {
    1
}

/// Fields that are None are left as they are. Notes are cleared with Some(None), which is null in JSON.
#[derive(Deserialize, Clone, Debug, Default)]
pub struct QueueItemUpdate {
    pub quantity: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_present")]
    pub notes: Option<Option<String>>,
    pub status: Option<QueueStatus>,
}

// Only called when the field is present, so null becomes Some(None)
fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuePlace {
    Front,
    Back,
    /// In front of the waiting item with this id
    Before(i64),
}

#[derive(Serialize, Clone, Copy, Debug)]
pub struct QueueCounts {
    pub waiting: usize,
    pub printing: usize,
}
