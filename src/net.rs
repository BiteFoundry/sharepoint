//! Outbound TLS trust backed by [`bitefoundry_runtime::tls`].
//!
//! Every HTTPS client trusts the OS store and bundled Mozilla roots (via reqwest features),
//! plus any extra PEM CA bundles configured via `SHAREPOINT_EXTRA_CA_PEM` /
//! `ONEDRIVE_EXTRA_CA_PEM` (file path or inline PEM; required if set) and shared ambient
//! `SSL_CERT_FILE` / `NODE_EXTRA_CA_CERTS` (best-effort file paths). Nothing here writes to
//! stdout so `sharepoint mcp` stdio JSON-RPC framing stays intact.

use std::sync::Arc;

use anyhow::Result;
use bitefoundry_runtime::tls::{self, CaReport, ExtraCaConfig};

/// Primary app-specific environment variable named in TLS trust recovery hints.
pub const PRIMARY_EXTRA_CA_ENV: &str = "SHAREPOINT_EXTRA_CA_PEM";

/// Shared extra-CA configuration honouring `SHAREPOINT_EXTRA_CA_PEM`,
/// `ONEDRIVE_EXTRA_CA_PEM`, `SSL_CERT_FILE`, and `NODE_EXTRA_CA_CERTS`.
pub fn extra_ca_config() -> ExtraCaConfig {
    ExtraCaConfig::with_app_env_vars([PRIMARY_EXTRA_CA_ENV, "ONEDRIVE_EXTRA_CA_PEM"])
}

/// Inspects configured extra CA sources in precedence order.
pub fn inspect_ca_sources() -> Result<Vec<CaReport>> {
    tls::inspect_extra_cas(&extra_ca_config())
}

/// Adds any configured extra root CAs to a `reqwest::ClientBuilder`.
/// The OS and bundled roots come from `reqwest`'s `rustls-tls` + `rustls-tls-native-roots` features.
pub fn apply_tls_roots(builder: reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder> {
    tls::apply_extra_ca_to_builder(builder, &extra_ca_config())
}

/// Builds a `rustls::ClientConfig` for the realtime WebSocket when extra CAs are configured;
/// returns `None` when none are set so `tokio-tungstenite` uses its default OS + bundled roots.
pub fn websocket_tls_config() -> Result<Option<Arc<rustls::ClientConfig>>> {
    let cfg = extra_ca_config();
    if tls::load_extra_cas(&cfg)?.is_empty() {
        return Ok(None);
    }
    Ok(Some(Arc::new(tls::websocket_tls_config(&cfg)?)))
}

/// Attaches an actionable recovery hint when `err` is caused by an untrusted certificate issuer,
/// keeping the original error chain intact underneath.
pub fn annotate_tls_error(err: anyhow::Error) -> anyhow::Error {
    tls::annotate_tls_error(err, PRIMARY_EXTRA_CA_ENV)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/test-ca.pem");

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn extra_ca_loads_bundle_inline_pem_and_deduplicates_paths() {
        let cfg = extra_ca_config();
        let loaded = tls::load_extra_cas_with(
            &cfg,
            lookup(&[
                ("SHAREPOINT_EXTRA_CA_PEM", FIXTURE),
                ("ONEDRIVE_EXTRA_CA_PEM", FIXTURE),
                ("SSL_CERT_FILE", FIXTURE),
            ]),
        )
        .unwrap();
        assert_eq!(loaded.cert_count(), 2);
        assert_eq!(loaded.reports.len(), 1);
        assert_eq!(loaded.reports[0].env_var, "SHAREPOINT_EXTRA_CA_PEM");
        assert!(loaded.warnings.is_empty());

        loaded
            .apply_to_builder(reqwest::Client::builder())
            .unwrap()
            .build()
            .expect("client trusting bundle builds");

        let inline = std::fs::read_to_string(FIXTURE).unwrap();
        let (builder, reports) =
            tls::client_builder_with(&cfg, lookup(&[("SHAREPOINT_EXTRA_CA_PEM", &inline)]))
                .unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].source, "inline PEM");
        assert_eq!(reports[0].loaded_certs, 2);
        builder.build().unwrap();
    }

    #[test]
    fn bad_or_missing_app_var_errors_without_leaking_contents() {
        let cfg = extra_ca_config();
        let dir = tempfile::tempdir().unwrap();
        let garbage = dir.path().join("garbage.pem");
        std::fs::write(&garbage, "not a certificate\n").unwrap();
        let bad_body = dir.path().join("bad-body.pem");
        std::fs::write(
            &bad_body,
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();

        for var in ["SHAREPOINT_EXTRA_CA_PEM", "ONEDRIVE_EXTRA_CA_PEM"] {
            for path in [
                garbage.to_str().unwrap(),
                bad_body.to_str().unwrap(),
                "/no/such/ca.pem",
            ] {
                let err = tls::load_extra_cas_with(&cfg, lookup(&[(var, path)]))
                    .unwrap_err()
                    .to_string();
                assert!(err.contains(var) && err.contains(path), "{err}");
                assert!(!err.contains("AAAA"), "file contents never appear: {err}");
            }
        }
    }

    #[test]
    fn missing_ambient_var_warns_while_valid_bundle_loads() {
        let cfg = extra_ca_config();
        let loaded = tls::load_extra_cas_with(
            &cfg,
            lookup(&[
                ("SSL_CERT_FILE", "/no/such/ssl.pem"),
                ("NODE_EXTRA_CA_CERTS", FIXTURE),
            ]),
        )
        .unwrap();
        assert_eq!(loaded.cert_count(), 2, "readable bundle still loads");
        assert_eq!(loaded.warnings.len(), 1);
        assert!(
            loaded.warnings[0].contains("SSL_CERT_FILE")
                && loaded.warnings[0].contains("/no/such/ssl.pem"),
            "{:?}",
            loaded.warnings
        );
    }

    #[test]
    fn websocket_tls_config_builds_with_fixture() {
        let cfg = extra_ca_config();
        let _ws =
            tls::websocket_tls_config_with(&cfg, lookup(&[("SHAREPOINT_EXTRA_CA_PEM", FIXTURE)]))
                .unwrap();
    }

    #[test]
    fn unknown_issuer_is_detected_and_hinted() {
        let tls_err = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let err = anyhow::Error::new(tls_err)
            .context("error sending request")
            .context("Graph HTTP request failed (GET https://graph.microsoft.com/v1.0/me)");
        let annotated = annotate_tls_error(err);
        let text = format!("{annotated:#}");
        assert!(text.contains(tls::TLS_UNTRUSTED_MARKER), "{text}");
        assert!(text.contains(PRIMARY_EXTRA_CA_ENV), "{text}");
        assert!(
            text.contains("Graph HTTP request failed"),
            "original message stays: {text}"
        );
        assert!(
            annotated.downcast_ref::<rustls::Error>().is_some(),
            "error chain is preserved"
        );

        let io = std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        );
        let wrapped = annotate_tls_error(anyhow::Error::new(io).context("connect"));
        assert!(format!("{wrapped:#}").contains(tls::TLS_UNTRUSTED_MARKER));

        let other = anyhow::anyhow!("connection refused").context("Graph HTTP request failed");
        let before = format!("{other:#}");
        assert_eq!(format!("{:#}", annotate_tls_error(other)), before);
        let expired = anyhow::Error::new(rustls::Error::InvalidCertificate(
            rustls::CertificateError::Expired,
        ));
        assert!(!format!("{:#}", annotate_tls_error(expired)).contains(tls::TLS_UNTRUSTED_MARKER));
    }
}
