use std::path::Path;

use anyhow::{anyhow, bail, Result};

use super::{
    is_precondition_failed_error, wire::GraphDriveItem, ConflictBehavior, UploadOptions,
    DEFAULT_UPLOAD_CHUNK_BYTES, UPLOAD_CHUNK_GRANULARITY,
};
use crate::{
    graph::{media::guess_mime_type, GraphClient},
    models::DriveItem,
};

impl GraphClient {
    /// Verifies exact drive/item target and compares the stored baseline tag (`eTag`/`cTag`)
    /// against live server metadata up front before initiating any conditional write.
    ///
    /// Note: this detects already-changed files before upload starts and resolves the exact
    /// item ID needed for `POST /drives/{driveId}/items/{itemId}/createUploadSession` with
    /// `If-Match`. It does not provide commit-time locking across chunk transfer.
    pub(super) async fn preflight_conditional_target(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let current = match options
            .target_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(item_id) => self.get_item(drive_id, item_id).await.map_err(|err| {
                if is_not_found_error(&err) {
                    anyhow!(
                        "Upload conflict (412 Precondition Failed) for '{file_name}': target item '{item_id}' no longer exists in drive '{drive_id}'. Cause: {err:#}"
                    )
                } else {
                    err
                }
            })?,
            None => self
                .get_item_by_parent_and_name(drive_id, parent_item_id, file_name)
                .await
                .map_err(|err| {
                    if is_not_found_error(&err) {
                        anyhow!(
                            "Upload conflict (412 Precondition Failed) for '{file_name}': target file does not exist in drive '{drive_id}' for conditional replacement. Cause: {err:#}"
                        )
                    } else {
                        err
                    }
                })?,
        };

        if current.drive_id != drive_id && current.effective_drive_id() != drive_id {
            bail!(
                "Upload conflict (412 Precondition Failed) for '{file_name}': resolved item '{}' belongs to drive '{}' rather than '{drive_id}'.",
                current.id,
                current.drive_id
            );
        }

