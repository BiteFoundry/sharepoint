//! Adaptive real-time synchronization engine for Microsoft SharePoint & OneDrive:
//! - Direct Socket.IO v4 WebSocket push (GET /drives/{id}/root/subscriptions/socketIo) for the active drive
//! - Per-drive driveItem: delta catch-up persisted atomically in SQLite sync_cursors
//! - Bootstrap gap closure (?token=latest -> folder load -> delta catch-up)
//! - HTTP 410 Gone & overflow resync with root reconciliation
//! - Automatic active-folder delta fallback when Socket.IO is unavailable or blocked by a proxy
//! - Quiet background site/library discovery lane (Lane 2)

mod delta;
mod discovery;
mod engine;
mod socketio;

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
#[cfg(test)]
pub(crate) use bitefoundry_runtime::sync::idle_multiplier;
pub(crate) use bitefoundry_runtime::sync::{
    ErrorBackoffState, PeriodicBackoffTracker, SyncSharedState,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::{
    graph::GraphClient,
    models::{DriveInfo, DriveItem, SharePointSite, SyncCursor, VirtualListKind},
    storage::Storage,
};

pub use delta::{bootstrap_drive_with_delta, sync_drive_delta_once};
pub use engine::spawn_sync_engine;

use delta::DeltaProgress;

pub(super) const DEEP_IDLE_THRESHOLD_SECS: u64 =
    bitefoundry_runtime::sync::DEFAULT_DEEP_IDLE_THRESHOLD_SECS;
pub(super) const AUTH_EXPIRY_PAUSE_SECS: u64 = 30;
/// Delta pages applied in one pull. A longer change feed is not abandoned: the pull
/// stores the next page's link as the cursor and the following pull continues there.
pub(super) const MAX_DELTA_PAGES: usize = 20;
/// Pulls one sync call may chain while the drive is still behind, so a long backlog is
/// worked off quickly without holding the engine on one drive.
pub(super) const MAX_DELTA_PASSES_PER_SYNC: usize = 3;
/// Pages a 410 resync collects in memory before it replaces the drive's cached rows.
pub(super) const MAX_RESYNC_PAGES: usize = 200;
/// Folders above the active one that a partial resync re-lists.
pub(super) const MAX_RESYNC_ANCESTORS: usize = 16;
/// Shown after a resync that could only re-list the folders on the way to the open one.
pub const PARTIAL_RESYNC_SUMMARY: &str =
    "Resynced the open folder; other folders refresh when opened";
pub(super) const NOTIFICATION_COALESCE_MS: u64 = 80;
pub(super) const SOCKET_SAFETY_DELTA_SECS: u64 = 120;
pub(super) const SOCKET_RECONNECT_BASE_SECS: u64 = 2;
pub(super) const SOCKET_RECONNECT_MAX_SECS: u64 = 60;
pub(super) const SOCKET_UNSUPPORTED_RETRY_SECS: u64 = 300;
/// Sites listed for the sidebar besides the followed ones. A bounded bootstrap: sites
/// beyond it are reached through search (`/`) or `sharepoint sites <name>`.
pub(super) const SIDEBAR_SITE_DISCOVERY_LIMIT: usize = 50;
/// Sites whose libraries are fetched up front. The rest load when their row is opened.
pub const SIDEBAR_DRIVE_PREFETCH_SITES: usize = 12;
/// Bounded concurrency for per-site drive discovery and 410 Tier-2 folder reconciliation.
pub(super) const SITE_DRIVE_FETCH_CONCURRENCY: usize = 4;
pub(super) const RESYNC_FOLDER_CONCURRENCY: usize = 4;

/// Sidebar site list: followed sites first, then discovered sites not already present.
/// The order matters: `sites_for_drive_prefetch` takes the head of this list.
pub(super) fn merge_sidebar_sites(
    followed: Vec<SharePointSite>,
    discovered: Vec<SharePointSite>,
) -> Vec<SharePointSite> {
    let mut sites = followed;
    for site in discovered {
        if !sites.iter().any(|existing| existing.id == site.id) {
            sites.push(site);
        }
    }
    sites
}

/// The sites whose libraries are prefetched: the head of the merged list, i.e. followed
/// sites before discovered ones.
pub(super) fn sites_for_drive_prefetch(sites: &[SharePointSite]) -> &[SharePointSite] {
    &sites[..sites.len().min(SIDEBAR_DRIVE_PREFETCH_SITES)]
}

/// Sites whose libraries should be refreshed: the first `SIDEBAR_DRIVE_PREFETCH_SITES`
/// plus `active_site_id` if the user is actively viewing a site beyond the initial cap.
pub(super) fn sites_for_drive_refresh<'a>(
    sites: &'a [SharePointSite],
    active_site_id: Option<&str>,
) -> Vec<&'a SharePointSite> {
    let mut selected: Vec<&'a SharePointSite> = sites_for_drive_prefetch(sites).iter().collect();
    if let Some(active_id) = active_site_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !selected.iter().any(|s| s.id == active_id) {
            if let Some(site) = sites.iter().find(|s| s.id == active_id) {
                selected.push(site);
            }
        }
    }
    selected
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncErrorKind {
    Forbidden403,
    Unauthorized401,
    Transient,
}

