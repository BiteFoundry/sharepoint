use serde_json::json;

use super::{upload_simple::renamed_file_name, *};
use crate::graph::GraphClient;

#[test]
fn test_normalize_graph_parent_path_and_encode() {
    assert_eq!(normalize_graph_parent_path("/drive/root:"), "");
    assert_eq!(
        normalize_graph_parent_path("/drives/d1/root:/Projects/Q4%20Plan"),
        "/Projects/Q4 Plan"
    );
    assert_eq!(normalize_graph_parent_path("/drive/root:/Docs/"), "/Docs");
    assert_eq!(
        encode_graph_path("/Projects/Q4 Plan/deck.pptx"),
        "Projects/Q4%20Plan/deck.pptx"
    );
    assert_eq!(encode_graph_path("/"), "");
}

#[test]
fn renamed_file_name_puts_the_suffix_before_the_extension() {
    assert_eq!(renamed_file_name("notes.txt", 1), "notes 1.txt");
    assert_eq!(renamed_file_name("notes.txt", 12), "notes 12.txt");
    assert_eq!(renamed_file_name("archive.tar.gz", 2), "archive.tar 2.gz");
    assert_eq!(renamed_file_name("README", 1), "README 1");
    assert_eq!(renamed_file_name(".env", 1), ".env 1");
    assert_eq!(renamed_file_name("trailing.", 1), "trailing. 1");
    assert_eq!(
        renamed_file_name("  보고서 v1.docx ", 3),
        "보고서 v1 3.docx"
    );
}