        if let Some(expected_etag) = options
            .if_match
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let actual = current.e_tag.as_deref().map(str::trim).unwrap_or("");
            if actual != expected_etag {
                bail!(
                    "Upload conflict (412 Precondition Failed) for '{file_name}': remote file changed since expected version ({expected_etag}; server eTag is '{}'). Re-read/merge the latest remote file or pass --conflict replace to overwrite.",
                    if actual.is_empty() { "<none>" } else { actual }
                );
            }
        } else if let Some(expected_ctag) = options
            .expected_c_tag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let actual = current.c_tag.as_deref().map(str::trim).unwrap_or("");
            if actual != expected_ctag {
                bail!(
                    "Upload conflict (412 Precondition Failed) for '{file_name}': remote file changed since expected cTag ({expected_ctag}; server cTag is '{}'). Re-read/merge the latest remote file or pass --conflict replace to overwrite.",
                    if actual.is_empty() { "<none>" } else { actual }
                );
            }
        }

        Ok(current)
    }

    pub(super) async fn preflight_fail_if_exists(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
    ) -> Result<()> {
        match self
            .get_item_by_parent_and_name(drive_id, parent_item_id, file_name)
            .await
        {
            Ok(existing) => bail!(
                "Upload conflict (412 Precondition Failed) for '{file_name}': target file already exists (id: {}) and conflict behavior is 'fail'. Pass --conflict replace or --conflict rename.",
                existing.id
            ),
            Err(err) if is_not_found_error(&err) => Ok(()),
            Err(err) => Err(err),
        }
    }

    // -----------------------------------------------------------------------
    // Uploads (Simple < 4 MiB + Resumable Chunked Session >= 4 MiB)
    // -----------------------------------------------------------------------

    pub async fn upload_file_simple(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
    ) -> Result<DriveItem> {
        self.upload_file_simple_with_options(
            drive_id,
            parent_item_id,
            file_name,
            bytes,
            content_type,
            &UploadOptions::default(),
        )
        .await
    }

    pub async fn upload_file_simple_with_options(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        // Conditional replacement: verify exact drive/item + baseline tag up front, then prefer
        // the documented `POST /drives/{driveId}/items/{itemId}/createUploadSession` with
        // `If-Match` for non-empty payloads, and exact item-ID `PUT /content` for zero-length files.
        if options.is_conditional() {
            let target = self
                .preflight_conditional_target(drive_id, parent_item_id, file_name, options)
                .await?;
            if bytes.is_empty() {
                return self
                    .upload_item_content_put(
                        drive_id,
                        &target.id,
                        file_name,
                        bytes,
                        content_type,
                        options,
                    )
                    .await;
            }
            let mut resolved_opts = options.clone();
            resolved_opts.target_item_id = Some(target.id);
            return self
                .upload_bytes_chunked_with_options_verified(
                    drive_id,
                    parent_item_id,
                    file_name,
                    &bytes,
                    DEFAULT_UPLOAD_CHUNK_BYTES,
                    &resolved_opts,
                )
                .await;
        }

        // Explicit `fail` or `rename` conflict policy on non-conditional uploads:
        // prefer documented `createUploadSession` conflictBehavior for non-empty payloads.
        // A zero-length payload cannot use an upload session, and the simple `PUT .../content`
        // has no documented conflict parameter (it replaces), so the policy is applied up
        // front instead: `fail` rejects an existing name, `rename` uploads under a free name.
        if matches!(
            options.conflict_behavior,
            Some(ConflictBehavior::Fail | ConflictBehavior::Rename)
        ) {
            if options.conflict_behavior == Some(ConflictBehavior::Fail) {
                self.preflight_fail_if_exists(drive_id, parent_item_id, file_name)
                    .await?;
            }
            if !bytes.is_empty() {
                return self
                    .upload_bytes_chunked_with_options_verified(
                        drive_id,
                        parent_item_id,
                        file_name,
                        &bytes,
                        DEFAULT_UPLOAD_CHUNK_BYTES,
                        options,
                    )
                    .await;
            }
            let targets_item_id = options
                .target_item_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if options.conflict_behavior == Some(ConflictBehavior::Rename) && !targets_item_id {
                return self
                    .upload_empty_file_with_rename(
                        drive_id,
                        parent_item_id,
                        file_name,
                        content_type,
                        options,
                    )
                    .await;
            }
        }

        // Direct item-ID replacement without precondition (`< 4 MiB`):
        // match `>= 4 MiB` target selection by using `/drives/{drive}/items/{id}/content`.
        if let Some(item_id) = options
            .target_item_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self
                .upload_item_content_put(drive_id, item_id, file_name, bytes, content_type, options)
                .await;
        }

        // Ordinary new upload or explicit replace (`< 4 MiB`)
        self.upload_file_simple_put(
            drive_id,
            parent_item_id,
            file_name,
            bytes,
            content_type,
            options,
        )
        .await
    }

    /// Zero-length upload with conflict behavior `rename`: never replaces an existing file.
    ///
    /// The name is used as given when it is free. Otherwise the first free `name N.ext`
    /// (the form Graph itself uses when it renames) is looked up and the empty file is
    /// created there, so the existing file is never the target of the `PUT`.
    async fn upload_empty_file_with_rename(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        content_type: Option<&str>,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let existing = match self
            .get_item_by_parent_and_name(drive_id, parent_item_id, file_name)
            .await
        {
            Ok(existing) => existing,
            Err(err) if is_not_found_error(&err) => {
                return self
                    .upload_file_simple_put(
                        drive_id,
                        parent_item_id,
                        file_name,
                        Vec::new(),
                        content_type,
                        options,
                    )
                    .await;
            }
            Err(err) => return Err(err),
        };

        for n in 1..=MAX_RENAME_CANDIDATES {
            let candidate = renamed_file_name(file_name, n);
            match self
                .get_item_by_parent_and_name(drive_id, parent_item_id, &candidate)
                .await
            {
                Ok(_taken) => continue,
                Err(err) if is_not_found_error(&err) => {
                    let created = self
                        .upload_file_simple_put(
                            drive_id,
                            parent_item_id,
                            &candidate,
                            Vec::new(),
                            content_type,
                            options,
                        )
                        .await?;
                    if created.id == existing.id {
                        // Must not be reported as a successful rename.
                        bail!(
                            "Upload of empty '{file_name}' with conflict behavior 'rename' did not create a new file: the server returned the existing item (id: {}), which may have been replaced. Check the file's version history.",
                            existing.id
                        );
                    }
                    return Ok(created);
                }
                Err(err) => return Err(err),
            }
        }
        bail!(
            "Upload conflict for '{file_name}': no free name found after {MAX_RENAME_CANDIDATES} attempts with conflict behavior 'rename'. Upload under a different name."
        )
    }

    pub(super) async fn upload_item_content_put(
        &self,
        drive_id: &str,
        item_id: &str,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_item = urlencoding::encode(item_id.trim());
        let endpoint = format!("/drives/{enc_drive}/items/{enc_item}/content");
        let ct = content_type.unwrap_or_else(|| guess_mime_type(Path::new(file_name)));
        let mut headers = Vec::new();
        if let Some(etag) = options
            .if_match
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            headers.push(("If-Match", etag.to_string()));
        }
        let raw: GraphDriveItem = self
            .put_bytes_with_headers(&endpoint, bytes, Some(ct), &headers)
            .await
            .map_err(|err| annotate_upload_conflict(err, file_name, options))?;
        Ok(raw.into_model(drive_id))
    }

    pub(super) async fn upload_file_simple_put(
        &self,
        drive_id: &str,
        parent_item_id: Option<&str>,
        file_name: &str,
        bytes: Vec<u8>,
        content_type: Option<&str>,
        options: &UploadOptions,
    ) -> Result<DriveItem> {
        let enc_drive = urlencoding::encode(drive_id.trim());
        let enc_name = urlencoding::encode(file_name.trim());
        let endpoint = match parent_item_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "root")
        {
            Some(pid) => {
                let enc_parent = urlencoding::encode(pid);
                format!("/drives/{enc_drive}/items/{enc_parent}:/{enc_name}:/content")
            }
            None => format!("/drives/{enc_drive}/root:/{enc_name}:/content"),
        };
        let ct = content_type.unwrap_or_else(|| guess_mime_type(Path::new(file_name)));
        let raw: GraphDriveItem = self
            .put_bytes_with_headers(&endpoint, bytes, Some(ct), &[])
            .await
            .map_err(|err| annotate_upload_conflict(err, file_name, options))?;
        Ok(raw.into_model(drive_id))
    }
}

