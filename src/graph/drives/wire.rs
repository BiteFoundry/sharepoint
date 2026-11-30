use std::collections::BTreeMap;

use serde::Deserialize;

use super::{normalize_graph_parent_path, DriveDeltaChange};
use crate::models::{DriveInfo, DriveItem, SharePointSite};

// ---------------------------------------------------------------------------
// Wire Deserialization Types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct GraphSite {
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(rename = "webUrl", default)]
    pub(super) web_url: Option<String>,
    #[serde(rename = "createdDateTime", default)]
    pub(super) created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    pub(super) last_modified_date_time: Option<String>,
}

impl GraphSite {
    pub(super) fn into_model(self, is_followed: bool) -> SharePointSite {
        let name = self.name.unwrap_or_default();
        let display_name = self
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| name.clone());
        SharePointSite {
            id: self.id,
            name,
            display_name,
            description: self.description.filter(|s| !s.trim().is_empty()),
            web_url: self.web_url,
            is_followed,
            created_at: self.created_date_time,
            last_modified_at: self.last_modified_date_time,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphIdentityUser {
    #[serde(rename = "displayName", default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) email: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphIdentitySet {
    #[serde(default)]
    pub(super) user: Option<GraphIdentityUser>,
}

impl GraphIdentitySet {
    pub(super) fn display_label(&self) -> Option<String> {
        let u = self.user.as_ref()?;
        u.display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                u.email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQuota {
    #[serde(default)]
    pub(super) total: Option<u64>,
    #[serde(default)]
    pub(super) used: Option<u64>,
    #[serde(default)]
    pub(super) remaining: Option<u64>,
    #[serde(default)]
    pub(super) state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphDrive {
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(rename = "driveType", default)]
    pub(super) drive_type: Option<String>,
    #[serde(rename = "webUrl", default)]
    pub(super) web_url: Option<String>,
    #[serde(default)]
    pub(super) owner: Option<GraphIdentitySet>,
    #[serde(default)]
    pub(super) quota: Option<GraphQuota>,
}

impl GraphDrive {
    pub(super) fn into_model(self, site_id: Option<&str>, site_name: Option<&str>) -> DriveInfo {
        DriveInfo {
            id: self.id,
            name: self.name.unwrap_or_else(|| "Documents".to_string()),
            drive_type: self
                .drive_type
                .unwrap_or_else(|| "documentLibrary".to_string()),
            site_id: site_id.map(str::to_string),
            site_name: site_name.map(str::to_string),
            web_url: self.web_url,
            owner_name: self.owner.and_then(|o| o.display_label()),
            quota_total: self.quota.as_ref().and_then(|q| q.total),
            quota_used: self.quota.as_ref().and_then(|q| q.used),
            quota_remaining: self.quota.as_ref().and_then(|q| q.remaining),
            quota_state: self.quota.and_then(|q| q.state),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphItemReference {
    #[serde(rename = "driveId", default)]
    pub(super) drive_id: Option<String>,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphFolderFacet {
    #[serde(rename = "childCount", default)]
    pub(super) child_count: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphFileHashes {
    #[serde(rename = "sha256Hash", default)]
    pub(super) sha256_hash: Option<String>,
    #[serde(rename = "quickXorHash", default)]
    pub(super) quick_xor_hash: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphFileFacet {
    #[serde(rename = "mimeType", default)]
    pub(super) mime_type: Option<String>,
    #[serde(default)]
    pub(super) hashes: Option<GraphFileHashes>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphListItemFacet {
    #[serde(default)]
    pub(super) fields: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphSharedFacet {
    #[serde(default)]
    pub(super) scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphRemoteItem {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(rename = "parentReference", default)]
    pub(super) parent_reference: Option<GraphItemReference>,
    #[serde(default)]
    pub(super) folder: Option<GraphFolderFacet>,
    #[serde(default)]
    pub(super) file: Option<GraphFileFacet>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) size: Option<u64>,
    #[serde(rename = "webUrl", default)]
    pub(super) web_url: Option<String>,
    #[serde(default)]
    pub(super) shared: Option<GraphSharedFacet>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphDeletedFacet {}

#[derive(Debug, Deserialize)]
pub(super) struct GraphDeltaPageWire {
    #[serde(default)]
    pub(super) value: Vec<GraphDriveItem>,
    #[serde(rename = "@odata.nextLink", default)]
    pub(super) next_link: Option<String>,
    #[serde(rename = "@odata.deltaLink", default)]
    pub(super) delta_link: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphSocketIoSubscriptionWire {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(rename = "notificationUrl")]
    pub(super) notification_url: String,
    #[serde(rename = "expirationDateTime", default)]
    pub(super) expiration_date_time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphDriveItem {
    pub(super) id: String,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) size: Option<u64>,
    #[serde(default)]
    pub(super) folder: Option<GraphFolderFacet>,
    #[serde(default)]
    pub(super) file: Option<GraphFileFacet>,
    #[serde(rename = "webUrl", default)]
    pub(super) web_url: Option<String>,
    #[serde(rename = "@microsoft.graph.downloadUrl", default)]
    pub(super) download_url: Option<String>,
    #[serde(rename = "eTag", default)]
    pub(super) e_tag: Option<String>,
    #[serde(rename = "cTag", default)]
    pub(super) c_tag: Option<String>,
    #[serde(rename = "createdDateTime", default)]
    pub(super) created_date_time: Option<String>,
    #[serde(rename = "lastModifiedDateTime", default)]
    pub(super) last_modified_date_time: Option<String>,
    #[serde(rename = "createdBy", default)]
    pub(super) created_by: Option<GraphIdentitySet>,
    #[serde(rename = "lastModifiedBy", default)]
    pub(super) last_modified_by: Option<GraphIdentitySet>,
    #[serde(rename = "parentReference", default)]
    pub(super) parent_reference: Option<GraphItemReference>,
    #[serde(default)]
    pub(super) shared: Option<GraphSharedFacet>,
    #[serde(rename = "remoteItem", default)]
    pub(super) remote_item: Option<GraphRemoteItem>,
    #[serde(rename = "listItem", default)]
    pub(super) list_item: Option<GraphListItemFacet>,
    #[serde(default)]
    pub(super) deleted: Option<GraphDeletedFacet>,
    #[serde(default)]
    pub(super) root: Option<serde_json::Value>,
}

pub(super) fn is_empty_json_value(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.trim().is_empty(),
        serde_json::Value::Array(arr) => arr.is_empty(),
        serde_json::Value::Object(obj) => obj.is_empty(),
        serde_json::Value::Bool(_) | serde_json::Value::Number(_) => false,
    }
}

pub(super) fn extract_list_item_fields(
    facet: Option<GraphListItemFacet>,
) -> BTreeMap<String, serde_json::Value> {
    let mut out = BTreeMap::new();
    let Some(fields) = facet.and_then(|li| li.fields) else {
        return out;
    };
    for (key, value) in fields {
        let trimmed = key.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("@odata.")
            || trimmed.contains("@odata.")
            || is_empty_json_value(&value)
        {
            continue;
        }
        out.insert(key, value);
    }
    out
}

impl GraphDriveItem {
    pub(super) fn into_delta_change(self, fallback_drive_id: &str) -> DriveDeltaChange {
        if self.deleted.is_some() {
            return DriveDeltaChange::Deleted { id: self.id };
        }
        if self.root.is_some() {
            return DriveDeltaChange::Root { id: self.id };
        }
        let has_explicit_parent_path = self
            .parent_reference
            .as_ref()
            .and_then(|p| p.path.as_deref())
            .is_some_and(|s| !s.trim().is_empty());
        let item = self.into_model(fallback_drive_id);
        DriveDeltaChange::Upserted {
            item: Box::new(item),
            has_explicit_parent_path,
        }
    }

    pub(super) fn into_model(self, fallback_drive_id: &str) -> DriveItem {
        let remote_drive_id = self
            .remote_item
            .as_ref()
            .and_then(|r| r.parent_reference.as_ref())
            .and_then(|p| p.drive_id.clone());
        let remote_item_id = self.remote_item.as_ref().and_then(|r| r.id.clone());

        let drive_id = self
            .parent_reference
            .as_ref()
            .and_then(|p| p.drive_id.clone())
            .or_else(|| remote_drive_id.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_drive_id.to_string());

        let parent_id = self
            .parent_reference
            .as_ref()
            .and_then(|p| p.id.clone())
            .filter(|s| !s.trim().is_empty());

        let parent_path = normalize_graph_parent_path(
            self.parent_reference
                .as_ref()
                .and_then(|p| p.path.as_deref())
                .unwrap_or(""),
        );

        let folder_facet = self
            .folder
            .as_ref()
            .or_else(|| self.remote_item.as_ref().and_then(|r| r.folder.as_ref()));
        let file_facet = self
            .file
            .as_ref()
            .or_else(|| self.remote_item.as_ref().and_then(|r| r.file.as_ref()));

        let is_folder = folder_facet.is_some();
        let child_count = folder_facet.and_then(|f| f.child_count);
        let mime_type = file_facet.and_then(|f| f.mime_type.clone());
        let sha256_hash = file_facet
            .and_then(|f| f.hashes.as_ref())
            .and_then(|h| h.sha256_hash.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let quick_xor_hash = file_facet
            .and_then(|f| f.hashes.as_ref())
            .and_then(|h| h.quick_xor_hash.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let description = self
            .description
            .as_deref()
            .or_else(|| {
                self.remote_item
                    .as_ref()
                    .and_then(|r| r.description.as_deref())
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let size = self
            .size
            .or_else(|| self.remote_item.as_ref().and_then(|r| r.size))
            .unwrap_or(0);
        let web_url = self
            .web_url
            .or_else(|| self.remote_item.as_ref().and_then(|r| r.web_url.clone()));
        let shared_scope = self.shared.and_then(|s| s.scope).or_else(|| {
            self.remote_item
                .and_then(|r| r.shared)
                .and_then(|s| s.scope)
        });
        let list_item_fields = extract_list_item_fields(self.list_item);

        DriveItem {
            id: self.id,
            drive_id,
            parent_id,
            parent_path,
            name: self.name.unwrap_or_else(|| "(unnamed)".to_string()),
            size,
            is_folder,
            child_count,
            mime_type,
            web_url,
            download_url: self.download_url,
            e_tag: self.e_tag,
            c_tag: self.c_tag,
            created_at: self.created_date_time,
            last_modified_at: self.last_modified_date_time,
            created_by: self.created_by.and_then(|i| i.display_label()),
            last_modified_by: self.last_modified_by.and_then(|i| i.display_label()),
            shared_scope,
            remote_drive_id,
            remote_item_id,
            description,
            sha256_hash,
            quick_xor_hash,
            list_item_fields,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphVersion {
    pub(super) id: String,
    #[serde(rename = "lastModifiedDateTime", default)]
    pub(super) last_modified_date_time: Option<String>,
    #[serde(rename = "lastModifiedBy", default)]
    pub(super) last_modified_by: Option<GraphIdentitySet>,
    #[serde(default)]
    pub(super) size: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphPermissionLink {
    #[serde(rename = "webUrl", default)]
    pub(super) web_url: Option<String>,
    #[serde(rename = "type", default)]
    pub(super) link_type: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphPermission {
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) link: Option<GraphPermissionLink>,
    #[serde(rename = "expirationDateTime", default)]
    pub(super) expiration_date_time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphUploadSession {
    #[serde(rename = "uploadUrl")]
    pub(super) upload_url: String,
    #[serde(rename = "expirationDateTime", default)]
    pub(super) expiration_date_time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphSearchResponse {
    #[serde(default)]
    pub(super) value: Vec<GraphSearchResultSet>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphSearchResultSet {
    #[serde(rename = "hitsContainers", default)]
    pub(super) hits_containers: Vec<GraphHitsContainer>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphHitsContainer {
    #[serde(default)]
    pub(super) hits: Vec<GraphSearchHit>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphSearchHit {
    #[serde(default)]
    pub(super) resource: Option<GraphDriveItem>,
}
