use bitefoundry_auth::write_atomic_0600;

use super::*;

pub(crate) static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct EnvVarGuard {
    saved: Vec<(&'static str, Option<String>)>,
}

impl EnvVarGuard {
    pub(crate) fn set(vars: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len());
        for &(key, val) in vars {
            saved.push((key, std::env::var(key).ok()));
            match val {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
        Self { saved }
    }

    pub(crate) fn clear_auth_env() -> Self {
        Self::set(&[
            ("SHAREPOINT_PERSONA", None),
            ("SHAREPOINT_CONFIG_DIR", None),
            ("SHAREPOINT_DATA_DIR", None),
            ("SHAREPOINT_CLIENT_ID", None),
            ("SHAREPOINT_TENANT_ID", None),
            ("SHAREPOINT_CLIENT_SECRET", None),
            ("SHAREPOINT_GRAPH_BASE_URL", None),
            ("SHAREPOINT_AUTH_BASE_URL", None),
            ("SHAREPOINT_GITHUB_REPO", None),
            ("SHAREPOINT_TOKEN_FILE", None),
            ("SHAREPOINT_TOKEN_REFRESH_CMD", None),
            ("SHAREPOINT_TOKEN_REFRESH_MINS", None),
            ("SHAREPOINT_SHARE_M365_AUTH", None),
            ("SHAREPOINT_CLI_CACHE_SECS", None),
            ("SHAREPOINT_AUTO_DAEMON", None),
            ("SHAREPOINT_IMAGE_PROTOCOL", None),
            ("SHAREPOINT_RENDER_MARKUP", None),
            ("SHAREPOINT_ACCESS_TOKEN", None),
            ("SHAREPOINT_DISABLE_KEYRING", None),
            ("SHAREPOINT_NO_BROWSER", None),
            ("SHAREPOINT_TOKEN_ORIGIN", None),
            ("ONEDRIVE_CONFIG_DIR", None),
            ("ONEDRIVE_DATA_DIR", None),
            ("ONEDRIVE_CLIENT_ID", None),
            ("ONEDRIVE_TENANT_ID", None),
            ("ONEDRIVE_GRAPH_BASE_URL", None),
            ("ONEDRIVE_AUTH_BASE_URL", None),
            ("ONEDRIVE_TOKEN_FILE", None),
            ("ONEDRIVE_TOKEN_REFRESH_CMD", None),
            ("ONEDRIVE_TOKEN_REFRESH_MINS", None),
            ("ONEDRIVE_SHARE_M365_AUTH", None),
            ("ONEDRIVE_CLI_CACHE_SECS", None),
            ("ONEDRIVE_AUTO_DAEMON", None),
            ("ONEDRIVE_IMAGE_PROTOCOL", None),
            ("ONEDRIVE_RENDER_MARKUP", None),
            ("ONEDRIVE_ACCESS_TOKEN", None),
            ("TEAMS_CONFIG_DIR", None),
            ("TEAMS_DATA_DIR", None),
            ("TEAMS_CLIENT_ID", None),
            ("TEAMS_TENANT_ID", None),
            ("TEAMS_IMAGE_PROTOCOL", None),
            ("TEAMS_TOKEN_FILE", None),
            ("TEAMS_NO_BROWSER", None),
            ("TEAMS_ACCESS_TOKEN", None),
            ("AZURE_CLIENT_ID", None),
            ("AZURE_TENANT_ID", None),
            ("AZURE_CLIENT_SECRET", None),
        ])
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        for (key, orig) in self.saved.drain(..) {
            match orig {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

use tempfile::tempdir;

#[test]
fn test_persona_detection_env_and_argv0() {
    assert_eq!(
        Persona::detect_from(None, Some("sharepoint")),
        Persona::SharePoint
    );
    assert_eq!(
        Persona::detect_from(None, Some("/usr/local/bin/sp")),
        Persona::SharePoint
    );
    assert_eq!(
        Persona::detect_from(None, Some("onedrive.exe")),
        Persona::OneDrive
    );
    assert_eq!(
        Persona::detect_from(None, Some("C:\\bin\\od.exe")),
        Persona::OneDrive
    );
    assert_eq!(
        Persona::detect_from(None, Some("bin/od.js")),
        Persona::OneDrive
    );
    assert_eq!(
        Persona::detect_from(None, Some("/usr/local/bin/bitefoundry-onedrive")),
        Persona::OneDrive
    );
    assert_eq!(
        Persona::detect_from(Some("sharepoint"), Some("BITEFOUNDRY-ONEDRIVE.EXE")),
        Persona::OneDrive
    );
    assert_eq!(Persona::OneDrive.as_str(), "onedrive");
    assert_eq!(
        Persona::detect_from(Some("onedrive"), Some("sharepoint.exe")),
        Persona::OneDrive
    );
    assert_eq!(
        Persona::detect_from(Some("sharepoint"), Some("onedrive.exe")),
        Persona::SharePoint
    );
}

#[test]
fn test_config_roundtrip_and_defaults() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");

    let mut cfg = AppConfig::default();
    assert_eq!(DEFAULT_SERVE_PORT, 8790);
    assert_eq!(APP_DIR_NAME, "sharepoint-cli");
    assert_eq!(DEFAULT_GITHUB_REPO, "BiteFoundry/sharepoint");
    assert!(cfg
        .effective_scopes()
        .iter()
        .any(|s| s == "Files.ReadWrite.All"));
    assert!(cfg
        .effective_scopes()
        .iter()
        .any(|s| s == "Sites.ReadWrite.All"));

    cfg.theme = ThemePreset::Light;
    cfg.density = DensityMode::Compact;
    cfg.pinned_sites = vec!["site-1".into()];
    cfg.save_to(&path).unwrap();

    let loaded = AppConfig::load_from(&path).unwrap();
    assert_eq!(loaded.theme, ThemePreset::Light);
    assert_eq!(loaded.density, DensityMode::Compact);
    assert_eq!(loaded.pinned_sites, vec!["site-1".to_string()]);
}

fn read_table(path: &Path) -> toml::Table {
    toml::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn persist_keys_does_not_bake_env_overrides() {
    let _env_lock = TEST_ENV_LOCK.lock().await;
    let _clean = EnvVarGuard::clear_auth_env();
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        format!("graph_base_url = \"{DEFAULT_GRAPH_BASE_URL}\"\nnotify = true\n"),
    )
    .unwrap();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let _env = EnvVarGuard::set(&[
        ("SHAREPOINT_CONFIG_DIR", Some(dir_str.as_str())),
        (
            "SHAREPOINT_GRAPH_BASE_URL",
            Some("http://127.0.0.1:9/mock/v1.0"),
        ),
        ("SHAREPOINT_CLIENT_ID", Some("client-id-from-env")),
        ("SHAREPOINT_IMAGE_PROTOCOL", Some("sixel")),
    ]);

    // This run sees the environment's values...
    let loaded = AppConfig::load();
    assert_eq!(loaded.graph_base_url, "http://127.0.0.1:9/mock/v1.0");
    assert_eq!(loaded.client_id, "client-id-from-env");
    assert_eq!(loaded.image_protocol, ImageProtocolPreference::Sixel);

    // ...and saving one setting writes that setting only.
    persist_config_keys(&[("notify", toml::Value::Boolean(false))]).unwrap();
    let table = read_table(&path);
    assert_eq!(
        table["graph_base_url"].as_str(),
        Some(DEFAULT_GRAPH_BASE_URL)
    );
    assert_eq!(table["notify"].as_bool(), Some(false));
    assert_eq!(table.len(), 2, "no other key may appear: {table:?}");

    // The whole-struct save is what used to bake them in.
    let baked = dir.path().join("baked.toml");
    loaded.save_to(&baked).unwrap();
    assert_eq!(
        read_table(&baked)["graph_base_url"].as_str(),
        Some("http://127.0.0.1:9/mock/v1.0")
    );
}

#[test]
fn persist_keys_preserves_unrelated_and_unknown_keys() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "theme = \"light\"\npinned_sites = [\"site-1\"]\nfuture_setting = \"keep me\"\n\n[future_table]\nanswer = 42\n",
    )
    .unwrap();

    persist_keys(
        &path,
        &[
            (
                "density",
                toml::Value::try_from(DensityMode::Compact).unwrap(),
            ),
            ("theme", toml::Value::try_from(ThemePreset::Dark).unwrap()),
        ],
    )
    .unwrap();

    let table = read_table(&path);
    assert_eq!(table["future_setting"].as_str(), Some("keep me"));
    assert_eq!(table["future_table"]["answer"].as_integer(), Some(42));
    assert_eq!(table["pinned_sites"].as_array().map(Vec::len), Some(1));
    let loaded = AppConfig::load_from(&path).unwrap();
    assert_eq!(loaded.density, DensityMode::Compact);
    assert_eq!(
        loaded.theme,
        ThemePreset::Dark,
        "an existing key takes the new value"
    );
    assert_eq!(loaded.pinned_sites, vec!["site-1".to_string()]);

    // No updates, no write.
    let before = fs::read(&path).unwrap();
    persist_keys(&path, &[]).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn persist_keys_creates_minimal_file_when_missing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("not-yet").join("config.toml");
    persist_keys(&path, &[("notify", toml::Value::Boolean(false))]).unwrap();

    let table = read_table(&path);
    assert_eq!(table.len(), 1, "{table:?}");
    // Everything else comes from the defaults at load time.
    let loaded = AppConfig::load_from(&path).unwrap();
    assert!(!loaded.notify);
    assert!(loaded.show_nav_rail);
    assert_eq!(loaded.active_poll_ms, 10_000);
}

#[test]
fn persist_keys_refuses_to_clobber_unparsable_file() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let broken = "notify = = true\n# half-edited by hand\n";
    fs::write(&path, broken).unwrap();

    let err = persist_keys(&path, &[("notify", toml::Value::Boolean(false))])
        .expect_err("a file that does not parse must not be replaced");
    assert!(format!("{err:#}").contains("does not parse"), "{err:#}");
    assert_eq!(fs::read_to_string(&path).unwrap(), broken);
}

#[test]
fn test_config_render_markup_default_and_roundtrip() {
    let dir = tempdir().unwrap();
    let legacy_path = dir.path().join("legacy.toml");
    // Legacy config missing `render_markup` must default to `true`.
    fs::write(&legacy_path, "notify = false\ninline_images = true\n").unwrap();
    let legacy = AppConfig::load_from(&legacy_path).unwrap();
    assert!(!legacy.notify);
    assert!(legacy.render_markup);

    // Explicit `false` round-trips cleanly.
    let path = dir.path().join("config.toml");
    let mut cfg = AppConfig::default();
    assert!(cfg.render_markup);
    cfg.render_markup = false;
    cfg.save_to(&path).unwrap();

    let loaded = AppConfig::load_from(&path).unwrap();
    assert!(!loaded.render_markup);
}

#[cfg(unix)]
fn try_symlink_file(original: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(original, link).is_ok()
}

#[cfg(windows)]
fn try_symlink_file(original: &Path, link: &Path) -> bool {
    match std::os::windows::fs::symlink_file(original, link) {
        Ok(()) => true,
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || err.raw_os_error() == Some(1314) =>
        {
            false
        }
        Err(err) => panic!("unexpected symlink_file error: {err}"),
    }
}

#[cfg(unix)]
fn try_symlink_dir(original: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(original, link).is_ok()
}

#[cfg(windows)]
fn try_symlink_dir(original: &Path, link: &Path) -> bool {
    match std::os::windows::fs::symlink_dir(original, link) {
        Ok(()) => true,
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || err.raw_os_error() == Some(1314) =>
        {
            false
        }
        Err(err) => panic!("unexpected symlink_dir error: {err}"),
    }
}

#[test]
fn test_canonicalize_existing_ancestor_preserves_missing_tail() {
    let dir = tempdir().unwrap();
    let canonical_root = fs::canonicalize(dir.path()).unwrap();
    let missing = dir.path().join("alpha").join("beta").join("config.toml");
    assert_eq!(
        canonicalize_existing_ancestor(&missing),
        canonical_root
            .join("alpha")
            .join("beta")
            .join("config.toml")
    );

    let real_sub = dir.path().join("real_sub");
    fs::create_dir_all(&real_sub).unwrap();
    let link_sub = dir.path().join("link_sub");
    if try_symlink_dir(&real_sub, &link_sub) {
        let through_link = link_sub.join("future").join("profile");
        assert_eq!(
            canonicalize_existing_ancestor(&through_link),
            fs::canonicalize(&real_sub)
                .unwrap()
                .join("future")
                .join("profile")
        );
    }
}

#[tokio::test]
async fn test_env_dir_overrides_expand_tilde() {
    let _env_lock = TEST_ENV_LOCK.lock().await;
    let _clean = EnvVarGuard::clear_auth_env();
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let _env = EnvVarGuard::set(&[
        ("SHAREPOINT_CONFIG_DIR", Some("~/sp-custom-cfg")),
        ("SHAREPOINT_DATA_DIR", Some("~/sp-custom-data")),
        ("TEAMS_CONFIG_DIR", Some("~/teams-custom-cfg")),
    ]);
    assert_eq!(config_dir(), home.join("sp-custom-cfg"));
    assert_eq!(data_dir(), home.join("sp-custom-data"));
    assert_eq!(
        legacy_teams_config_dir(),
        Some(home.join("teams-custom-cfg"))
    );
}

#[test]
fn test_write_atomic_symlink_hardening() {
    let dir = tempdir().unwrap();
    let dotfiles_dir = dir.path().join("dotfiles");
    fs::create_dir_all(&dotfiles_dir).unwrap();

    let real_cfg = dotfiles_dir.join("config.toml");
    fs::write(&real_cfg, b"notify = true\n").unwrap();
    let cfg_link = dir.path().join("config.toml");

    if try_symlink_file(&real_cfg, &cfg_link) {
        // Non-secret write follows symlink, updates target atomically, and preserves symlink.
        write_atomic_config(&cfg_link, b"notify = false\n").unwrap();
        assert!(
            fs::symlink_metadata(&cfg_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "dotfiles symlink must be preserved"
        );
        assert_eq!(fs::read(&real_cfg).unwrap(), b"notify = false\n");

        // Secret write (0600) must refuse symlink destination.
        let real_cred = dotfiles_dir.join("credentials.json");
        fs::write(&real_cred, b"{\"old\":true}").unwrap();
        let cred_link = dir.path().join("credentials.json");
        assert!(try_symlink_file(&real_cred, &cred_link));
        let err = write_atomic_0600(&cred_link, b"{\"new\":true}").unwrap_err();
        assert!(
            format!("{err:#}").contains("Refusing to write sensitive file through symlink"),
            "unexpected error: {err:#}"
        );
        assert_eq!(fs::read(&real_cred).unwrap(), b"{\"old\":true}");

        // Dangling symlink must fail even for non-secret files.
        let missing_target = dotfiles_dir.join("missing.toml");
        let dangling_link = dir.path().join("dangling.toml");
        assert!(try_symlink_file(&missing_target, &dangling_link));
        let err = write_atomic_config(&dangling_link, b"notify = true\n").unwrap_err();
        assert!(
            format!("{err:#}").contains("broken symlink"),
            "unexpected error: {err:#}"
        );
    }

    // Directory target must be refused (directly and via symlink).
    let target_dir = dir.path().join("a_dir");
    fs::create_dir_all(&target_dir).unwrap();
    assert!(write_atomic_config(&target_dir, b"x").is_err());

    let dir_link = dir.path().join("dir_link");
    if try_symlink_dir(&target_dir, &dir_link) {
        let err = write_atomic_config(&dir_link, b"x").unwrap_err();
        assert!(
            format!("{err:#}").contains("directory"),
            "unexpected error: {err:#}"
        );
    }
}

#[tokio::test]
async fn a_broken_config_warning_names_neither_its_path_nor_its_text() {
    let _env_lock = TEST_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("config.toml"),
        "token_refresh_cmd = = \"secret-cmd\"\n",
    )
    .unwrap();
    let dir_str = dir.path().to_string_lossy().into_owned();
    let _env = EnvVarGuard::set(&[("SHAREPOINT_CONFIG_DIR", Some(dir_str.as_str()))]);

    let warning = AppConfig::load().load_warning.unwrap();
    assert!(warning.contains("line 1, column"), "{warning}");
    assert!(
        !warning.contains(&dir_str) && !warning.contains("secret-cmd"),
        "{warning}"
    );
}
