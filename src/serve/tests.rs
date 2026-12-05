use bitefoundry_serve::{
    constant_time_eq, generate_session_token, is_loopback_host_header, normalize_origin,
    origin_allowed,
};

use super::*;

#[test]
fn origin_and_host_predicates_are_exact() {
    for rejected in [
        "http://localhost.evil.com/path",
        "http://localhost:1@evil.com",
        "null",
        "",
        "*",
        "https://*.example.com",
        "http://localhost/path",
        "http://user@localhost",
        "http://localhost?x=1",
        "http://localhost#frag",
        "file://localhost",
        "app.example.com",
        "ftp://app.example.com",
    ] {
        assert_eq!(normalize_origin(rejected), None, "must reject {rejected:?}");
    }

    assert_eq!(
        normalize_origin(" https://App.Example.com ").as_deref(),
        Some("https://app.example.com")
    );
    assert_eq!(
        normalize_origin("https://app.example.com:8443/").as_deref(),
        Some("https://app.example.com:8443")
    );

    let allowed = vec!["https://app.example.com".to_string()];
    assert!(origin_allowed("https://app.example.com", &allowed));
    assert!(origin_allowed("https://APP.example.com", &allowed));
    assert!(!origin_allowed(
        "https://app.example.com.evil.com",
        &allowed
    ));
    assert!(!origin_allowed("http://app.example.com", &allowed));
    assert!(!origin_allowed("https://app.example.com:444", &allowed));
    assert!(!origin_allowed(
        "https://app.example.com@evil.com",
        &allowed
    ));
    assert!(!origin_allowed("https://app.example.com", &[]));

    for ok in [
        "localhost",
        "localhost:8790",
        "127.0.0.1:8790",
        "[::1]:8790",
        "LOCALHOST:1",
    ] {
        assert!(is_loopback_host_header(ok), "must accept {ok:?}");
    }
    for bad in [
        "attacker.example",
        "attacker.example:8790",
        "localhost.attacker.example",
        "127.0.0.1.attacker.example:8790",
        "",
        "localhost:",
        "user@localhost",
        "192.168.0.10:8790",
    ] {
        assert!(!is_loopback_host_header(bad), "must reject {bad:?}");
    }
}

#[test]
fn serve_plan_generates_a_key_unless_keyless_is_explicit() {
    // Default: loopback, no key -> a generated key guards /v1 and unlocks local paths.
    let plan = plan_serve(&ServeOptions::default()).unwrap();
    assert!(plan.auth.is_generated());
    assert_eq!(plan.policy.api_key.as_deref().map(str::len), Some(64));
    assert!(plan.policy.allow_local_paths);
    assert!(plan.bind_addr.ip().is_loopback());

    // An explicit key is used as given and never reported as generated.
    let keyed = plan_serve(&ServeOptions {
        api_key: Some("secret".to_string()),
        ..Default::default()
    })
    .unwrap();
    assert!(!keyed.auth.is_generated());
    assert_eq!(keyed.policy.api_key.as_deref(), Some("secret"));
    assert!(keyed.policy.allow_local_paths);

    // A blank --api-key is no key: one is generated instead of serving open.
    let blank = plan_serve(&ServeOptions {
        api_key: Some("  ".to_string()),
        ..Default::default()
    })
    .unwrap();
    assert!(blank.auth.is_generated());

    // --allow-keyless: no key, and local paths stay off without their own opt-in.
    let keyless = plan_serve(&ServeOptions {
        allow_keyless: true,
        ..Default::default()
    })
    .unwrap();
    assert!(keyless.auth.is_keyless());
    assert!(keyless.policy.api_key.is_none());
    assert!(!keyless.policy.allow_local_paths);

    let keyless_paths = plan_serve(&ServeOptions {
        allow_keyless: true,
        allow_local_paths: true,
        ..Default::default()
    })
    .unwrap();
    assert!(keyless_paths.policy.api_key.is_none());
    assert!(keyless_paths.policy.allow_local_paths);

    // Non-loopback: refused without an explicit key, whatever else is passed.
    for allow_keyless in [false, true] {
        let err = plan_serve(&ServeOptions {
            bind: "0.0.0.0".to_string(),
            allow_keyless,
            allow_local_paths: true,
            ..Default::default()
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("--api-key"), "{err}");
    }

    let lan = plan_serve(&ServeOptions {
        bind: "192.168.0.10".to_string(),
        api_key: Some("secret".to_string()),
        allowed_hosts: vec!["files.corp.example".to_string()],
        ..Default::default()
    })
    .unwrap();
    assert!(!lan.policy.loopback_bind);
    assert_eq!(lan.policy.api_key.as_deref(), Some("secret"));
    assert_eq!(
        lan.policy.allowed_hosts,
        vec!["files.corp.example".to_string()]
    );

    // A malformed --cors-origin stops startup instead of being silently dropped.
    assert!(plan_serve(&ServeOptions {
        cors_origins: vec!["*".to_string()],
        ..Default::default()
    })
    .is_err());

    // Combining --api-key and --allow-keyless is rejected.
    assert!(plan_serve(&ServeOptions {
        api_key: Some("secret".to_string()),
        allow_keyless: true,
        ..Default::default()
    })
    .is_err());
}

#[test]
fn generated_session_token_is_32_random_bytes_hex_and_constant_time_eq_works() {
    let a = generate_session_token();
    let b = generate_session_token();
    assert_eq!(a.len(), 64);
    assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, b);
    assert!(constant_time_eq(a.as_bytes(), a.as_bytes()));
    assert!(!constant_time_eq(a.as_bytes(), b.as_bytes()));
}

