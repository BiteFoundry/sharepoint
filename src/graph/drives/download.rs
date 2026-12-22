use std::{path::Path, time::Duration};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::StreamExt;
use rand::Rng;
use reqwest::StatusCode;
use tokio::io::AsyncWriteExt;

use crate::{
    graph::{
        client::{parse_retry_after_secs, MAX_THROTTLE_RETRIES},
        media::{create_unique_file, guess_mime_type},
        GraphClient,
    },
    models::DownloadedFile,
};

async fn flush_download(
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    dest_path: &Path,
) -> Result<()> {
    if let Err(err) = writer.flush().await {
        drop(writer);
        let _ = tokio::fs::remove_file(dest_path).await;
        return Err(err).context("Failed to flush downloaded file");
    }
    Ok(())
}

impl GraphClient {
    // -----------------------------------------------------------------------
    // Downloads (with explicit redirect Authorization header stripping!)
    // -----------------------------------------------------------------------

    /// Sends one download hop and returns its response once the headers have arrived.
    ///
    /// `build` creates the request afresh for each attempt; this helper never adds a
    /// token itself (pre-authenticated and redirect URLs must not carry one). Retries
    /// happen only here, before any body byte is read: up to `MAX_THROTTLE_RETRIES` on
    /// 429/502/503/504 honouring `Retry-After`, and once on a connect error or timeout.
    async fn send_download_hop<F>(&self, what: &str, build: F) -> Result<reqwest::Response>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        let header_timeout = self.download_header_timeout();
        let mut throttle_attempt = 0usize;
        let mut transport_retried = false;
        loop {
            let failure = match tokio::time::timeout(header_timeout, build().send()).await {
                Ok(Ok(resp)) => {
                    if matches!(
                        resp.status(),
                        StatusCode::TOO_MANY_REQUESTS
                            | StatusCode::SERVICE_UNAVAILABLE
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::GATEWAY_TIMEOUT
                    ) && throttle_attempt < MAX_THROTTLE_RETRIES
                    {
                        let delay_secs = parse_retry_after_secs(resp.headers(), throttle_attempt);
                        throttle_attempt += 1;
                        let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                        tokio::time::sleep(
                            Duration::from_secs(delay_secs) + Duration::from_millis(jitter_ms),
                        )
                        .await;
                        continue;
                    }
                    return Ok(resp);
                }
                Ok(Err(err)) => {
                    let retryable = err.is_connect() || err.is_timeout();
                    let err = anyhow::Error::new(err).context(what.to_string());
                    (crate::net::annotate_tls_error(err), retryable)
                }
                Err(_elapsed) => (
                    anyhow!("{what}: no response within {:.0?}", header_timeout),
                    true,
                ),
            };
            let (err, retryable) = failure;
            if retryable && !transport_retried {
                transport_retried = true;
                let jitter_ms: u64 = rand::thread_rng().gen_range(0..=250);
                tokio::time::sleep(Duration::from_millis(100 + jitter_ms)).await;
                continue;
            }
            return Err(err);
        }
    }

    async fn fetch_content_response(
        &self,
        drive_id: &str,
        item_id: &str,
        download_url: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut preauth_failure: Option<String> = None;
        if let Some(preauth_url) = download_url.map(str::trim).filter(|s| !s.is_empty()) {
            // Pre-authenticated `@microsoft.graph.downloadUrl`: never attach Bearer auth!
            let client = self.http_download()?;
            match self
                .send_download_hop("Failed to fetch pre-authenticated download URL", || {
                    client.get(preauth_url)
                })
                .await
            {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                // Expired pre-authenticated URL (401/403/410, ...): fall through to `/content`.
                Ok(resp) => {
                    preauth_failure = Some(format!("it answered {}", resp.status()));
                }
                // Unreachable or stalled: `/content` may still work, so fall through as well.
                Err(err) => preauth_failure = Some(format!("{err:#}")),
            }
        }

        match self.fetch_content_via_graph(drive_id, item_id).await {
            Ok(resp) => Ok(resp),
            Err(err) => match preauth_failure {
                Some(first) => Err(err.context(format!(
                    "Download failed on both routes; the pre-authenticated download URL had failed first ({first})"
                ))),
                None => Err(err),
            },
        }
    }

    /// `GET /drives/{drive}/items/{item}/content` with Bearer auth, then the redirect it
    /// answers with (fetched without the token).
    async fn fetch_content_via_graph(
        &self,
        drive_id: &str,
        item_id: &str,
    ) -> Result<reqwest::Response> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let content_url =
            self.resolve_url(&format!("/drives/{enc_drive}/items/{enc_item}/content"));

        let no_redirect = self.http_no_redirect()?;
        let mut token = self.auth().valid_access_token().await?;
        let mut resp = self
            .send_download_hop(
                &format!("Graph content download failed (GET {content_url})"),
                || no_redirect.get(&content_url).bearer_auth(&token),
            )
            .await?;

        if resp.status() == StatusCode::UNAUTHORIZED
            && self.auth().refresh_for_failed_token(&token).await.is_ok()
        {
            token = self.auth().valid_access_token().await?;
            resp = self
                .send_download_hop(
                    &format!("Graph content download retry failed (GET {content_url})"),
                    || no_redirect.get(&content_url).bearer_auth(&token),
                )
                .await?;
        }

        // Handle 302/301/303/307/308 redirect from `/content` by stripping Authorization header!
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("Graph /content redirect missing Location header"))?
                .to_string();

            let redirect_url = if loc.starts_with("http://") || loc.starts_with("https://") {
                loc
            } else {
                let base = url::Url::parse(&content_url)?;
                base.join(&loc)?.to_string()
            };

            let client = self.http_download()?;
            let redirected = self
                .send_download_hop("Failed to follow content download redirect", || {
                    client.get(&redirect_url)
                })
                .await?;
            if !redirected.status().is_success() {
                let st = redirected.status();
                let body = redirected.text().await.unwrap_or_default();
                bail!(
                    "{}GET {redirect_url}): {st} {}",
                    crate::graph::GRAPH_API_ERROR_PREFIX,
                    body.trim()
                );
            }
            return Ok(redirected);
        }

        if !resp.status().is_success() {
            let st = resp.status();
            let body = resp.text().await.unwrap_or_default();
            bail!(
                "{}GET {content_url}): {st} {}",
                crate::graph::GRAPH_API_ERROR_PREFIX,
                body.trim()
            );
        }

        Ok(resp)
    }

    pub async fn download_item_bytes(
        &self,
        drive_id: &str,
        item_id: &str,
        download_url: Option<&str>,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let resp = self
            .fetch_content_response(drive_id, item_id, download_url)
            .await?;
        if let Some(len) = resp.content_length() {
            if len > max_bytes as u64 {
                bail!(
                    "File size ({len} bytes) exceeds preview/in-memory limit ({max_bytes} bytes)"
                );
            }
        }
        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.context("Failed to read download stream chunk")?;
            if out.len().saturating_add(chunk.len()) > max_bytes {
                bail!("File body exceeded preview/in-memory limit ({max_bytes} bytes)");
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    pub async fn download_item_to_file(
        &self,
        drive_id: &str,
        item_id: &str,
        suggested_name: Option<&str>,
        suggested_mime: Option<&str>,
        download_url: Option<&str>,
        dest_dir: &Path,
    ) -> Result<DownloadedFile> {
        tokio::fs::create_dir_all(dest_dir).await.with_context(|| {
            format!(
                "Failed to create download directory: {}",
                dest_dir.display()
            )
        })?;

        let resp = self
            .fetch_content_response(drive_id, item_id, download_url)
            .await?;

        let header_mime = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string())
            .filter(|s| !s.is_empty());

        let safe_name = bitefoundry_runtime::sanitize_filename(
            suggested_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(item_id),
            "download",
        );
        // Streams into the handle that claimed the name; nothing reopens the path.
        let (file, dest_path) = create_unique_file(dest_dir, &safe_name).await?;
        let final_name = dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&safe_name)
            .to_string();

        let mut writer = tokio::io::BufWriter::with_capacity(64 * 1024, file);
        let mut stream = resp.bytes_stream();
        let mut total_written: u64 = 0;
        let mut head_sample: Vec<u8> = Vec::new();

        while let Some(chunk_res) = stream.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(err) => {
                    let _ = tokio::fs::remove_file(&dest_path).await;
                    return Err(err).context("Failed to stream download chunk");
                }
            };
            if head_sample.len() < 4096 {
                let take = (4096 - head_sample.len()).min(chunk.len());
                head_sample.extend_from_slice(&chunk[..take]);
            }
            if let Err(err) = writer.write_all(&chunk).await {
                let _ = tokio::fs::remove_file(&dest_path).await;
                return Err(err).context("Failed to write downloaded chunk");
            }
            total_written += chunk.len() as u64;
        }
        flush_download(writer, &dest_path).await?;

        let mime_type = suggested_mime
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(header_mime)
            .unwrap_or_else(|| guess_mime_type(&dest_path).to_string());
        let is_image = if head_sample.is_empty() {
            crate::img_preview::is_image_mime_or_name(&mime_type, Some(&final_name))
        } else {
            matches!(
                bitefoundry_html::sniff_content_kind(
                    Some(&mime_type),
                    Some(&final_name),
                    Some(&head_sample),
                ),
                bitefoundry_html::ContentKind::RasterImage | bitefoundry_html::ContentKind::Svg
            )
        };

        Ok(DownloadedFile {
            ok: true,
            path: dest_path,
            file_name: final_name,
            mime_type,
            size_bytes: total_written,
            is_image,
            drive_id: Some(drive_id.to_string()),
            item_id: Some(item_id.to_string()),
            e_tag: None,
            c_tag: None,
        })
    }
}

#[tokio::test]
async fn failed_flush_removes_only_the_partial_download() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"partial").unwrap();
    let read_only = tokio::fs::File::open(&path).await.unwrap();
    let mut writer = tokio::io::BufWriter::new(read_only);
    writer.write_all(b"buffered").await.unwrap();
    let err = flush_download(writer, &path).await.unwrap_err();
    assert_eq!(err.to_string(), "Failed to flush downloaded file");
    assert!(!path.try_exists().unwrap());
}
