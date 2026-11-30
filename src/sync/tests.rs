use super::{delta::resync_drive_after_410_or_overflow, discovery::sync_core_discovery, *};
use crate::{config::AppConfig, graph::drives::is_access_denied_error, models::CoreEvent};

#[test]
fn folder_limit_fields_default_for_older_peers() {
    // Frames from a peer built before the limit existed carry neither field.
    let focus: FocusTarget = serde_json::from_value(serde_json::json!({
        "active_drive_id": "d1",
        "active_parent_id": null,
        "active_site_id": null,
        "view_kind": "folder"
    }))
    .expect("old focus frame parses");
    assert_eq!(focus.active_limit, None);

    let cmd: SyncCommand = serde_json::from_value(serde_json::json!({
        "SyncFolder": { "drive_id": "d1", "parent_id": null, "reuse_startup_root": false }
    }))
    .expect("old SyncFolder frame parses");
    assert!(matches!(cmd, SyncCommand::SyncFolder { limit: None, .. }));

    assert_eq!(effective_folder_limit(None), FOLDER_PAGE_SIZE);
    assert_eq!(effective_folder_limit(Some(400)), 400);
    assert_eq!(effective_folder_limit(Some(0)), 1);
    assert_eq!(effective_folder_limit(Some(usize::MAX)), MAX_FOLDER_ITEMS);
}

#[test]
fn test_backoff_and_idle_multiplier() {
    assert_eq!(idle_multiplier(Duration::from_secs(10)), 1);
    assert_eq!(idle_multiplier(Duration::from_secs(150)), 4);
    assert_eq!(idle_multiplier(Duration::from_secs(700)), 10);

    let mut b = ErrorBackoffState::new(1000);
    let now = Instant::now();
    assert!(b.record_transient_failure(now));
    assert!(!b.record_transient_failure(now));
    assert!(b.is_backed_off(now));
    assert!(b.record_success());
    assert!(!b.is_backed_off(now));
}

fn test_site(id: &str, is_followed: bool) -> SharePointSite {
    SharePointSite {
        id: id.to_string(),
        name: id.to_string(),
        display_name: id.to_string(),
        description: None,
        web_url: None,
        is_followed,
        created_at: None,
        last_modified_at: None,
    }
}

#[test]
fn drive_prefetch_prioritises_followed_sites() {
    // More discovered sites than the prefetch budget, and two followed sites that the
    // discovery listing also returns (late in its order).
    let followed = vec![test_site("followed-a", true), test_site("followed-b", true)];
    let mut discovered: Vec<SharePointSite> = (0..SIDEBAR_SITE_DISCOVERY_LIMIT)
        .map(|i| test_site(&format!("discovered-{i}"), false))
        .collect();
    discovered.push(test_site("followed-b", false));

    let merged = merge_sidebar_sites(followed, discovered);
    assert_eq!(
        merged.len(),
        SIDEBAR_SITE_DISCOVERY_LIMIT + 2,
        "no duplicate of followed-b"
    );
    assert_eq!(merged[0].id, "followed-a");
    assert_eq!(merged[1].id, "followed-b");
    assert!(
        merged[1].is_followed,
        "the followed entry wins over the discovered duplicate"
    );

    let prefetch = sites_for_drive_prefetch(&merged);
    assert_eq!(prefetch.len(), SIDEBAR_DRIVE_PREFETCH_SITES);
    assert_eq!(prefetch[0].id, "followed-a");
    assert_eq!(prefetch[1].id, "followed-b");

    // Fewer sites than the budget: all of them, no panic.
    let few = merge_sidebar_sites(vec![test_site("only", true)], Vec::new());
    assert_eq!(sites_for_drive_prefetch(&few).len(), 1);
    assert!(sites_for_drive_prefetch(&[]).is_empty());

    // Active site past the #12 prefetch cap is still included in drive refresh.
    let refresh = sites_for_drive_refresh(&merged, Some("discovered-20"));
    assert_eq!(refresh.len(), SIDEBAR_DRIVE_PREFETCH_SITES + 1);
    assert_eq!(refresh.last().unwrap().id, "discovered-20");

    // Active site already within the first 12 is not duplicated.
    let refresh_dup = sites_for_drive_refresh(&merged, Some("followed-a"));
    assert_eq!(refresh_dup.len(), SIDEBAR_DRIVE_PREFETCH_SITES);
}

