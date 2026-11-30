use anyhow::{bail, Result};

use super::{
    is_virtual_list_retired_or_unsupported,
    wire::{
        GraphDeltaPageWire, GraphDrive, GraphDriveItem, GraphSite, GraphSocketIoSubscriptionWire,
    },
    DriveDeltaPage, DriveDeltaPageResponse, SocketIoSubscription, VirtualListFetch,
};
use crate::{
    graph::{
        client::{GraphGetOrGone, GraphListPage},
        GraphClient,
    },
    models::{
        DriveInfo, DriveItem, SharePointSite, VirtualListAvailability, VirtualListKind,
        VirtualListStatus,
    },
};

impl GraphClient {
    // -----------------------------------------------------------------------
    // Personal OneDrive
    // -----------------------------------------------------------------------

    pub async fn get_my_drive(&self) -> Result<DriveInfo> {
        let d: GraphDrive = self.get_json("/me/drive").await?;
        Ok(d.into_model(None, None))
    }

    pub async fn list_recent_items(&self, limit: usize) -> Result<Vec<DriveItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut next: Option<String> =
            Some(format!("/me/drive/recent?$top={}", limit.clamp(1, 200)));
        while let Some(url) = next {
            let page: GraphListPage<GraphDriveItem> = self.get_json(&url).await?;
            for item in page.value {
                out.push(item.into_model("me"));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            next = page.next_link;
        }
        Ok(out)
    }

    pub async fn list_shared_with_me(&self, limit: usize) -> Result<Vec<DriveItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut next: Option<String> = Some(format!(
            "/me/drive/sharedWithMe?$top={}",
            limit.clamp(1, 200)
        ));
        while let Some(url) = next {
            let page: GraphListPage<GraphDriveItem> = self.get_json(&url).await?;
            for item in page.value {
                out.push(item.into_model("shared"));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            next = page.next_link;
        }
        Ok(out)
    }

