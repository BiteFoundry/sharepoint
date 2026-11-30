//! JWT claim inspection, SharePoint/OneDrive scope diagnostics, and 403 permission explanations,
//! backed by `bitefoundry_auth::jwt` and `bitefoundry_auth::m365::diagnostics`.

use bitefoundry_auth::jwt::{decode_jwt_claims_unverified, strip_bearer_prefix, JwtClaims};
use bitefoundry_auth::m365::diagnostics::looks_like_graph_403;
use serde::{Deserialize, Serialize};

pub use bitefoundry_auth::m365::diagnostics::INSUFFICIENT_PERMISSIONS_PREFIX;

use super::StoredTokens;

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

pub(super) fn parse_jwt_claims(token: &str) -> Option<JwtClaims> {
    decode_jwt_claims_unverified(token)
}

pub(super) fn claims_user_id(claims: &JwtClaims) -> Option<String> {
    claims.oid.clone().or_else(|| claims.sub.clone())
}

pub(super) fn claims_user_email(claims: &JwtClaims) -> Option<String> {
    claims
        .upn
        .clone()
        .or_else(|| claims.preferred_username.clone())
        .or_else(|| claims.email.clone())
}

pub(super) fn token_has_sharepoint_scopes(token: &str) -> bool {
    let Some(claims) = decode_jwt_claims_unverified(token) else {
        return false;
    };
    claims
        .scp
        .iter()
        .chain(claims.roles.iter())
        .any(|s| is_sharepoint_scope_name(s))
}

pub(super) fn token_is_sharepoint_eligible_or_opaque(token: &str) -> bool {
    let Some(claims) = decode_jwt_claims_unverified(token) else {
        return true;
    };
    if claims.scp.is_empty() && claims.roles.is_empty() {
        return true;
    }
    claims
        .scp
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
    let Some(claims) = decode_jwt_claims_unverified(access_token) else {
        return TokenScopeDiagnostics::default();
    };
    let has_scope_claims = !claims.scp.is_empty() || !claims.roles.is_empty();

    let can_read_files = claims.has_any_scope(&[
        "Files.Read",
        "Files.ReadWrite",
        "Files.Read.All",
        "Files.ReadWrite.All",
        "Sites.Read.All",
        "Sites.ReadWrite.All",
    ]);
    let can_write_files = claims.has_any_scope(&[
        "Files.ReadWrite",
        "Files.ReadWrite.All",
        "Sites.ReadWrite.All",
    ]);
    let can_read_all_files = claims.has_any_scope(&[
        "Files.Read.All",
        "Files.ReadWrite.All",
        "Sites.Read.All",
        "Sites.ReadWrite.All",
    ]);
    let can_read_sites = claims.has_any_scope(&[
        "Sites.Read.All",
        "Sites.ReadWrite.All",
        "Sites.Manage.All",
        "Sites.FullControl.All",
    ]);
    let can_write_sites = claims.has_any_scope(&[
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
        scopes: claims.scp,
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

/// Converts a raw Graph 403 / insufficient-privileges error into an actionable English explanation with SharePoint/OneDrive scope context.
pub fn explain_graph_permission_error(err_msg: &str, access_token: Option<&str>) -> Option<String> {
    if !looks_like_graph_403(err_msg) {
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

pub(super) fn stored_tokens_from_jwt(
    raw_token: &str,
    refresh_token: Option<String>,
    expires_at_override: Option<i64>,
    fallback_client_id: &str,
    fallback_tenant_id: &str,
    auth_mode: &str,
) -> StoredTokens {
    let token = strip_bearer_prefix(raw_token).to_string();
    let claims = decode_jwt_claims_unverified(&token).unwrap_or_default();
    let expires_at = expires_at_override
        .or(claims.exp)
        .unwrap_or_else(|| chrono::Utc::now().timestamp() + 3600);
    StoredTokens {
        access_token: token,
        refresh_token,
        expires_at,
        client_id: claims
            .appid
            .clone()
            .unwrap_or_else(|| fallback_client_id.to_string()),
        tenant_id: claims
            .tid
            .clone()
            .unwrap_or_else(|| fallback_tenant_id.to_string()),
        user_id: claims_user_id(&claims),
        user_display_name: claims.name.clone(),
        user_email: claims_user_email(&claims),
        auth_mode: auth_mode.to_string(),
    }
}
