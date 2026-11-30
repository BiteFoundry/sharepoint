//! Request and response payload types for the local SharePoint HTTP JSON API.

use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthResponse {
    pub ok: bool,
    pub service: String,
    pub user_id: Option<String>,
    pub version: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct SitesQuery {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct DrivesQuery {
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListItemsQuery {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub refresh: bool,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ItemTargetQuery {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub offline: bool,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct LimitOfflineQuery {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offline: bool,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub remote: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CreateFolderBody {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct UploadBody {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub local_path: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub content_text: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub if_match: Option<String>,
    #[serde(default, alias = "conflict")]
    pub conflict_behavior: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchItemBody {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ShareItemBody {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default = "default_share_type", rename = "type")]
    pub link_type: String,
    #[serde(default = "default_share_scope")]
    pub scope: String,
    #[serde(default)]
    pub expires: Option<String>,
}

fn default_share_type() -> String {
    "view".to_string()
}

fn default_share_scope() -> String {
    "organization".to_string()
}

#[derive(Debug, Default, Deserialize)]
pub struct DownloadBody {
    #[serde(default)]
    pub drive: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, alias = "out_dir")]
    pub dir: Option<String>,
}
