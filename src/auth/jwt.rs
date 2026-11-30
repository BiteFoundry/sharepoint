//! JWT claim inspection, SharePoint/OneDrive scope diagnostics, and 403 permission explanations.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};

use super::StoredTokens;

/// Canonical prefix emitted by `explain_graph_permission_error` for 403 Graph errors.
pub const INSUFFICIENT_PERMISSIONS_PREFIX: &str = "Insufficient Graph permissions (403):";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScopeDiagnostics {
    pub scopes: Vec<String>,
    pub roles: Vec<String>,
    pub has_scope_claims: bool,
    pub can_read_files: bool,
    pub can_write_files: bool,
    pub can_read_all_files: bool,
    pub can_read_sites: bool,
    pub can_write_sites: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct JwtClaims {
    pub(super) exp: Option<i64>,
    pub(super) user_id: Option<String>,
    pub(super) user_display_name: Option<String>,
    pub(super) user_email: Option<String>,
    pub(super) tenant_id: Option<String>,
    pub(super) client_id: Option<String>,
    pub(super) scopes: Vec<String>,
    pub(super) roles: Vec<String>,
}

pub(super) fn token_has_sharepoint_scopes(token: &str) -> bool {
    let Some(claims) = parse_jwt_claims(token) else {
        return false;
    };
    claims
        .scopes
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_sharepoint_scope_name(s))
}

pub(super) fn token_is_sharepoint_eligible_or_opaque(token: &str) -> bool {
    let Some(claims) = parse_jwt_claims(token) else {
        return true;
    };
    if claims.scopes.is_empty() && claims.roles.is_empty() {
        return true;
    }
    claims
        .scopes
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_sharepoint_scope_name(s))
}

fn is_sharepoint_scope_name(scope: &str) -> bool {
    let lower = scope.trim().to_ascii_lowercase();
    lower.starts_with("files.") || lower.starts_with("sites.")
}

/// Inspects JWT `scp` / `roles` claims on an access token to detect missing OneDrive / SharePoint Graph permissions.
pub fn diagnose_access_token_scopes(access_token: &str) -> TokenScopeDiagnostics {
    let Some(claims) = parse_jwt_claims(access_token) else {
        return TokenScopeDiagnostics::default();
    };
    let has_scope_claims = !claims.scopes.is_empty() || !claims.roles.is_empty();
    let has_any = |candidates: &[&str]| -> bool {
        candidates.iter().any(|target| {
            claims
                .scopes
                .iter()
                .chain(claims.roles.iter())
                .any(|s| s.eq_ignore_ascii_case(target))
        })
    };

    let can_read_files = has_any(&[
        "Files.Read",
        "Files.ReadWrite",
        "Files.Read.All",
        "Files.ReadWrite.All",
        "Sites.Read.All",
        "Sites.ReadWrite.All",
    ]);
    let can_write_files = has_any(&[
        "Files.ReadWrite",
        "Files.ReadWrite.All",
        "Sites.ReadWrite.All",
    ]);
    let can_read_all_files = has_any(&[
        "Files.Read.All",
        "Files.ReadWrite.All",
        "Sites.Read.All",
        "Sites.ReadWrite.All",
    ]);
    let can_read_sites = has_any(&[
        "Sites.Read.All",
        "Sites.ReadWrite.All",
        "Sites.Manage.All",
        "Sites.FullControl.All",
    ]);
    let can_write_sites = has_any(&[
        "Sites.ReadWrite.All",
        "Sites.Manage.All",
        "Sites.FullControl.All",
    ]);

    let mut warnings = Vec::new();
    if has_scope_claims {
        if !can_read_files {
            warnings.push(
                "Current token lacks `Files.Read` or `Files.ReadWrite`; browsing OneDrive files may be denied.".to_string(),
            );
        } else if !can_write_files {
            warnings.push(
                "Current token lacks `Files.ReadWrite` or `Files.ReadWrite.All`; uploading, renaming, or deleting files may be denied.".to_string(),
            );
        }
        if !can_read_sites {
            warnings.push(
                "Current token lacks `Sites.Read.All` or `Sites.ReadWrite.All`; discovering SharePoint sites and document libraries may be denied.".to_string(),
            );
        } else if !can_write_sites {
            warnings.push(
                "Current token lacks `Sites.ReadWrite.All`; writing to SharePoint document libraries may be denied.".to_string(),
            );
        }
    }

    TokenScopeDiagnostics {
        scopes: claims.scopes,
        roles: claims.roles,
        has_scope_claims,
        can_read_files,
        can_write_files,
        can_read_all_files,
        can_read_sites,
        can_write_sites,
        warnings,
    }
}