    /// Queries `/me/drive/recent` or `/me/drive/sharedWithMe` while classifying Microsoft Graph
    /// endpoint deprecation/retirement cleanly instead of letting root items or fake rankings intrude.
    pub async fn fetch_virtual_list(
        &self,
        kind: VirtualListKind,
        limit: usize,
    ) -> Result<VirtualListFetch> {
        let checked_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let res = match kind {
            VirtualListKind::Recent => self.list_recent_items(limit).await,
            VirtualListKind::SharedWithMe => self.list_shared_with_me(limit).await,
        };
        match res {
            Ok(items) => Ok(VirtualListFetch {
                items,
                status: VirtualListStatus {
                    availability: VirtualListAvailability::Available,
                    last_checked_at: checked_at,
                },
            }),
            Err(err) => {
                if let Some(reason) = is_virtual_list_retired_or_unsupported(&err) {
                    Ok(VirtualListFetch {
                        items: Vec::new(),
                        status: VirtualListStatus {
                            availability: VirtualListAvailability::Unavailable { reason },
                            last_checked_at: checked_at,
                        },
                    })
                } else {
                    Err(err)
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Per-Drive Delta Tracking & Socket.IO Change Notifications (Graph v1.0)
    // -----------------------------------------------------------------------

    /// Acquires the latest delta cursor (`@odata.deltaLink`) for a drive before an initial folder load.
    pub async fn get_drive_delta_latest_link(&self, drive_id: &str) -> Result<String> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let mut next = format!("/drives/{enc_drive}/root/delta?token=latest");
        for _ in 0..8 {
            let url = self.resolve_delta_url(&next)?;
            let wire: GraphDeltaPageWire = self.get_json(&url).await?;
            if let Some(delta_link) = wire.delta_link.filter(|s| !s.trim().is_empty()) {
                return Ok(delta_link);
            }
            if let Some(next_link) = wire.next_link.filter(|s| !s.trim().is_empty()) {
                next = next_link;
                continue;
            }
            break;
        }
        bail!(
            "Graph drive delta (?token=latest) returned no @odata.deltaLink for drive '{drive_id}'"
        )
    }

    /// Fetches a single page of `driveItem: delta`, preserving HTTP `410 Gone` and its `Location` header.
    pub async fn get_drive_delta_page(
        &self,
        drive_id: &str,
        url_or_path: &str,
    ) -> Result<DriveDeltaPageResponse> {
        match self
            .get_json_or_gone::<GraphDeltaPageWire>(url_or_path)
            .await?
        {
            GraphGetOrGone::Gone { location, detail } => {
                Ok(DriveDeltaPageResponse::ResyncRequired { location, detail })
            }
            GraphGetOrGone::Ok(wire) => {
                let changes = wire
                    .value
                    .into_iter()
                    .map(|raw| raw.into_delta_change(drive_id))
                    .collect();
                Ok(DriveDeltaPageResponse::Page(DriveDeltaPage {
                    changes,
                    next_link: wire.next_link.filter(|s| !s.trim().is_empty()),
                    delta_link: wire.delta_link.filter(|s| !s.trim().is_empty()),
                }))
            }
        }
    }

    /// Acquires a delegated Socket.IO change-notification endpoint for the given drive root
    /// (`GET /drives/{driveId}/root/subscriptions/socketIo`, delegated `Files.Read` scope).
    pub async fn get_drive_socketio_subscription(
        &self,
        drive_id: &str,
    ) -> Result<SocketIoSubscription> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let wire: GraphSocketIoSubscriptionWire = self
            .get_json_with_headers(
                &format!("/drives/{enc_drive}/root/subscriptions/socketIo"),
                &[("Content-Type", "application/json")],
            )
            .await?;
        if wire.notification_url.trim().is_empty() {
            bail!("Graph Socket.IO subscription returned empty notificationUrl for drive '{drive_id}'");
        }
        Ok(SocketIoSubscription {
            id: wire.id.unwrap_or_default(),
            notification_url: wire.notification_url,
            expiration_date_time: wire.expiration_date_time,
        })
    }

    // -----------------------------------------------------------------------
    // SharePoint Sites & Document Libraries
    // -----------------------------------------------------------------------

    pub async fn list_followed_sites(&self) -> Result<Vec<SharePointSite>> {
        let mut out = Vec::new();
        let mut next: Option<String> = Some("/me/followedSites".to_string());
        while let Some(url) = next {
            let page: GraphListPage<GraphSite> = self.get_json(&url).await?;
            out.extend(page.value.into_iter().map(|s| s.into_model(true)));
            next = page.next_link;
        }
        Ok(out)
    }

    pub async fn list_sites(
        &self,
        search_query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SharePointSite>> {
        let q = search_query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("*");
        let encoded_q = urlencoding::encode(q);
        let mut out = Vec::new();
        let mut next: Option<String> = Some(format!(
            "/sites?search={encoded_q}&$top={}",
            limit.clamp(1, 200)
        ));
        while let Some(url) = next {
            let page: GraphListPage<GraphSite> = self.get_json(&url).await?;
            for s in page.value {
                out.push(s.into_model(false));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
            next = page.next_link;
        }
        Ok(out)
    }

    pub async fn get_site(&self, site_id: &str) -> Result<SharePointSite> {
        let encoded = urlencoding::encode(site_id.trim());
        let s: GraphSite = self.get_json(&format!("/sites/{encoded}")).await?;
        Ok(s.into_model(false))
    }

    pub async fn list_site_drives(
        &self,
        site_id: &str,
        site_name: Option<&str>,
    ) -> Result<Vec<DriveInfo>> {
        let encoded = urlencoding::encode(site_id.trim());
        let mut out = Vec::new();
        let mut next: Option<String> = Some(format!("/sites/{encoded}/drives"));
        while let Some(url) = next {
            let page: GraphListPage<GraphDrive> = self.get_json(&url).await?;
            out.extend(
                page.value
                    .into_iter()
                    .map(|d| d.into_model(Some(site_id), site_name)),
            );
            next = page.next_link;
        }
        Ok(out)
    }

    pub async fn get_drive(&self, drive_id: &str) -> Result<DriveInfo> {
        let encoded = urlencoding::encode(drive_id.trim());
        let d: GraphDrive = self.get_json(&format!("/drives/{encoded}")).await?;
        Ok(d.into_model(None, None))
    }
}