fn test_graph_client(base_url: String) -> GraphClient {
    let cfg = AppConfig {
        graph_base_url: base_url,
        ..AppConfig::default()
    };
    let auth = crate::auth::AuthManager::from_tokens(
        cfg.clone(),
        crate::auth::StoredTokens {
            access_token: "test-token".into(),
            refresh_token: None,
            expires_at: chrono::Utc::now().timestamp() + 3600,
            client_id: "cid".into(),
            tenant_id: "tid".into(),
            user_id: Some("u1".into()),
            user_display_name: None,
            user_email: None,
            auth_mode: "test".into(),
        },
    );
    GraphClient::new(cfg, auth).unwrap()
}

#[tokio::test]
async fn bootstrap_sharepoint_overlaps_drive_sites_and_virtual_lists() {
    use axum::{extract::Path as AxumPath, routing::get, Json, Router};
    use serde_json::json;
    use tokio::{net::TcpListener, sync::Barrier};

    let top_barrier = Arc::new(Barrier::new(5));
    let site_drives_barrier = Arc::new(Barrier::new(2));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());

    let b_drive = Arc::clone(&top_barrier);
    let b_followed = Arc::clone(&top_barrier);
    let b_sites = Arc::clone(&top_barrier);
    let b_recent = Arc::clone(&top_barrier);
    let b_shared = Arc::clone(&top_barrier);
    let b_sd = Arc::clone(&site_drives_barrier);
    let base_delta = base.clone();

    let app = Router::new()
        .route(
            "/v1.0/me/drive",
            get(move || {
                let b = Arc::clone(&b_drive);
                async move {
                    b.wait().await;
                    Json(json!({ "id": "drv-me", "name": "OneDrive", "driveType": "business" }))
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-me/root/delta",
            get(move || {
                let base = base_delta.clone();
                async move {
                    Json(json!({
                        "value": [],
                        "@odata.deltaLink": format!("{base}/drives/drv-me/root/delta?token=t1")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-me/root/children",
            get(|| async {
                Json(json!({
                    "value": [{
                        "id": "me-file-1",
                        "name": "readme.md",
                        "size": 12,
                        "file": { "mimeType": "text/markdown" },
                        "parentReference": { "driveId": "drv-me", "id": "root-me", "path": "/drives/drv-me/root:" }
                    }]
                }))
            }),
        )
        .route(
            "/v1.0/me/followedSites",
            get(move || {
                let b = Arc::clone(&b_followed);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{ "id": "site-1", "name": "eng", "displayName": "Engineering" }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/sites",
            get(move || {
                let b = Arc::clone(&b_sites);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{ "id": "site-2", "name": "ops", "displayName": "Operations" }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/sites/{site_id}/drives",
            get(move |AxumPath(site_id): AxumPath<String>| {
                let b = Arc::clone(&b_sd);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{
                            "id": format!("drv-{site_id}"),
                            "name": "Documents",
                            "driveType": "documentLibrary"
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/drive/recent",
            get(move || {
                let b = Arc::clone(&b_recent);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{ "id": "rec-1", "name": "recent.txt", "size": 5, "file": { "mimeType": "text/plain" } }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/drive/sharedWithMe",
            get(move || {
                let b = Arc::clone(&b_shared);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{ "id": "sh-1", "name": "shared.txt", "size": 7, "file": { "mimeType": "text/plain" } }]
                    }))
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let graph = test_graph_client(base);
    let tmp = tempfile::tempdir().unwrap();
    let storage = Storage::open(&tmp.path().join("bootstrap-overlap.db")).unwrap();

    tokio::time::timeout(
        Duration::from_secs(3),
        bootstrap_sharepoint(&graph, &storage),
    )
    .await
    .expect("bootstrap_sharepoint must overlap drive, sites, virtual lists, and site drives")
    .unwrap();

    assert_eq!(storage.list_sites().unwrap().len(), 2);
    assert_eq!(storage.list_drives(None).unwrap().len(), 3);
    assert_eq!(storage.list_recent_items(10).unwrap().len(), 1);
    assert_eq!(storage.list_shared_items(10).unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
async fn sync_core_discovery_overlaps_me_sites_and_active_folder_delta() {
    use axum::{routing::get, Json, Router};
    use serde_json::json;
    use tokio::{net::TcpListener, sync::Barrier};

    let barrier = Arc::new(Barrier::new(4));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());

    let b_me = Arc::clone(&barrier);
    let b_followed = Arc::clone(&barrier);
    let b_sites = Arc::clone(&barrier);
    let b_delta = Arc::clone(&barrier);
    let base_delta = base.clone();

    let app = Router::new()
        .route(
            "/v1.0/me",
            get(move || {
                let b = Arc::clone(&b_me);
                async move {
                    b.wait().await;
                    Json(json!({ "id": "u1", "displayName": "Test User", "mail": "test@example.com" }))
                }
            }),
        )
        .route(
            "/v1.0/me/drive",
            get(|| async {
                Json(json!({ "id": "drv-me", "name": "OneDrive", "driveType": "business" }))
            }),
        )
        .route(
            "/v1.0/drives/drv-sp/root/delta",
            get(move || {
                let b = Arc::clone(&b_delta);
                let base = base_delta.clone();
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [],
                        "@odata.deltaLink": format!("{base}/drives/drv-sp/root/delta?token=t2")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/me/followedSites",
            get(move || {
                let b = Arc::clone(&b_followed);
                async move {
                    b.wait().await;
                    Json(json!({
                        "value": [{ "id": "site-1", "name": "eng", "displayName": "Engineering" }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/sites",
            get(move || {
                let b = Arc::clone(&b_sites);
                async move {
                    b.wait().await;
                    Json(json!({ "value": [] }))
                }
            }),
        )
        .route(
            "/v1.0/sites/site-1/drives",
            get(|| async {
                Json(json!({
                    "value": [{ "id": "drv-sp", "name": "Documents", "driveType": "documentLibrary" }]
                }))
            }),
        )
        .route(
            "/v1.0/me/drive/recent",
            get(|| async { Json(json!({ "value": [] })) }),
        )
        .route(
            "/v1.0/me/drive/sharedWithMe",
            get(|| async { Json(json!({ "value": [] })) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let graph = test_graph_client(base.clone());
    let tmp = tempfile::tempdir().unwrap();
    let storage = Storage::open(&tmp.path().join("core-disc.db")).unwrap();
    // Seed cursors so drv-me does not bootstrap and drv-sp hits its delta endpoint directly.
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: drive_cursor_scope_key("drv-me"),
            delta_link: Some(format!("{base}/drives/drv-me/root/delta?token=me1")),
            history_next_link: None,
            last_synced_at: now_rfc3339(),
        })
        .unwrap();
    storage
        .upsert_sync_cursor(&SyncCursor {
            scope_key: drive_cursor_scope_key("drv-sp"),
            delta_link: Some(format!("{base}/drives/drv-sp/root/delta?token=t1")),
            history_next_link: None,
            last_synced_at: now_rfc3339(),
        })
        .unwrap();

    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let shared = Arc::new(SyncSharedState::new());
    let mut backoff = ErrorBackoffState::new(10_000);
    let mut rt = DriveSyncRuntime::default();
    let pre_focus = FocusTarget {
        active_drive_id: Some("drv-sp".into()),
        active_parent_id: None,
        active_site_id: Some("site-1".into()),
        view_kind: FocusViewKind::Folder,
        active_limit: None,
    };

    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        sync_core_discovery(
            &graph,
            &storage,
            &event_tx,
            &shared,
            &mut backoff,
            &mut rt,
            &pre_focus,
        ),
    )
    .await
    .expect("sync_core_discovery must overlap /me, sites, and active folder delta");

    assert_eq!(outcome.handled_focus, Some(("drv-sp".to_string(), None)));
    let mut saw_profile = false;
    let mut saw_drives = false;
    while let Ok(ev) = event_rx.try_recv() {
        if matches!(ev, CoreEvent::ProfileLoaded(_)) {
            saw_profile = true;
        }
        if matches!(ev, CoreEvent::DrivesUpdated { ref site_id, .. } if site_id == "site-1") {
            saw_drives = true;
        }
    }
    assert!(saw_profile);
    assert!(saw_drives);

    server.abort();
}

#[tokio::test]
async fn resync_tier2_lists_root_active_and_ancestors_concurrently() {
    use axum::{extract::Path as AxumPath, routing::get, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{net::TcpListener, sync::Barrier};

    let seed_seen = Arc::new(AtomicBool::new(false));
    let children_barrier = Arc::new(Barrier::new(3));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());

    let seed_for_delta = Arc::clone(&seed_seen);
    let seed_for_root = Arc::clone(&seed_seen);
    let seed_for_item = Arc::clone(&seed_seen);
    let b_root = Arc::clone(&children_barrier);
    let b_item = Arc::clone(&children_barrier);
    let base_delta = base.clone();

    let app = Router::new()
        .route(
            "/v1.0/drives/drv-1/root/delta",
            get(move || {
                let seed = Arc::clone(&seed_for_delta);
                let base = base_delta.clone();
                async move {
                    seed.store(true, Ordering::SeqCst);
                    Json(json!({
                        "value": [],
                        "@odata.deltaLink": format!("{base}/drives/drv-1/root/delta?token=fresh")
                    }))
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-1/root/children",
            get(move || {
                let seed = Arc::clone(&seed_for_root);
                let b = Arc::clone(&b_root);
                async move {
                    assert!(seed.load(Ordering::SeqCst), "seed delta must precede children listing");
                    b.wait().await;
                    Json(json!({
                        "value": [{
                            "id": "anc-1",
                            "name": "Projects",
                            "folder": { "childCount": 1 },
                            "parentReference": { "driveId": "drv-1", "id": "root-id", "path": "/drives/drv-1/root:" }
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-1/items/{item_id}/children",
            get(move |AxumPath(item_id): AxumPath<String>| {
                let seed = Arc::clone(&seed_for_item);
                let b = Arc::clone(&b_item);
                async move {
                    assert!(seed.load(Ordering::SeqCst), "seed delta must precede children listing");
                    b.wait().await;
                    if item_id == "anc-1" {
                        Json(json!({
                            "value": [{
                                "id": "leaf-1",
                                "name": "Q4",
                                "folder": { "childCount": 1 },
                                "parentReference": { "driveId": "drv-1", "id": "anc-1", "path": "/drives/drv-1/root:/Projects" }
                            }]
                        }))
                    } else {
                        Json(json!({
                            "value": [{
                                "id": "file-leaf",
                                "name": "plan.md",
                                "size": 42,
                                "file": { "mimeType": "text/markdown" },
                                "parentReference": { "driveId": "drv-1", "id": "leaf-1", "path": "/drives/drv-1/root:/Projects/Q4" }
                            }]
                        }))
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let graph = test_graph_client(base);
    let tmp = tempfile::tempdir().unwrap();
    let storage = Storage::open(&tmp.path().join("tier2-resync.db")).unwrap();
    storage
        .upsert_drive_items(&[
            DriveItem {
                id: "anc-1".into(),
                drive_id: "drv-1".into(),
                parent_id: Some("root-id".into()),
                parent_path: String::new(),
                name: "Projects".into(),
                is_folder: true,
                ..Default::default()
            },
            DriveItem {
                id: "leaf-1".into(),
                drive_id: "drv-1".into(),
                parent_id: Some("anc-1".into()),
                parent_path: "/Projects".into(),
                name: "Q4".into(),
                is_folder: true,
                ..Default::default()
            },
        ])
        .unwrap();

    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let mut rt = DriveSyncRuntime::default();
    tokio::time::timeout(
        Duration::from_secs(3),
        resync_drive_after_410_or_overflow(
            &graph,
            &storage,
            &event_tx,
            &mut rt,
            "drv-1",
            Some("leaf-1"),
            FOLDER_PAGE_SIZE,
            None,
            Some("root-id".into()),
        ),
    )
    .await
    .expect("Tier 2 resync must list root, active folder, and ancestors concurrently")
    .unwrap();

    let (leaf_items, _) = storage
        .list_folder_children_page("drv-1", Some("leaf-1"), 50)
        .unwrap();
    assert_eq!(leaf_items.len(), 1);
    assert_eq!(leaf_items[0].id, "file-leaf");

    server.abort();
}

#[tokio::test]
async fn bootstrap_falls_back_to_children_when_foreign_delta_is_access_denied() {
    use axum::{http::StatusCode as AxumStatus, routing::get, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    // A folder shared from someone else's drive: the folder is readable, but the drive-wide
    // delta feed and the drive root both answer 403 accessDenied.
    let delta_calls = Arc::new(AtomicUsize::new(0));
    let root_calls = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1.0", listener.local_addr().unwrap());

    let dc = Arc::clone(&delta_calls);
    let rc = Arc::clone(&root_calls);
    let denied = || {
        (
            AxumStatus::FORBIDDEN,
            Json(json!({ "error": { "code": "accessDenied", "message": "Access denied" } })),
        )
    };
    let app = Router::new()
        .route(
            "/v1.0/drives/drv-foreign/root/delta",
            get(move || {
                let dc = Arc::clone(&dc);
                async move {
                    dc.fetch_add(1, Ordering::SeqCst);
                    denied()
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-foreign/root/children",
            get(move || {
                let rc = Arc::clone(&rc);
                async move {
                    rc.fetch_add(1, Ordering::SeqCst);
                    denied()
                }
            }),
        )
        .route(
            "/v1.0/drives/drv-foreign/items/shared-fld/children",
            get(|| async {
                Json(json!({
                    "value": [{
                        "id": "budget-1",
                        "name": "budget.xlsx",
                        "size": 2048,
                        "file": { "mimeType": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" },
                        "parentReference": { "driveId": "drv-foreign", "id": "shared-fld" }
                    }]
                }))
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let graph = test_graph_client(base);
    let tmp = tempfile::tempdir().unwrap();
    let storage = Storage::open(&tmp.path().join("foreign-delta.db")).unwrap();
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let mut rt = DriveSyncRuntime::default();

    tokio::time::timeout(
        Duration::from_secs(5),
        bootstrap_drive_with_delta(
            &graph,
            &storage,
            &event_tx,
            &mut rt,
            "drv-foreign",
            Some("shared-fld"),
            FOLDER_PAGE_SIZE,
        ),
    )
    .await
    .expect("bootstrap must not hang")
    .expect("403 accessDenied on the foreign /root/delta must fall back to listing the folder");

    assert_eq!(delta_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        root_calls.load(Ordering::SeqCst),
        0,
        "the foreign drive root must never be listed"
    );
    assert!(rt.delta_unsupported_drives.contains("drv-foreign"));

    let mut listed = None;
    while let Ok(ev) = event_rx.try_recv() {
        if let CoreEvent::FolderItemsUpdated {
            drive_id,
            parent_id,
            items,
            truncated,
        } = ev
        {
            listed = Some((drive_id, parent_id, items, truncated));
        }
    }
    let (drive_id, parent_id, items, truncated) =
        listed.expect("the shared folder's children must be emitted");
    assert_eq!(drive_id, "drv-foreign");
    assert_eq!(parent_id.as_deref(), Some("shared-fld"));
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "budget-1");
    assert!(!truncated);
    let (cached, _) = storage
        .list_folder_children_page("drv-foreign", Some("shared-fld"), 50)
        .unwrap();
    assert_eq!(cached.len(), 1, "the listing is cached for the next view");

    // The next pass polls the folder and does not ask for the refused delta again.
    sync_drive_delta_once(
        &graph,
        &storage,
        &event_tx,
        &mut rt,
        "drv-foreign",
        Some("shared-fld"),
        FOLDER_PAGE_SIZE,
    )
    .await
    .unwrap();
    assert_eq!(delta_calls.load(Ordering::SeqCst), 1);
    assert_eq!(root_calls.load(Ordering::SeqCst), 0);

    // Only permission refusals take this path; other failures still surface.
    assert!(is_access_denied_error(&anyhow::anyhow!(
        "Graph API error (GET /drives/x/root/delta): 403 Forbidden [accessDenied] Access denied"
    )));
    assert!(!is_access_denied_error(&anyhow::anyhow!(
        "Graph API error (GET /drives/x/root/delta): 500 Internal Server Error"
    )));

    server.abort();
}