fn contains_http_403_token(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"403" {
            let prev_ok = if i == 0 {
                true
            } else {
                let p = bytes[i - 1];
                !p.is_ascii_alphanumeric() && p != b':' && p != b'/'
            };
            let next_ok = if i + 3 == bytes.len() {
                true
            } else {
                !bytes[i + 3].is_ascii_alphanumeric()
            };
            if prev_ok && next_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Converts a raw Graph 403 / insufficient-privileges error into an actionable English explanation with SharePoint/OneDrive scope context.
pub fn explain_graph_permission_error(err_msg: &str, access_token: Option<&str>) -> Option<String> {
    let detail = err_msg.split_once("): ").map(|(_, d)| d).unwrap_or(err_msg);
    let lower = detail.to_ascii_lowercase();
    let looks_forbidden = contains_http_403_token(&lower)
        || lower.contains("forbidden")
        || lower.contains("authorization_requestdenied")
        || lower.contains("erroraccessdenied")
        || lower.contains("accessdenied")
        || lower.contains("insufficient privileges")
        || lower.contains("missing scope")
        || lower.contains("aclcheckfailed");
    if !looks_forbidden {
        return None;
    }
    if let Some(tok) = access_token {
        let diag = diagnose_access_token_scopes(tok);
        let full_lower = err_msg.to_ascii_lowercase();
        let is_write = full_lower.contains("(put ")
            || full_lower.contains("(post ")
            || full_lower.contains("(patch ")
            || full_lower.contains("(delete ");
        let targeted = if full_lower.contains("/sites") || full_lower.contains("/followedsites") {
            if !diag.can_read_sites {
                Some(
                    "Current token lacks `Sites.Read.All` or `Sites.ReadWrite.All`; accessing SharePoint sites may be denied."
                        .to_string(),
                )
            } else if is_write && !diag.can_write_sites {
                Some(
                    "Current token lacks `Sites.ReadWrite.All`; modifying SharePoint site content may be denied."
                        .to_string(),
                )
            } else {
                None
            }
        } else if is_write && !diag.can_write_files {
            Some(
                "Current token lacks `Files.ReadWrite` or `Files.ReadWrite.All`; uploading, creating folders, moving, or deleting items may be denied."
                    .to_string(),
            )
        } else if !diag.can_read_files {
            Some(
                "Current token lacks `Files.Read` or `Files.Read.All`; reading OneDrive/SharePoint files may be denied."
                    .to_string(),
            )
        } else {
            None
        };
        if let Some(msg) = targeted.or_else(|| diag.warnings.into_iter().next()) {
            return Some(format!("{INSUFFICIENT_PERMISSIONS_PREFIX} {msg}"));
        }
    }
    Some(format!(
        "{INSUFFICIENT_PERMISSIONS_PREFIX} current token lacks required SharePoint/OneDrive scopes (`Files.ReadWrite.All`, `Sites.ReadWrite.All`) or access to this resource is restricted."
    ))
}

pub(super) fn strip_bearer_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

pub(super) fn parse_jwt_claims(token: &str) -> Option<JwtClaims> {
    let token = strip_bearer_prefix(token);
    let payload_b64 = token.split('.').nth(1)?.trim();
    if payload_b64.is_empty() {
        return None;
    }
    let normalized: String = payload_b64
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            _ => c,
        })
        .collect();
    let decoded = URL_SAFE_NO_PAD.decode(&normalized).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;

    let claim_str = |key: &str| -> Option<String> {
        val.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let exp = val
        .get("exp")
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)));

    let scopes = match val.get("scp") {
        Some(serde_json::Value::String(s)) => s
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    let roles = match val.get("roles") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split_whitespace()
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };

    Some(JwtClaims {
        exp,
        user_id: claim_str("oid").or_else(|| claim_str("sub")),
        user_display_name: claim_str("name"),
        user_email: claim_str("upn")
            .or_else(|| claim_str("preferred_username"))
            .or_else(|| claim_str("email")),
        tenant_id: claim_str("tid"),
        client_id: claim_str("appid").or_else(|| claim_str("azp")),
        scopes,
        roles,
    })
}

pub(super) fn stored_tokens_from_jwt_with_claims(
    token: String,
    claims: JwtClaims,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let expires_at = expires_at_override
        .or(claims.exp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    StoredTokens {
        access_token: token,
        refresh_token,
        expires_at,
        client_id: claims
            .client_id
            .unwrap_or_else(|| fallback_client_id.to_string()),
        tenant_id: claims
            .tenant_id
            .unwrap_or_else(|| fallback_tenant_id.to_string()),
        user_id: claims.user_id,
        user_display_name: claims.user_display_name,
        user_email: claims.user_email,
        auth_mode: auth_mode.to_string(),
    }
}

pub(super) fn stored_tokens_from_jwt(
    raw_token: &str,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let token = strip_bearer_prefix(raw_token).to_string();
    let claims = parse_jwt_claims(&token).unwrap_or_default();
    stored_tokens_from_jwt_with_claims(
        token,
        claims,
        refresh_token,
        expires_at_override,
        fallback_client_id,
        fallback_tenant_id,
        auth_mode,
    )
}
