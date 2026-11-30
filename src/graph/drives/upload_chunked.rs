use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use reqwest::StatusCode;
use serde_json::json;
use tokio::io::AsyncReadExt;

use super::{
    upload_simple::{align_chunk_size, annotate_local_upload_conflict, annotate_upload_conflict},
    wire::{GraphDriveItem, GraphUploadSession},
    ConflictBehavior, UploadOptions, DEFAULT_UPLOAD_CHUNK_BYTES, SIMPLE_UPLOAD_MAX_BYTES,
};
use crate::{
    graph::{media::guess_mime_type, GraphClient},
    models::{DriveItem, UploadSession},
};

impl GraphClient {
    async fn create_upload_session_with_headers(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        target_item_id: Option<&str>,
        file_name: &str,
        conflict_behavior: &str,
        extra_headers: &[(&str, String)],
    ) -> Result<UploadSession> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let (endpoint, body) =
            if let Some(item_id) = target_item_id.map(str::trim).filter(|s| !s.is_empty()) {
                let enc_item = urlencoding::encode(item_id);
                (
                    format!("/drives/{enc_drive}/items/{enc_item}/createUploadSession"),
                    json!({
                        "item": {
                            "@microsoft.graph.conflictBehavior": conflict_behavior,
                        }
                    }),
                )
            } else {
                let enc_name = urlencoding::encode(file_name.trim());
                let ep = match parent_item_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "root")
                {
                    Some(pid) => {
                        let enc_parent = urlencoding::encode(pid);
                        format!(
                        "/drives/{enc_drive}/items/{enc_parent}:/{enc_name}:/createUploadSession"
                    )
                    }
                    None => format!("/drives/{enc_drive}/root:/{enc_name}:/createUploadSession"),
                };
                (
                    ep,
                    json!({
                        "item": {
                            "@microsoft.graph.conflictBehavior": conflict_behavior,
                            "name": file_name.trim(),
                        }
                    }),
                )
            };
        let session: GraphUploadSession = self
            .post_json_with_headers(&endpoint, &body, extra_headers)
            .await?;
        Ok(UploadSession {
            upload_url: session.upload_url,
            expiration_date_time: session.expiration_date_time,
        })
    }

    pub async fn upload_bytes_chunked(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: &[u8],
        chunk_size: usize,
    ) -> Result<DriveItem> {
        self.upload_bytes_chunked_with_options(
            drive_id,
            parent_item_id,
            file_name,
            bytes,
            chunk_size,
            &UploadOptions::default(),
        )
        .await
    }

    pub async fn upload_bytes_chunked_with_options(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: &[u8],
        chunk_size: usize,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let mut effective_opts = options.clone();
        if effective_opts.is_conditional() {
            let target = self
                .preflight_conditional_target(drive_id, parent_item_id, file_name, &effective_opts)
                .await?;
            if bytes.is_empty() {
                return self
                    .upload_item_content_put(
                        drive_id,
                        &target.id,
                        file_name,
                        Vec::new(),
                        None,
                        &effective_opts,
                    )
                    .await;
            }
            effective_opts.target_item_id = Some(target.id);
        } else if effective_opts.conflict_behavior == Some(ConflictBehavior::Fail) {
            self.preflight_fail_if_exists(drive_id, parent_item_id, file_name)
                .await?;
        }
        if bytes.is_empty() {
            if let Some(item_id) = effective_opts
                .target_item_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return self
                    .upload_item_content_put(
                        drive_id,
                        item_id,
                        file_name,
                        Vec::new(),
                        None,
                        &effective_opts,
                    )
                    .await;
            }
            return self
                .upload_file_simple_put(
                    drive_id,
                    parent_item_id,
                    file_name,
                    Vec::new(),
                    None,
                    &effective_opts,
                )
                .await;
        }
        self.upload_bytes_chunked_with_options_verified(
            drive_id,
            parent_item_id,
            file_name,
            bytes,
            chunk_size,
            &effective_opts,
        )
        .await
    }

    pub(super) async fn upload_bytes_chunked_with_options_verified(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: &[u8],
        chunk_size: usize,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let aligned_chunk = align_chunk_size(chunk_size);
        let behavior = options
            .conflict_behavior
            .unwrap_or(ConflictBehavior::Replace)
            .as_str();
        let mut session_headers: Vec<(&str, String)> = Vec::new();
        if let Some(etag) = options
            .if_match
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_headers.push(("If-Match", etag.to_string()));
        }
        let session = self
            .create_upload_session_with_headers(
                drive_id,
                parent_item_id,
                options.target_item_id.as_deref(),
                file_name,
                behavior,
                &session_headers,
            )
            .await
            .map_err(|err| annotate_upload_conflict(err, file_name, options))?;
        let total = bytes.len() as u64;
        let mut offset = 0usize;
        while offset < bytes.len() {
            let end = (offset + aligned_chunk).min(bytes.len());
            let slice = &bytes[offset..end];
            let (status, val) = self
                .put_upload_chunk(
                    &session.upload_url,
                    slice,
                    offset as u64,
                    (end - 1) as u64,
                    total,
                )
                .await
                .map_err(|err| annotate_upload_conflict(err, file_name, options))?;
            if status == StatusCode::OK || status == StatusCode::CREATED {
                let item: GraphDriveItem = serde_json::from_value(val)
                    .context("Failed to deserialize completed chunked upload DriveItem")?;
                return Ok(item.into_model(drive_id));
            }
            offset = end;
        }
        bail!("Resumable upload session completed all chunks without returning a DriveItem");
    }

    pub async fn upload_bytes(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<DriveItem> {
        self.upload_bytes_with_options(
            drive_id,
            parent_item_id,
            file_name,
            bytes,
            content_type,
            &UploadOptions::default(),
        )
        .await
    }

    pub async fn upload_bytes_with_options(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        if (bytes.len() as u64) < SIMPLE_UPLOAD_MAX_BYTES {
            self.upload_file_simple_with_options(
                drive_id,
                parent_item_id,
                file_name,
                bytes,
                content_type,
                options,
            )
            .await
        } else {
            self.upload_bytes_chunked_with_options(
                drive_id,
                parent_item_id,
                file_name,
                &bytes,
                DEFAULT_UPLOAD_CHUNK_BYTES,
                options,
            )
            .await
        }
    }

    pub async fn upload_local_file_with_options(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        remote_file_name: Option<&str>,
        local_path: &Path,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let meta = tokio::fs::metadata(local_path)
            .await
            .with_context(|| format!("Local file not found: {}", local_path.display()))?;
        if !meta.is_file() {
            bail!("Path is not a regular file: {}", local_path.display());
        }
        let file_name = remote_file_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                local_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .ok_or_else(|| anyhow!("Cannot determine file name for {}", local_path.display()))?;

        let total = meta.len();
        if total < SIMPLE_UPLOAD_MAX_BYTES {
            let bytes = tokio::fs::read(local_path)
                .await
                .with_context(|| format!("Failed to read file: {}", local_path.display()))?;
            let ct = guess_mime_type(local_path);
            return self
                .upload_file_simple_with_options(
                    drive_id,
                    parent_item_id,
                    &file_name,
                    bytes,
                    Some(ct),
                    options,
                )
                .await
                .map_err(|err| annotate_local_upload_conflict(err, local_path, options));
        }

        // Streaming chunked upload session for >= 4 MiB files
        let mut effective_opts = options.clone();
        if effective_opts.is_conditional() {
            let target = self
                .preflight_conditional_target(drive_id, parent_item_id, &file_name, &effective_opts)
                .await
                .map_err(|err| annotate_local_upload_conflict(err, local_path, options))?;
            effective_opts.target_item_id = Some(target.id);
        } else if effective_opts.conflict_behavior == Some(ConflictBehavior::Fail) {
            self.preflight_fail_if_exists(drive_id, parent_item_id, &file_name)
                .await
                .map_err(|err| annotate_local_upload_conflict(err, local_path, options))?;
        }

        let behavior = effective_opts
            .conflict_behavior
            .unwrap_or(ConflictBehavior::Replace)
            .as_str();
        let mut session_headers: Vec<(&str, String)> = Vec::new();
        if let Some(etag) = effective_opts
            .if_match
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_headers.push(("If-Match", etag.to_string()));
        }
        let session = self
            .create_upload_session_with_headers(
                drive_id,
                parent_item_id,
                effective_opts.target_item_id.as_deref(),
                &file_name,
                behavior,
                &session_headers,
            )
            .await
            .map_err(|err| annotate_local_upload_conflict(err, local_path, &effective_opts))?;
        let chunk_cap = DEFAULT_UPLOAD_CHUNK_BYTES;
        let mut file = tokio::fs::File::open(local_path)
            .await
            .with_context(|| format!("Failed to open file for upload: {}", local_path.display()))?;
        let mut buf = vec![0u8; chunk_cap];
        let mut offset: u64 = 0;

        while offset < total {
            let mut filled = 0usize;
            let remaining = (total - offset).min(chunk_cap as u64) as usize;
            while filled < remaining {
                let n = file.read(&mut buf[filled..remaining]).await?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            let end_inclusive = offset + filled as u64 - 1;
            let (status, val) = self
                .put_upload_chunk(
                    &session.upload_url,
                    &buf[..filled],
                    offset,
                    end_inclusive,
                    total,
                )
                .await
                .map_err(|err| annotate_local_upload_conflict(err, local_path, &effective_opts))?;
            if status == StatusCode::OK || status == StatusCode::CREATED {
                let item: GraphDriveItem = serde_json::from_value(val)
                    .context("Failed to deserialize completed chunked upload DriveItem")?;
                return Ok(item.into_model(drive_id));
            }
            offset += filled as u64;
        }

        bail!(
            "Chunked upload of '{}' finished without DriveItem response",
            local_path.display()
        )
    }
}