#[tokio::test]
async fn get_item_and_by_path_expand_list_item_fields_and_fallback_on_400() {
    use crate::{
        auth::{AuthManager, StoredTokens},
        config::AppConfig,
    };
    use axum::{
        extract::{Query, State},
        http::StatusCode as AxumStatus,
        response::IntoResponse,
        routing::get,
        Json, Router,
    };
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    let seen_queries: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = seen_queries.clone();

    let app = Router::new()
        .route(
            "/v1.0/drives/sp-drive/items/doc-1",
            get(
                |State(seen): State<Arc<Mutex<Vec<String>>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    seen.lock()
                        .unwrap()
                        .push(q.get("$expand").cloned().unwrap_or_default());
                    Json(json!({
                        "id": "doc-1",
                        "name": "Q4-Plan.docx",
                        "description": "Quarterly plan",
                        "size": 4096,
                        "file": {
                            "mimeType": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                            "hashes": {
                                "sha256Hash": "AABBCCDD",
                                "quickXorHash": "Q123=="
                            }
                        },
                        "listItem": {
                            "id": "7",
                            "fields": {
                                "@odata.etag": "\"7,1\"",
                                "Owner@odata.type": "#String",
                                "Status": "Approved",
                                "Owner": "Alice",
                                "Priority": 2,
                                "Reviewed": true,
                                "EmptyStr": "   ",
                                "NullField": null,
                                "EmptyArr": [],
                                "EmptyObj": {}
                            }
                        }
                    }))
                },
            ),
        )
        .route(
            "/v1.0/drives/personal-drive/items/od-1",
            get(
                |State(seen): State<Arc<Mutex<Vec<String>>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let expand = q.get("$expand").cloned().unwrap_or_default();
                    seen.lock().unwrap().push(expand.clone());
                    if !expand.is_empty() {
                        return (
                            AxumStatus::BAD_REQUEST,
                            Json(json!({
                                "error": {
                                    "code": "invalidRequest",
                                    "message": "expand listItem is not supported on personal drives"
                                }
                            })),
                        )
                            .into_response();
                    }
                    (
                        AxumStatus::OK,
                        Json(json!({
                            "id": "od-1",
                            "name": "notes.txt",
                            "description": "Personal notes",
                            "size": 128,
                            "file": {
                                "mimeType": "text/plain",
                                "hashes": { "sha256Hash": "112233" }
                            }
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/v1.0/drives/personal-drive/root:/Docs/notes.txt:",
            get(
                |State(seen): State<Arc<Mutex<Vec<String>>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let expand = q.get("$expand").cloned().unwrap_or_default();
                    seen.lock().unwrap().push(expand.clone());
                    if !expand.is_empty() {
                        return (
                            AxumStatus::BAD_REQUEST,
                            Json(json!({
                                "error": { "code": "notSupported", "message": "not supported" }
                            })),
                        )
                            .into_response();
                    }
                    (
                        AxumStatus::OK,
                        Json(json!({
                            "id": "od-2",
                            "name": "notes.txt",
                            "size": 64
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(seen_clone);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let cfg = AppConfig {
        graph_base_url: format!("{base}/v1.0"),
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        StoredTokens {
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
    let graph = GraphClient::new(cfg, auth).unwrap();

    // 1. SharePoint Document Library item returns custom columns, description, and hashes;
    //    internal @odata.* keys and empty/null values are filtered out.
    let sp_item = graph.get_item("sp-drive", "doc-1").await.unwrap();
    assert_eq!(sp_item.description.as_deref(), Some("Quarterly plan"));
    assert_eq!(sp_item.sha256_hash.as_deref(), Some("AABBCCDD"));
    assert_eq!(sp_item.quick_xor_hash.as_deref(), Some("Q123=="));
    assert_eq!(
        sp_item.list_item_fields.keys().cloned().collect::<Vec<_>>(),
        vec!["Owner", "Priority", "Reviewed", "Status"]
    );
    assert_eq!(sp_item.list_item_fields["Status"], json!("Approved"));
    assert_eq!(sp_item.list_item_fields["Owner"], json!("Alice"));
    assert_eq!(sp_item.list_item_fields["Priority"], json!(2));
    assert_eq!(sp_item.list_item_fields["Reviewed"], json!(true));

    // 2. Personal drive returning 400 on $expand transparently falls back to unexpanded GET.
    let od_item = graph.get_item("personal-drive", "od-1").await.unwrap();
    assert_eq!(od_item.id, "od-1");
    assert_eq!(od_item.description.as_deref(), Some("Personal notes"));
    assert_eq!(od_item.sha256_hash.as_deref(), Some("112233"));
    assert!(od_item.list_item_fields.is_empty());

    // 3. Subsequent get_item_by_path on the same personal drive remembers the 400
    //    and skips the failing $expand round-trip directly, while sp-drive keeps $expand.
    let od_by_path = graph
        .get_item_by_path("personal-drive", "/Docs/notes.txt")
        .await
        .unwrap();
    assert_eq!(od_by_path.id, "od-2");

    let sp_again = graph.get_item("sp-drive", "doc-1").await.unwrap();
    assert_eq!(sp_again.list_item_fields["Status"], json!("Approved"));

    let recorded = seen_queries.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "listItem($expand=fields)",
            "listItem($expand=fields)",
            "",
            "",
            "listItem($expand=fields)",
        ]
    );

    // 4. Fresh GraphClient also transparently falls back on get_item_by_path when uncached.
    seen_queries.lock().unwrap().clear();
    let fresh_graph = GraphClient::new(graph.config().clone(), graph.auth().clone()).unwrap();
    let od_by_path_fresh = fresh_graph
        .get_item_by_path("personal-drive", "/Docs/notes.txt")
        .await
        .unwrap();
    assert_eq!(od_by_path_fresh.id, "od-2");
    assert_eq!(
        seen_queries.lock().unwrap().clone(),
        vec!["listItem($expand=fields)", ""]
    );

    server.abort();
}

#[tokio::test]
async fn get_drive_root_id_caches_per_drive_across_repeated_calls() {
    use crate::{
        auth::{AuthManager, StoredTokens},
        config::AppConfig,
    };
    use axum::{extract::State, routing::get, Json, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::net::TcpListener;

    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/v1.0/drives/drv-1/root",
            get(|State(h): State<Arc<AtomicUsize>>| async move {
                h.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "id": "root-guid-1", "name": "root", "folder": {} }))
            }),
        )
        .with_state(hits.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let cfg = AppConfig {
        graph_base_url: format!("{base}/v1.0"),
        ..AppConfig::default()
    };
    let auth = AuthManager::from_tokens(
        cfg.clone(),
        StoredTokens {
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
    let graph = GraphClient::new(cfg, auth).unwrap();
    assert_eq!(
        graph.get_drive_root_id_cached("drv-1").await.unwrap(),
        "root-guid-1"
    );
    assert_eq!(
        graph.get_drive_root_id_cached("drv-1").await.unwrap(),
        "root-guid-1"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Live get_drive_root_id still verifies /root directly for mutating callers.
    assert_eq!(
        graph.get_drive_root_id("drv-1").await.unwrap(),
        "root-guid-1"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    server.abort();
}
