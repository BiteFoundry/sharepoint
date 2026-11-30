use anyhow::{anyhow, bail, Result};
use serde_json::json;

use super::{
    encode_graph_path,
    wire::{GraphDriveItem, GraphPermission, GraphSearchResponse, GraphVersion},
    FolderChildrenPage, VersionsPage,
};
use crate::{
    graph::{client::GraphListPage, GraphClient},
    models::{DriveItem, DriveItemVersion, ShareLinkResult},
};

impl GraphClient {
    // -----------------------------------------------------------------------
    // Folder Children & Item Metadata
    // -----------------------------------------------------------------------

    pub async fn list_children(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<DriveItem>> {
        Ok(self
            .list_children_detailed(drive_id, parent_item_id, limit)
            .await?
            .items)
    }

    pub async fn list_children_detailed(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<FolderChildrenPage> {
        if limit == Some(0) {
            return Ok(FolderChildrenPage {
                items: Vec::new(),
                complete: false,
            });
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let top = match limit {
            Some(cap) => cap.saturating_add(1).clamp(1, 200),
            None => 200,
        };
        let initial = match parent_item_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "root")
        {
            Some(pid) => {
                let enc_item = urlencoding::encode(pid);
                format!("/drives/{enc_drive}/items/{enc_item}/children?$top={top}")
            }
            None => format!("/drives/{enc_drive}/root/children?$top={top}"),
        };
        self.collect_children_pages(drive_id, initial, limit).await
    }

    pub async fn list_children_by_path_detailed(
        &self,
        drive_id: &str,
        path: &str,
        limit: Option<usize>,
    ) -> Result<FolderChildrenPage> {
        if limit == Some(0) {
            return Ok(FolderChildrenPage {
                items: Vec::new(),
                complete: false,
            });
        }
        let encoded_path = encode_graph_path(path);
        if encoded_path.is_empty() {
            return self.list_children_detailed(drive_id, None, limit).await;
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let top = match limit {
            Some(cap) => cap.saturating_add(1).clamp(1, 200),
            None => 200,
        };
        let initial = format!("/drives/{enc_drive}/root:/{encoded_path}:/children?$top={top}");
        self.collect_children_pages(drive_id, initial, limit).await
    }

    async fn collect_children_pages(
        &self,
        drive_id: &str,
        initial_url: String,
        limit: Option<usize>,
    ) -> Result<FolderChildrenPage> {
        let mut out = Vec::new();
        let mut next: Option<String> = Some(initial_url);
        let mut truncated = false;

        while let Some(url) = next {
            let page: GraphListPage<GraphDriveItem> = self.get_json(&url).await?;
            let page_len = page.value.len();
            for (idx, item) in page.value.into_iter().enumerate() {
                if let Some(cap) = limit {
                    if out.len() >= cap {
                        truncated = true;
                        break;
                    }
                }
                out.push(item.into_model(drive_id));
                if let Some(cap) = limit {
                    if out.len() >= cap {
                        if idx + 1 < page_len || page.next_link.is_some() {
                            truncated = true;
                        }
                        return Ok(FolderChildrenPage {
                            items: out,
                            complete: !truncated,
                        });
                    }
                }
            }
            if truncated {
                break;
            }
            next = page.next_link;
        }

        Ok(FolderChildrenPage {
            items: out,
            complete: !truncated,
        })
    }

    async fn get_drive_item_with_list_fields(
        &self,
        drive_id: &str,
        base_endpoint: &str,
        cache_unsupported: bool,
    ) -> Result<GraphDriveItem> {
        if cache_unsupported && self.is_list_item_expand_unsupported(drive_id) {
            return self.get_json::<GraphDriveItem>(base_endpoint).await;
        }
        let expanded = format!("{base_endpoint}?$expand=listItem($expand=fields)");
        match self.get_json::<GraphDriveItem>(&expanded).await {
            Ok(raw) => Ok(raw),
            Err(err) if is_list_item_expand_unsupported(&err) => {
                if cache_unsupported {
                    self.mark_list_item_expand_unsupported(drive_id);
                }
                self.get_json::<GraphDriveItem>(base_endpoint).await
            }
            Err(err) => Err(err),
        }
    }

    pub async fn get_item(&self, drive_id: &str, item_id: &str) -> Result<DriveItem> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let endpoint = format!("/drives/{enc_drive}/items/{enc_item}");
        let raw = self
            .get_drive_item_with_list_fields(drive_id, &endpoint, true)
            .await?;
        Ok(raw.into_model(drive_id))
    }

    pub async fn get_item_by_path(&self, drive_id: &str, path: &str) -> Result<DriveItem> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let encoded_path = encode_graph_path(path);
        let (endpoint, is_root) = if encoded_path.is_empty() {
            (format!("/drives/{enc_drive}/root"), true)
        } else {
            (format!("/drives/{enc_drive}/root:/{encoded_path}:"), false)
        };
        let raw = self
            .get_drive_item_with_list_fields(drive_id, &endpoint, !is_root)
            .await?;
        Ok(raw.into_model(drive_id))
    }

    pub(super) async fn get_item_by_parent_and_name(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
    ) -> Result<DriveItem> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_name = urlencoding::encode(file_name.trim());
        let endpoint = match parent_item_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "root")
        {
            Some(pid) => {
                let enc_parent = urlencoding::encode(pid);
                format!("/drives/{enc_drive}/items/{enc_parent}:/{enc_name}:")
            }
            None => format!("/drives/{enc_drive}/root:/{enc_name}:"),
        };
        let raw: GraphDriveItem = self.get_json(&endpoint).await?;
        Ok(raw.into_model(drive_id))
    }

    pub async fn list_item_versions(
        &self,
        drive_id: &str,
        item_id: &str,
    ) -> Result<Vec<DriveItemVersion>> {
        self.list_item_versions_with_limit(drive_id, item_id, None)
            .await
    }

    pub async fn list_item_versions_with_limit(
        &self,
        drive_id: &str,
        item_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<DriveItemVersion>> {
        Ok(self
            .list_item_versions_page(drive_id, item_id, limit)
            .await?
            .versions)
    }

    pub async fn list_item_versions_page(
        &self,
        drive_id: &str,
        item_id: &str,
        limit: Option<usize>,
    ) -> Result<VersionsPage> {
        if limit == Some(0) {
            return Ok(VersionsPage {
                versions: Vec::new(),
                has_more: None,
            });
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let limit = limit.unwrap_or(usize::MAX);
        let mut out = Vec::new();
        let mut next: Option<String> =
            Some(format!("/drives/{enc_drive}/items/{enc_item}/versions"));
        while let Some(url) = next {
            let page: GraphListPage<GraphVersion> = self.get_json(&url).await?;
            let remaining = limit - out.len();
            let page_len = page.value.len();
            out.extend(
                page.value
                    .into_iter()
                    .take(remaining)
                    .map(|v| DriveItemVersion {
                        id: v.id,
                        last_modified_at: v.last_modified_date_time,
                        last_modified_by: v.last_modified_by.and_then(|u| u.display_label()),
                        size: v.size.unwrap_or(0),
                    }),
            );
            if out.len() >= limit {
                let has_more = page_len > remaining || page.next_link.is_some();
                return Ok(VersionsPage {
                    versions: out,
                    has_more: Some(has_more),
                });
            }
            next = page.next_link;
        }
        Ok(VersionsPage {
            versions: out,
            has_more: Some(false),
        })
    }

    pub async fn create_share_link(
        &self,
        drive_id: &str,
        item_id: &str,
        link_type: &str,
        scope: &str,
        expiration_iso: Option<&str>,
    ) -> Result<ShareLinkResult> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let mut body = json!({
            "type": link_type,
            "scope": scope,
        });
        if let Some(exp) = expiration_iso.map(str::trim).filter(|s| !s.is_empty()) {
            body["expirationDateTime"] = json!(exp);
        }
        let perm: GraphPermission = self
            .post_json(
                &format!("/drives/{enc_drive}/items/{enc_item}/createLink"),
                &body,
            )
            .await?;
        let link = perm
            .link
            .ok_or_else(|| anyhow!("Graph createLink response did not include a link URL"))?;
        let web_url = link
            .web_url
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("Graph createLink response returned an empty webUrl"))?;
        Ok(ShareLinkResult {
            id: perm.id.unwrap_or_default(),
            web_url,
            link_type: link.link_type.unwrap_or_else(|| link_type.to_string()),
            scope: link.scope.unwrap_or_else(|| scope.to_string()),
            expiration_date_time: perm.expiration_date_time,
        })
    }

    // -----------------------------------------------------------------------
    // Folder Creation, Rename/Move, Delete
    // -----------------------------------------------------------------------

    pub async fn create_folder(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        name: &str,
    ) -> Result<DriveItem> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            bail!("Folder name cannot be empty.");
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let endpoint = match parent_item_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "root")
        {
            Some(pid) => {
                let enc_parent = urlencoding::encode(pid);
                format!("/drives/{enc_drive}/items/{enc_parent}/children")
            }
            None => format!("/drives/{enc_drive}/root/children"),
        };
        let body = json!({
            "name": trimmed,
            "folder": {},
            "@microsoft.graph.conflictBehavior": "rename"
        });
        let raw: GraphDriveItem = self.post_json(&endpoint, &body).await?;
        Ok(raw.into_model(drive_id))
    }

    /// Fetches the drive's real root folder ID live from Graph and records it in the
    /// per-client cache for read-only callers (`get_drive_root_id_cached`). Mutating callers
    /// (such as move-to-root) use this live check so an unreachable `/root` aborts before PATCH.
    pub async fn get_drive_root_id(&self, drive_id: &str) -> Result<String> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let raw: GraphDriveItem = self.get_json(&format!("/drives/{enc_drive}/root")).await?;
        let id = raw.id.trim();
        if id.is_empty() {
            bail!("Graph /drives/{drive_id}/root response returned an empty root folder id.");
        }
        let owned = id.to_string();
        self.cache_drive_root_id(drive_id, owned.clone());
        Ok(owned)
    }

    /// Returns the drive's root folder ID from the per-client cache when already known,
    /// otherwise fetches `/drives/{id}/root` (without `$expand=listItem`) and caches it.
    pub async fn get_drive_root_id_cached(&self, drive_id: &str) -> Result<String> {
        if let Some(cached) = self.cached_drive_root_id(drive_id) {
            return Ok(cached);
        }
        self.get_drive_root_id(drive_id).await
    }

    pub async fn rename_or_move_item(
        &self,
        drive_id: &str,
        item_id: &str,
        new_name: Option<&str>,
        new_parent_id: Option<&str>,
    ) -> Result<DriveItem> {
        let mut patch = serde_json::Map::new();
        if let Some(name) = new_name.map(str::trim).filter(|s| !s.is_empty()) {
            patch.insert("name".to_string(), json!(name));
        }
        if let Some(pid) = new_parent_id.map(str::trim).filter(|s| !s.is_empty()) {
            let resolved_pid = if pid == "/" || pid.eq_ignore_ascii_case("root") {
                self.get_drive_root_id(drive_id).await?
            } else {
                pid.to_string()
            };
            patch.insert("parentReference".to_string(), json!({ "id": resolved_pid }));
        }
        if patch.is_empty() {
            bail!("Must specify at least a new name or a destination parent folder ID.");
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let endpoint = format!("/drives/{enc_drive}/items/{enc_item}");
        let body = serde_json::Value::Object(patch);
        let updated: Option<GraphDriveItem> = self.patch_json_optional(&endpoint, &body).await?;
        match updated {
            Some(raw) => Ok(raw.into_model(drive_id)),
            None => self.get_item(drive_id, item_id).await,
        }
    }

    pub async fn delete_item(&self, drive_id: &str, item_id: &str) -> Result<()> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        self.delete_req(&format!("/drives/{enc_drive}/items/{enc_item}"))
            .await
    }

    // -----------------------------------------------------------------------
    // Search (Per-Drive & Cross-Site)
    // -----------------------------------------------------------------------

    pub async fn search_drive(
        &self,
        drive_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DriveItem>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let enc_drive = urlencoding::encode(drive_id.trim());
        let escaped_q = trimmed.replace('\'', "''");
        let enc_q = urlencoding::encode(&escaped_q);
        let mut out = Vec::new();
        let mut next: Option<String> = Some(format!(
            "/drives/{enc_drive}/root/search(q='{enc_q}')?$top={}",
            limit.clamp(1, 200)
        ));
        while let Some(url) = next {
            let page: GraphListPage<GraphDriveItem> = self.get_json(&url).await?;
            for item in page.value {
                out.push(item.into_model(drive_id));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            next = page.next_link;
        }
        Ok(out)
    }

    /// Cross-site Microsoft Search API (`POST /search/query` for `driveItem`).
    pub async fn search_across_sites(&self, query: &str, limit: usize) -> Result<Vec<DriveItem>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let body = json!({
            "requests": [{
                "entityTypes": ["driveItem"],
                "query": { "queryString": trimmed },
                "from": 0,
                "size": limit.clamp(1, 100)
            }]
        });
        let resp: GraphSearchResponse = self.post_json("/search/query", &body).await?;
        let mut out = Vec::new();
        for set in resp.value {
            for container in set.hits_containers {
                for hit in container.hits {
                    if let Some(res) = hit.resource {
                        out.push(res.into_model("search"));
                        if out.len() >= limit {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

fn is_list_item_expand_unsupported(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("400 bad request")
        || lower.contains("501 not implemented")
        || lower.contains("notsupported")
        || lower.contains("not supported")
        || lower.contains("invalidrequest")
        || lower.contains("badrequest")
}