fn extract_error_detail_for_status(lower: &str) -> &str {
    if let Some(idx) = lower.find("graph api error (") {
        let rest = &lower[idx..];
        if let Some((_, tail)) = rest.split_once("): ") {
            return tail;
        }
        return rest;
    }
    lower
}

pub(crate) fn classify_sync_error(err: &anyhow::Error) -> SyncErrorKind {
    let lower = format!("{err:#}").to_ascii_lowercase();
    let detail = extract_error_detail_for_status(&lower);

    if detail.contains("403")
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("insufficient")
        || lower.contains("accessdenied")
    {
        return SyncErrorKind::Forbidden403;
    }

    if detail.contains("401") || lower.contains("unauthorized") || lower.contains("token expired") {
        return SyncErrorKind::Unauthorized401;
    }

    SyncErrorKind::Transient
}

/// Fallback active-folder idle multiplier: keeps an open visible TUI responsive on 10s fallback
/// and caps deep-idle backoff at 3x (30s) instead of stalling to 150s.
pub(super) fn fallback_idle_multiplier(idle_duration: Duration) -> u64 {
    if idle_duration.as_secs() >= DEEP_IDLE_THRESHOLD_SECS {
        3
    } else {
        1
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusViewKind {
    #[default]
    Folder,
    Recent,
    SharedWithMe,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusTarget {
    pub active_drive_id: Option<String>,
    pub active_parent_id: Option<String>,
    pub active_site_id: Option<String>,
    #[serde(default)]
    pub view_kind: FocusViewKind,
    /// Rows the client wants for the active folder; `None` means `FOLDER_PAGE_SIZE`.
    #[serde(default)]
    pub active_limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SyncCommand {
    Bootstrap,
    RefreshAll,
    SyncSites,
    SyncSiteDrives {
        site_id: String,
        site_name: Option<String>,
    },
    SyncFolder {
        drive_id: String,
        parent_id: Option<String>,
        reuse_startup_root: bool,
        /// Rows to load; `None` means `FOLDER_PAGE_SIZE`.
        #[serde(default)]
        limit: Option<usize>,
    },
    SyncRecent,
    SyncShared,
    FocusGained,
    NotifyUserActivity,
    Shutdown,
}

#[derive(Debug, Clone)]
pub(super) enum InternalTrigger {
    SocketConnected { drive_id: String },
    SocketNotification { drive_id: String },
}

#[derive(Clone)]
pub struct SyncController {
    pub(super) focus_tx: watch::Sender<FocusTarget>,
    pub(super) nudge_tx: mpsc::UnboundedSender<SyncCommand>,
    pub(super) shared: Arc<SyncSharedState>,
    pub(super) shutdown_tx: Option<watch::Sender<bool>>,
}

impl SyncController {
    pub fn from_channels(
        focus_tx: watch::Sender<FocusTarget>,
        nudge_tx: mpsc::UnboundedSender<SyncCommand>,
    ) -> Self {
        Self {
            focus_tx,
            nudge_tx,
            shared: Arc::new(SyncSharedState::new()),
            shutdown_tx: None,
        }
    }

    pub fn set_focus(&self, target: FocusTarget) {
        self.shared.record_activity(Instant::now());
        let _ = self.focus_tx.send(target);
    }

    pub fn notify_activity(&self) {
        self.shared.record_activity(Instant::now());
        let _ = self.nudge_tx.send(SyncCommand::NotifyUserActivity);
    }

    pub fn request(&self, cmd: SyncCommand) {
        if !matches!(cmd, SyncCommand::Shutdown) {
            self.shared.record_activity(Instant::now());
        } else if let Some(tx) = &self.shutdown_tx {
            let _ = tx.send(true);
        }
        let _ = self.nudge_tx.send(cmd);
    }
}

pub fn drive_cursor_scope_key(drive_id: &str) -> String {
    format!("drive:{drive_id}")
}

pub(super) fn encode_root_id(root_id: Option<&str>) -> Option<String> {
    root_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "root")
        .map(|s| format!("root_id:{s}"))
}

pub(super) fn decode_root_id(cursor: Option<&SyncCursor>) -> Option<String> {
    cursor
        .and_then(|c| c.history_next_link.as_deref())
        .and_then(|s| s.strip_prefix("root_id:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(super) fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Rows the TUI loads for one folder before the user asks for more.
pub const FOLDER_PAGE_SIZE: usize = 200;

/// Most rows the TUI will hold for one folder. Larger folders are a job for `ls --limit`.
pub const MAX_FOLDER_ITEMS: usize = 5000;

/// Row limit for a folder listing: the requested one within `1..=MAX_FOLDER_ITEMS`,
/// or `FOLDER_PAGE_SIZE` when the peer did not send one.
pub fn effective_folder_limit(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(FOLDER_PAGE_SIZE)
        .clamp(1, MAX_FOLDER_ITEMS)
}

#[derive(Debug, Default)]
pub struct DriveSyncRuntime {
    pub delta_unsupported_drives: HashSet<String>,
    pub virtual_unavailable: HashSet<VirtualListKind>,
    pub last_delta_at: HashMap<String, Instant>,
    /// Folders whose last Graph listing stopped at the row limit, as `(drive_id, parent_id)`.
    /// The cache holds only part of such a folder, so counting cached rows cannot show
    /// that the server has more.
    pub incomplete_folders: HashSet<(String, Option<String>)>,
}

fn folder_key(drive_id: &str, parent_id: Option<&str>) -> (String, Option<String>) {
    let parent = parent_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "root")
        .map(str::to_string);
    (drive_id.to_string(), parent)
}

impl DriveSyncRuntime {
    /// Records where a delta pull left the drive. A drive that is still behind loses its
    /// timestamp, so the next tick continues at once instead of waiting out the interval.
    fn note_delta_progress(&mut self, drive_id: &str, progress: DeltaProgress) {
        match progress {
            DeltaProgress::CaughtUp => {
                self.last_delta_at
                    .insert(drive_id.to_string(), Instant::now());
            }
            DeltaProgress::MorePending => {
                self.last_delta_at.remove(drive_id);
            }
        }
    }

    pub(super) fn note_folder_listing(
        &mut self,
        drive_id: &str,
        parent_id: Option<&str>,
        complete: bool,
    ) {
        let key = folder_key(drive_id, parent_id);
        if complete {
            self.incomplete_folders.remove(&key);
        } else {
            self.incomplete_folders.insert(key);
        }
    }

    pub(super) fn folder_is_incomplete(&self, drive_id: &str, parent_id: Option<&str>) -> bool {
        self.incomplete_folders
            .contains(&folder_key(drive_id, parent_id))
    }

    pub(super) fn snapshot_for_drive(&self, drive_id: &str) -> Self {
        let mut out = Self::default();
        if self.delta_unsupported_drives.contains(drive_id) {
            out.delta_unsupported_drives.insert(drive_id.to_string());
        }
        if let Some(ts) = self.last_delta_at.get(drive_id) {
            out.last_delta_at.insert(drive_id.to_string(), *ts);
        }
        for key in &self.incomplete_folders {
            if key.0 == drive_id {
                out.incomplete_folders.insert(key.clone());
            }
        }
        out
    }

    pub(super) fn merge_drive_state(&mut self, drive_id: &str, other: &Self) {
        if other.delta_unsupported_drives.contains(drive_id) {
            self.delta_unsupported_drives.insert(drive_id.to_string());
        }
        match other.last_delta_at.get(drive_id) {
            Some(ts) => {
                self.last_delta_at.insert(drive_id.to_string(), *ts);
            }
            None => {
                self.last_delta_at.remove(drive_id);
            }
        }
        self.incomplete_folders.retain(|(d, _)| d != drive_id);
        for key in &other.incomplete_folders {
            if key.0 == drive_id {
                self.incomplete_folders.insert(key.clone());
            }
        }
    }
}

pub(super) async fn run_blocking<F, T>(f: F) -> Result<T>
where
    F: FnOnce() -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| anyhow::anyhow!("blocking storage task failed: {e}"))?
}

/// Reads the active folder from the cache for a `FolderItemsUpdated` event.
/// The folder counts as truncated when the cache holds more than `limit` rows or when the
/// last Graph listing of it stopped early.
pub(super) async fn cached_folder_page(
    storage: &Storage,
    rt: &DriveSyncRuntime,
    drive_id: &str,
    parent_id: Option<&str>,
    limit: usize,
) -> Result<(Vec<DriveItem>, bool)> {
    let incomplete = rt.folder_is_incomplete(drive_id, parent_id);
    let storage = storage.clone();
    let did = drive_id.to_string();
    let pid = parent_id.map(str::to_string);
    let (items, cut) =
        run_blocking(move || storage.list_folder_children_page(&did, pid.as_deref(), limit))
            .await?;
    Ok((items, cut || incomplete))
}

/// Performs an initial bootstrap of `/me/drive`, `/me/followedSites`, `/sites?search=*`,
/// personal OneDrive root children (with delta seed), recent items, and shared items into SQLite.
pub async fn bootstrap_sharepoint(graph: &GraphClient, storage: &Storage) -> Result<()> {
    let my_drive_fut = async {
        if let Ok(drive) = graph.get_my_drive().await {
            let st = storage.clone();
            let d = drive.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = st.upsert_drives(std::slice::from_ref(&d));
            })
            .await;
            let (dummy_tx, _) = mpsc::unbounded_channel();
            let mut rt = DriveSyncRuntime::default();
            let _ = sync_drive_delta_once(
                graph,
                storage,
                &dummy_tx,
                &mut rt,
                &drive.id,
                None,
                FOLDER_PAGE_SIZE,
            )
            .await;
        }
    };

    let sites_fut = async {
        let (followed_res, discovered_res) = tokio::join!(
            graph.list_followed_sites(),
            graph.list_sites(Some("*"), SIDEBAR_SITE_DISCOVERY_LIMIT),
        );
        let authoritative_follow = followed_res.is_ok();
        let sites = merge_sidebar_sites(
            followed_res.unwrap_or_default(),
            discovered_res.unwrap_or_default(),
        );
        if authoritative_follow || !sites.is_empty() {
            let st = storage.clone();
            let sites_for_db = sites.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if authoritative_follow {
                    let _ = st.upsert_sites_with_follow_state(&sites_for_db);
                } else {
                    let _ = st.upsert_sites(&sites_for_db);
                }
            })
            .await;
        }
        if !sites.is_empty() {
            let targets: Vec<(String, String)> = sites_for_drive_prefetch(&sites)
                .iter()
                .map(|site| (site.id.clone(), site.effective_name().to_string()))
                .collect();
            let drive_lists: Vec<_> = futures_util::stream::iter(targets)
                .map(|(site_id, site_name)| async move {
                    graph.list_site_drives(&site_id, Some(&site_name)).await
                })
                .buffered(SITE_DRIVE_FETCH_CONCURRENCY)
                .collect()
                .await;
            let all_drives: Vec<DriveInfo> = drive_lists.into_iter().flatten().flatten().collect();
            if !all_drives.is_empty() {
                let st = storage.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.upsert_drives(&all_drives);
                })
                .await;
            }
        }
    };

    let recent_fut = async {
        if let Ok(recent) = graph.fetch_virtual_list(VirtualListKind::Recent, 50).await {
            if recent.status.is_available() {
                let st = storage.clone();
                let items = recent.items;
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.replace_recent_items(&items);
                })
                .await;
            }
        }
    };

    let shared_fut = async {
        if let Ok(shared) = graph
            .fetch_virtual_list(VirtualListKind::SharedWithMe, 50)
            .await
        {
            if shared.status.is_available() {
                let st = storage.clone();
                let items = shared.items;
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = st.replace_shared_items(&items);
                })
                .await;
            }
        }
    };

    tokio::join!(my_drive_fut, sites_fut, recent_fut, shared_fut);
    Ok(())
}