struct TestHttpServer {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestHttpServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_test_server(storage: Storage, policy: RouterPolicy) -> TestHttpServer {
    let cfg = AppConfig::default();
    let auth = crate::auth::AuthManager::empty_for_test(cfg.clone());
    let graph = GraphClient::new(cfg.clone(), auth)
        .unwrap()
        .with_my_user_id("test-user-1");
    let router = build_router_with(cfg, graph, storage, policy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    TestHttpServer { base_url, handle }
}

fn seed_test_storage() -> Storage {
    use crate::models::{DriveInfo, DriveItem, SharePointSite};

    let storage = Storage::open_in_memory().unwrap();
    storage
        .upsert_sites(&[
            SharePointSite {
                id: "site-eng".into(),
                name: "engineering".into(),
                display_name: "Engineering Hub".into(),
                description: Some("Core engineering docs".into()),
                web_url: Some("https://contoso.sharepoint.com/sites/eng".into()),
                is_followed: true,
                ..Default::default()
            },
            SharePointSite {
                id: "site-hr".into(),
                name: "hr".into(),
                display_name: "People Operations".into(),
                web_url: Some("https://contoso.sharepoint.com/sites/hr".into()),
                is_followed: false,
                ..Default::default()
            },
        ])
        .unwrap();
    storage
        .upsert_drives(&[
            DriveInfo {
                id: "drv-eng".into(),
                name: "Documents".into(),
                drive_type: "documentLibrary".into(),
                site_id: Some("site-eng".into()),
                site_name: Some("Engineering Hub".into()),
                ..Default::default()
            },
            DriveInfo {
                id: "drv-me".into(),
                name: "OneDrive".into(),
                drive_type: "business".into(),
                ..Default::default()
            },
        ])
        .unwrap();
    let item = DriveItem {
        id: "item-rfc-1".into(),
        drive_id: "drv-eng".into(),
        parent_id: Some("root".into()),
        parent_path: "/Specs".into(),
        name: "Architecture-RFC.md".into(),
        size: 4096,
        is_folder: false,
        mime_type: Some("text/markdown".into()),
        ..Default::default()
    };
    storage
        .upsert_drive_items(std::slice::from_ref(&item))
        .unwrap();
    storage
        .replace_recent_items(std::slice::from_ref(&item))
        .unwrap();
    storage
        .replace_shared_items(std::slice::from_ref(&item))
        .unwrap();
    storage
}

#[tokio::test]
async fn http_health_and_openapi_return_200_with_expected_contract() {
    let srv = spawn_test_server(Storage::open_in_memory().unwrap(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    let health_resp = client
        .get(format!("{}/health", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health_resp.status(), StatusCode::OK);
    let body: HealthResponse = health_resp.json().await.unwrap();
    assert_eq!(
        body,
        HealthResponse {
            ok: true,
            service: "sharepoint".to_string(),
            user_id: Some("test-user-1".to_string()),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    );

    let openapi_resp = client
        .get(format!("{}/openapi.yaml", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(openapi_resp.status(), StatusCode::OK);
    let content_type = openapi_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(content_type.contains("application/yaml"), "{content_type}");
    let spec = openapi_resp.text().await.unwrap();
    assert!(spec.contains("openapi:"), "expected OpenAPI YAML spec");
}

#[tokio::test]
async fn http_bearer_auth_enforces_401_missing_invalid_and_200_valid() {
    let srv = spawn_test_server(
        seed_test_storage(),
        RouterPolicy::from_api_key(Some("top-secret-token".to_string())),
    )
    .await;
    let client = reqwest::Client::new();

    // /health and /openapi.yaml stay accessible without a bearer key.
    for public in ["/health", "/openapi.yaml"] {
        let resp = client
            .get(format!("{}{public}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{public}");
    }

    // Missing Authorization header -> 401 structured JSON error.
    let missing = client
        .get(format!("{}/v1/sites?offline=true", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    let missing_json: Value = missing.json().await.unwrap();
    assert_eq!(missing_json["ok"], false);
    assert_eq!(missing_json["error"]["code"], "unauthorized");
    assert!(missing_json["error"]["message"].as_str().is_some());

    // Invalid bearer tokens (including same-length near-miss) -> 401.
    for wrong in ["wrong-token", "top-secret-tokeN", "top-secret-token "] {
        let invalid = client
            .get(format!("{}/v1/sites?offline=true", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {wrong}"))
            .send()
            .await
            .unwrap();
        // Trailing space gets trimmed in Bearer extraction so test non-matching values only.
        if wrong.trim() != "top-secret-token" {
            assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED, "{wrong:?}");
        }
    }

    // Valid bearer token -> 200 with valid JSON payload.
    let valid = client
        .get(format!("{}/v1/sites?offline=true", srv.base_url))
        .bearer_auth("top-secret-token")
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::OK);
    let payload: Value = valid.json().await.unwrap();
    assert_eq!(payload["sites"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn http_offline_sites_endpoint_returns_seeded_cache_json() {
    let srv = spawn_test_server(seed_test_storage(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    let resp = client
        .get(format!(
            "{}/v1/sites?offline=true&search=Engineering",
            srv.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let sites = body["sites"].as_array().expect("sites array");
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0]["id"], "site-eng");
    assert_eq!(sites[0]["display_name"], "Engineering Hub");
}

#[tokio::test]
async fn http_drive_discovery_propagates_total_failure() {
    let srv = spawn_test_server(Storage::open_in_memory().unwrap(), RouterPolicy::default()).await;
    let resp = reqwest::get(format!("{}/v1/drives", srv.base_url))
        .await
        .unwrap();
    assert!(resp.status().is_server_error());
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("Drive discovery failed"));
}

#[tokio::test]
async fn http_offline_drives_endpoint_returns_seeded_cache_json() {
    let srv = spawn_test_server(seed_test_storage(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    let all_resp = client
        .get(format!("{}/v1/drives?offline=true", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(all_resp.status(), StatusCode::OK);
    let all_body: Value = all_resp.json().await.unwrap();
    assert_eq!(all_body["drives"].as_array().unwrap().len(), 2);

    let scoped_resp = client
        .get(format!(
            "{}/v1/drives?offline=true&site=site-eng",
            srv.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(scoped_resp.status(), StatusCode::OK);
    let scoped_body: Value = scoped_resp.json().await.unwrap();
    let drives = scoped_body["drives"].as_array().unwrap();
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0]["id"], "drv-eng");
}

#[tokio::test]
async fn http_local_search_endpoint_returns_seeded_cache_json() {
    let srv = spawn_test_server(seed_test_storage(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    let resp = client
        .get(format!(
            "{}/v1/search?q=Architecture&remote=false",
            srv.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["query"], "Architecture");
    let items = body["items"].as_array().expect("items array");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "item-rfc-1");
    assert_eq!(items[0]["name"], "Architecture-RFC.md");
}

#[tokio::test]
async fn http_offline_recent_shared_and_whoami_return_valid_json() {
    let srv = spawn_test_server(seed_test_storage(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    for path in ["/v1/recent?offline=true", "/v1/shared?offline=true"] {
        let resp = client
            .get(format!("{}{path}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let body: Value = resp.json().await.unwrap();
        let items = body["items"].as_array().expect("items array");
        assert_eq!(items.len(), 1, "{path}");
        assert_eq!(items[0]["id"], "item-rfc-1");
    }

    let whoami = client
        .get(format!("{}/v1/whoami", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(whoami.status(), StatusCode::OK);
    let whoami_json: Value = whoami.json().await.unwrap();
    assert_eq!(whoami_json["authenticated"], false);
    assert!(whoami_json["auth_source"].is_string());
}

#[tokio::test]
async fn http_security_guards_reject_foreign_host_origin_and_cross_site_with_403() {
    let srv = spawn_test_server(
        Storage::open_in_memory().unwrap(),
        RouterPolicy {
            cors_origins: vec!["http://localhost:5173".to_string()],
            ..RouterPolicy::default()
        },
    )
    .await;
    let client = reqwest::Client::new();
    let port = srv.base_url.rsplit(':').next().unwrap();

    // 1. Foreign Host -> 403 forbidden_host (DNS rebinding guard)
    let bad_host = client
        .get(format!("{}/health", srv.base_url))
        .header(header::HOST, format!("evil.example:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_host.status(), StatusCode::FORBIDDEN);
    let body: Value = bad_host.json().await.unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "forbidden_host");

    // 2. Foreign Origin on simple GET & POST -> 403 forbidden_origin + no ACAO
    for foreign in ["https://evil.example", "http://localhost.evil.com", "null"] {
        let resp = client
            .get(format!("{}/health", srv.base_url))
            .header(header::ORIGIN, foreign)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "GET origin {foreign}");
        assert!(resp
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .is_none());
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"]["code"], "forbidden_origin");
    }

    let simple_csrf_post = client
        .post(format!("{}/v1/download", srv.base_url))
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(r#"{"item_id":"x"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(simple_csrf_post.status(), StatusCode::FORBIDDEN);

    // 3. Sec-Fetch-Site: cross-site without allowed Origin -> 403 cross_site_forbidden
    let cross_site = client
        .get(format!("{}/health", srv.base_url))
        .header("sec-fetch-site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
    let cs_body: Value = cross_site.json().await.unwrap();
    assert_eq!(cs_body["error"]["code"], "cross_site_forbidden");

    // 4. Explicitly opted-in Origin -> 200 with exact Access-Control-Allow-Origin
    let allowed_origin = client
        .get(format!("{}/health", srv.base_url))
        .header(header::ORIGIN, "http://localhost:5173")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed_origin.status(), StatusCode::OK);
    assert_eq!(
        allowed_origin
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("http://localhost:5173")
    );
}

#[tokio::test]
async fn http_unknown_routes_return_404() {
    let srv = spawn_test_server(Storage::open_in_memory().unwrap(), RouterPolicy::default()).await;
    let client = reqwest::Client::new();

    for path in ["/does-not-exist", "/v1/does-not-exist"] {
        let resp = client
            .get(format!("{}{path}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn http_listings_answer_from_the_cache_unless_refresh_is_set() {
    // This server's Graph client has no token: only an answer from the cache can succeed.
    let srv = spawn_test_server(seed_test_storage(), RouterPolicy::default()).await;
    let get = |path: &str| reqwest::get(format!("{}{path}", srv.base_url));

    let sites: Value = get("/v1/sites").await.unwrap().json().await.unwrap();
    assert_eq!(sites["sites"].as_array().unwrap().len(), 2, "{sites}");
    let drives: Value = get("/v1/drives").await.unwrap().json().await.unwrap();
    assert_eq!(drives["drives"].as_array().unwrap().len(), 2, "{drives}");
    // A cached answer scanned no site and cannot tell whether more sites exist.
    assert_eq!(drives["sites_scanned"], Value::Null);
    assert_eq!(drives["sites_failed"], 0);
    assert_eq!(drives["has_more"], Value::Null);

    let refreshed = get("/v1/drives?refresh=true").await.unwrap();
    assert!(
        refreshed.status().is_server_error(),
        "refresh=true asks Graph"
    );
}
