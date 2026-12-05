//! Shared file/media safety helpers (collision-safe download files, Bearer origin guard,
//! MIME guessing, image format sniffing).

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

pub fn should_send_bearer(graph_base_url: &str, target_url: &str) -> bool {
    let trimmed = target_url.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return true;
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return !trimmed.starts_with("//") && !trimmed.contains("://") && !trimmed.is_empty();
    }
    let Ok(target) = url::Url::parse(trimmed) else {
        return false;
    };
    let Some(target_host) = target.host_str() else {
        return false;
    };
    if let Ok(base) = url::Url::parse(graph_base_url.trim()) {
        if let Some(base_host) = base.host_str() {
            if target.scheme() == base.scheme()
                && target.port_or_known_default() == base.port_or_known_default()
            {
                if target_host.eq_ignore_ascii_case(base_host) {
                    return true;
                }
                let is_loopback = |h: &str| {
                    h.eq_ignore_ascii_case("127.0.0.1") || h.eq_ignore_ascii_case("localhost")
                };
                if is_loopback(base_host) && is_loopback(target_host) {
                    return true;
                }
            }
        }
    }
    if target.scheme() == "https" {
        let lower = target_host.to_ascii_lowercase();
        if lower == "microsoft.com" || lower.ends_with(".microsoft.com") {
            return true;
        }
    }
    false
}

/// Opens `dest_dir/safe_name` for writing, or `stem (1).ext`, `stem (2).ext`, … when that name
/// is taken. `create_new` checks and creates in one step, so an existing file is never truncated,
/// even when another download picks the same name at the same time.
pub async fn create_unique_file(
    dest_dir: &Path,
    safe_name: &str,
) -> Result<(tokio::fs::File, PathBuf)> {
    let p = Path::new(safe_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(safe_name);
    let ext = p.extension().and_then(|s| s.to_str());
    for idx in 0..10_000 {
        let name = match (idx, ext) {
            (0, _) => safe_name.to_string(),
            (_, Some(ext)) => format!("{stem} ({idx}).{ext}"),
            (_, None) => format!("{stem} ({idx})"),
        };
        let path = dest_dir.join(name);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(file) => return Ok((file, path)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Failed to create file: {}", path.display()))
            }
        }
    }
    bail!(
        "No free file name for {safe_name} in {}",
        dest_dir.display()
    )
}

pub fn guess_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("txt") | Some("log") => "text/plain",
        Some("csv") => "text/csv",
        Some("html") | Some("htm") => "text/html",
        Some("md") | Some("markdown") => "text/markdown",
        Some("json") | Some("jsonl") => "application/json",
        Some("yaml") | Some("yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("xml") => "application/xml",
        Some("zip") => "application/zip",
        Some("gz") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("doc") => "application/msword",
        Some("docx") => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        Some("xls") => "application/vnd.ms-excel",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

pub fn sniff_image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 3 {
        return None;
    }
    match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => Some("png"),
        image::ImageFormat::Jpeg => Some("jpg"),
        image::ImageFormat::Gif => Some("gif"),
        image::ImageFormat::WebP => Some("webp"),
        _ => None,
    }
}