/// How many `name N.ext` candidates a zero-length `rename` upload probes.
const MAX_RENAME_CANDIDATES: usize = 100;

/// `notes.txt` -> `notes 1.txt`, `README` -> `README 1`, `.env` -> `.env 1`: the suffix
/// goes before the last extension, as in the names Graph generates when it renames.
pub(super) fn renamed_file_name(file_name: &str, n: usize) -> String {
    let name = file_name.trim();
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => format!("{stem} {n}.{ext}"),
        _ => format!("{name} {n}"),
    }
}

pub(super) fn is_not_found_error(err: &anyhow::Error) -> bool {
    let lower = format!("{err:#}").to_ascii_lowercase();
    lower.contains("404") || lower.contains("itemnotfound") || lower.contains("not found")
}

pub(super) fn align_chunk_size(requested: usize) -> usize {
    if requested < UPLOAD_CHUNK_GRANULARITY {
        return requested.max(1);
    }
    (requested / UPLOAD_CHUNK_GRANULARITY) * UPLOAD_CHUNK_GRANULARITY
}

pub(super) fn annotate_upload_conflict(
    err: anyhow::Error,
    file_name: &str,
    options: &UploadOptions,
) -> anyhow::Error {
    if !is_precondition_failed_error(&err) {
        return err;
    }
    if let Some(etag) = options.if_match.as_deref() {
        anyhow!(
            "Upload conflict (412 Precondition Failed) for '{file_name}': remote file changed since expected version ({etag}). Re-read/merge the latest remote file or pass --conflict replace to overwrite. Cause: {err:#}"
        )
    } else if options.conflict_behavior == Some(ConflictBehavior::Fail) {
        anyhow!(
            "Upload conflict (412 Precondition Failed) for '{file_name}': target file already exists and conflict behavior is 'fail'. Pass --conflict replace or --conflict rename. Cause: {err:#}"
        )
    } else {
        err
    }
}

pub(super) fn annotate_local_upload_conflict(
    err: anyhow::Error,
    local_path: &Path,
    options: &UploadOptions,
) -> anyhow::Error {
    if !is_precondition_failed_error(&err) {
        return err;
    }
    let already_annotated =
        format!("{err:#}").contains("Upload conflict (412 Precondition Failed)");
    if already_annotated {
        anyhow!(
            "{} Local file preserved at '{}'.",
            err,
            local_path.display()
        )
    } else if let Some(etag) = options.if_match.as_deref() {
        anyhow!(
            "Upload conflict (412 Precondition Failed): remote file changed since expected version ({etag}). Local file preserved at '{}'; re-download to merge or pass --conflict replace to overwrite. Cause: {err:#}",
            local_path.display()
        )
    } else if options.conflict_behavior == Some(ConflictBehavior::Fail) {
        anyhow!(
            "Upload conflict (412 Precondition Failed): target file already exists and conflict behavior is 'fail'. Local file preserved at '{}'. Cause: {err:#}",
            local_path.display()
        )
    } else {
        err
    }
}
