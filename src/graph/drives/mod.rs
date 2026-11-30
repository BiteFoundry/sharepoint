//! Full Microsoft Graph OneDrive & SharePoint API client:
//! - Personal OneDrive (`/me/drive`, `/me/drive/recent`, `/me/drive/sharedWithMe`)
//! - SharePoint Sites (`/sites?search=*`, `/me/followedSites`, `/sites/{siteId}/drives`)
//! - Folder listing with `@odata.nextLink` pagination + path-based addressing (`/drives/{driveId}/root:/{path}:`)
//! - Metadata, versions (`/versions`), sharing links (`/createLink`)
//! - Downloads (`/content` with redirect Authorization stripping + `@microsoft.graph.downloadUrl`)
//! - Simple upload (`< 4 MiB` `PUT .../content`) and resumable chunked upload session (`>= 4 MiB` `POST .../createUploadSession`)
//! - Folder creation (`mkdir`), rename/move (`PATCH`), delete (`DELETE`), drive search & cross-site search.

mod download;
mod items;
mod sites;
mod upload_chunked;
mod upload_simple;
mod wire;

#[cfg(test)]
mod tests;

use anyhow::{bail, Result};

use crate::models::{DriveItem, DriveItemVersion, VirtualListStatus};

/// Threshold above which Microsoft Graph requires a resumable upload session (`4 MiB`).
pub const SIMPLE_UPLOAD_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Default chunk size for resumable upload sessions (must be a multiple of 320 KiB: 10 * 320 KiB = 3.2 MiB).
pub const DEFAULT_UPLOAD_CHUNK_BYTES: usize = 10 * 320 * 1024;

/// Graph chunk alignment granularity (320 KiB).
pub(super) const UPLOAD_CHUNK_GRANULARITY: usize = 320 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictBehavior {
    Replace,
    Fail,
    Rename,
}

impl ConflictBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Fail => "fail",
            Self::Rename => "rename",
        }
    }

    pub fn parse_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "replace" => Ok(Self::Replace),
            "fail" => Ok(Self::Fail),
            "rename" => Ok(Self::Rename),
            other => {
                bail!("Invalid conflict behavior '{other}'; expected one of: replace, fail, rename")
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadOptions {
    pub conflict_behavior: Option<ConflictBehavior>,
    /// Expected remote `eTag` (`If-Match`) for conditional replacement.
    pub if_match: Option<String>,
    /// Optional expected remote `cTag` checked up front alongside/when `eTag` is absent.
    pub expected_c_tag: Option<String>,
    /// Exact target item ID in `drive_id` when conditionally replacing an existing item.
    pub target_item_id: Option<String>,
}

impl UploadOptions {
    pub fn is_conditional(&self) -> bool {
        self.if_match
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .expected_c_tag
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
}

pub fn explicit_if_match(raw: Option<&str>) -> Result<Option<String>> {
    match raw {
        None => Ok(None),
        Some(tag) => {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                bail!("If-Match requires a non-empty ETag");
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

#[derive(Debug, Clone)]
pub struct FolderChildrenPage {
    pub items: Vec<DriveItem>,
    /// True only when the listing reached the final page without truncation by `limit`
    /// or an unfollowed `@odata.nextLink`.
    pub complete: bool,
}

#[derive(Debug, Clone)]
pub struct VersionsPage {
    pub versions: Vec<DriveItemVersion>,
    /// None only when the caller asked for zero versions and nothing was requested.
    pub has_more: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum DriveDeltaChange {
    Root {
        id: String,
    },
    Upserted {
        item: Box<DriveItem>,
        has_explicit_parent_path: bool,
    },
    Deleted {
        id: String,
    },
}

#[derive(Debug, Clone)]
pub struct DriveDeltaPage {
    pub changes: Vec<DriveDeltaChange>,
    pub next_link: Option<String>,
    pub delta_link: Option<String>,
}

#[derive(Debug, Clone)]
pub enum DriveDeltaPageResponse {
    Page(DriveDeltaPage),
    ResyncRequired {
        location: Option<String>,
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketIoSubscription {
    pub id: String,
    pub notification_url: String,
    pub expiration_date_time: Option<String>,
}

#[derive(Debug, Clone)]
pub struct VirtualListFetch {
    pub items: Vec<DriveItem>,
    pub status: VirtualListStatus,
}

pub fn is_virtual_list_retired_or_unsupported(err: &anyhow::Error) -> Option<String> {
    let raw = format!("{err:#}");
    let lower = raw.to_ascii_lowercase();
    if lower.contains("410 gone")
        || lower.contains("404 not found")
        || lower.contains("501 not implemented")
        || lower.contains("notsupported")
        || lower.contains("deprecated")
        || lower.contains("retired")
        || lower.contains("resourcenotfound")
        || lower.contains("operationnotfound")
        || lower.contains("itemnotfound")
        || lower.contains("not supported")
    {
        let summary =
            if lower.contains("410") || lower.contains("deprecated") || lower.contains("retired") {
                "Microsoft Graph retired this endpoint (no longer returns data)".to_string()
            } else if lower.contains("404")
                || lower.contains("501")
                || lower.contains("notsupported")
                || lower.contains("not supported")
            {
                "Endpoint unavailable or unsupported for this account".to_string()
            } else {
                "Virtual list unavailable from Microsoft Graph".to_string()
            };
        return Some(summary);
    }
    None
}

pub fn is_delta_unsupported_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("404 not found")
        || lower.contains("501 not implemented")
        || lower.contains("notsupported")
}

/// `true` when Graph refused the request for lack of permission (`403 Forbidden` /
/// `accessDenied`).
///
/// A folder shared with the user (a `remoteItem` from Shared with Me, Recent or a shortcut)
/// lives in someone else's drive: the user may list that folder's `/children` but not the
/// drive root, so the drive-wide `/root/delta` answers 403 even though the folder itself
/// is readable.
pub fn is_access_denied_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("403 forbidden") || lower.contains("accessdenied")
}

pub fn is_socketio_unsupported_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("404 not found")
        || lower.contains("501 not implemented")
        || lower.contains("403 forbidden")
        || lower.contains("notsupported")
        || lower.contains("accessdenied")
}

pub fn is_precondition_failed_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("412")
        || lower.contains("precondition failed")
        || lower.contains("resourcemodified")
        || lower.contains("itemalreadyexists")
        || lower.contains("namealreadyexists")
}

/// Strips `/drive/root:` or `/drives/{id}/root:` prefixes from Graph `parentReference.path`.
pub fn normalize_graph_parent_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let after_root = if let Some((_, tail)) = trimmed.split_once("root:") {
        tail
    } else {
        trimmed
    };
    let decoded = urlencoding::decode(after_root)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| after_root.to_string());
    let clean = decoded.trim().trim_end_matches('/');
    if clean.is_empty() || clean == "/" {
        String::new()
    } else if clean.starts_with('/') {
        clean.to_string()
    } else {
        format!("/{clean}")
    }
}

/// Encodes each path segment for Graph path-based addressing (`/drives/{id}/root:/{encoded}:`).
pub fn encode_graph_path(path: &str) -> String {
    path.trim()
        .trim_matches('/')
        .split('/')
        .filter(|seg| !seg.trim().is_empty())
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}