pub(crate) fn decode_text_file(bytes: &[u8]) -> Result<String> {
    const DOWNLOAD_HINT: &str =
        "Use `download` (CLI) or `download_file` (MCP) to save the original bytes.";

    for (bom, read_unit, encoding) in [
        (
            &[0xff, 0xfe][..],
            u16::from_le_bytes as fn([u8; 2]) -> u16,
            "UTF-16LE",
        ),
        (&[0xfe, 0xff][..], u16::from_be_bytes, "UTF-16BE"),
    ] {
        if let Some(payload) = bytes.strip_prefix(bom) {
            let (pairs, remainder) = payload.as_chunks::<2>();
            ensure!(remainder.is_empty(), "Truncated {encoding} code unit");
            let units: Vec<_> = pairs.iter().copied().map(read_unit).collect();
            return String::from_utf16(&units).with_context(|| format!("Invalid {encoding} text"));
        }
    }

    let payload = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    ensure!(
        sniff_image_extension(payload).is_none()
            && !payload.starts_with(b"%PDF-")
            && !payload.starts_with(b"PK\x03\x04")
            && !payload.contains(&0),
        "File contains binary data or text with an unsupported encoding. {DOWNLOAD_HINT}"
    );
    std::str::from_utf8(payload)
        .map(str::to_owned)
        .with_context(|| format!("Invalid UTF-8 text. {DOWNLOAD_HINT}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn text_decoding_preserves_unicode_and_line_endings() {
        let text = "Status: 승인 완료\r\nNext: 2\n😀";
        assert_eq!(decode_text_file(text.as_bytes()).unwrap(), text);
        assert_eq!(
            decode_text_file(format!("\u{feff}{text}").as_bytes()).unwrap(),
            text
        );
        let units: Vec<_> = text.encode_utf16().collect();
        let le: Vec<_> = [0xff, 0xfe]
            .into_iter()
            .chain(units.iter().flat_map(|unit| unit.to_le_bytes()))
            .collect();
        let be: Vec<_> = [0xfe, 0xff]
            .into_iter()
            .chain(units.iter().flat_map(|unit| unit.to_be_bytes()))
            .collect();
        assert_eq!(decode_text_file(&le).unwrap(), text);
        assert_eq!(decode_text_file(&be).unwrap(), text);
    }

    #[test]
    fn text_decoding_rejects_binary_and_malformed_text() {
        let png = b"\x89PNG\r\n\x1a\n";
        let binary = decode_text_file(png).unwrap_err().to_string();
        assert!(binary.contains("download_file"));
        for (bytes, error) in [
            (&[0xef, 0xbb, 0xbf, 0xff][..], "Invalid UTF-8"),
            (&[0xff, 0xfe, 0x41][..], "Truncated UTF-16LE"),
            (&[0xfe, 0xff, 0xd8, 0x00][..], "Invalid UTF-16BE"),
        ] {
            assert!(decode_text_file(bytes)
                .unwrap_err()
                .to_string()
                .contains(error));
        }
    }

    #[tokio::test]
    async fn test_sanitize_and_create_unique_file() {
        let sanitize = |raw| bitefoundry_runtime::sanitize_filename(raw, "download");
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize("re:po*rt?.pdf"), "re_po_rt_.pdf");
        assert_eq!(sanitize(".."), "download");

        let dir = tempdir().unwrap();
        let (_, first) = create_unique_file(dir.path(), "report.pdf").await.unwrap();
        assert_eq!(first.file_name().unwrap(), "report.pdf");
        std::fs::write(&first, b"1").unwrap();

        for expected in ["report (1).pdf", "report (2).pdf"] {
            let (_, next) = create_unique_file(dir.path(), "report.pdf").await.unwrap();
            assert_eq!(next.file_name().unwrap(), expected);
        }
        let (_, bare) = create_unique_file(dir.path(), "notes").await.unwrap();
        assert_eq!(bare.file_name().unwrap(), "notes");
        let (_, bare2) = create_unique_file(dir.path(), "notes").await.unwrap();
        assert_eq!(bare2.file_name().unwrap(), "notes (1)");
        assert_eq!(std::fs::read(&first).unwrap(), b"1", "never truncated");
    }

    #[test]
    fn test_should_send_bearer_origin_guard() {
        let base = "https://graph.microsoft.com/v1.0";
        assert!(should_send_bearer(base, "/me/drive/root/children"));
        assert!(should_send_bearer(
            base,
            "https://graph.microsoft.com/v1.0/sites"
        ));
        assert!(!should_send_bearer(base, "https://evil.example.com/steal"));
    }

    #[test]
    fn test_sniff_image_extension_and_guess_mime_type() {
        let png_hdr = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(sniff_image_extension(&png_hdr), Some("png"));
        assert_eq!(guess_mime_type(Path::new("photo.PNG")), "image/png");
        assert_eq!(guess_mime_type(Path::new("notes.md")), "text/markdown");
    }
}
