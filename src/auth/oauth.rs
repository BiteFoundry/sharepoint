//! OAuth 2.0 interactive login flows (PKCE loopback, Device Code, Client Credentials, Direct Token),
//! backed by `bitefoundry_auth::M365AuthManager`.

use anyhow::Result;
use bitefoundry_auth::{strip_bearer_prefix, M365LoginOptions, M365Tokens};

pub use bitefoundry_auth::compute_pkce_s256;

use super::{
    env_client_secret,
    jwt::{claims_user_email, claims_user_id, parse_jwt_claims, stored_tokens_from_jwt},
    AuthManager, LoginOptions, StoredTokens,
};

impl AuthManager {
    pub async fn login(&self, opts: &LoginOptions) -> Result<StoredTokens> {
        let client_id = opts
            .client_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.client_id)
            .to_string();
        let tenant_id = opts
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.config.tenant_id)
            .to_string();

        // 1. Direct Access Token
        if let Some(raw_token) = opts
            .access_token
            .as_deref()
            .map(strip_bearer_prefix)
            .filter(|s| !s.is_empty())
        {
            let mut stored = stored_tokens_from_jwt(
                raw_token,
                None,
                None,
                &client_id,
                &tenant_id,
                "access_token",
            );
            if opts
                .client_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.client_id = client_id;
            }
            if opts
                .tenant_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some()
            {
                stored.tenant_id = tenant_id;
            }
            return self.store_tokens(stored).await;
        }

        // 2. Client Credentials (explicit option takes precedence over device_code; env var applies if not device_code)
        if let Some(secret) = opts
            .client_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let m365_tok = self
                .m365
                .login_client_credentials(Some(&client_id), Some(&tenant_id), secret)
                .await?;
            return self
                .store_tokens(m365_to_stored_tokens(m365_tok, "client_credentials", None))
                .await;
        }

        if !opts.device_code {
            if let Some(secret) = env_client_secret() {
                let m365_tok = self
                    .m365
                    .login_client_credentials(Some(&client_id), Some(&tenant_id), &secret)
                    .await?;
                return self
                    .store_tokens(m365_to_stored_tokens(m365_tok, "client_credentials", None))
                    .await;
            }
        }

        let m365_opts = M365LoginOptions {
            client_id: Some(client_id),
            tenant_id: Some(tenant_id),
            scopes: None,
            loopback_port: opts.port,
            callback_timeout: None,
        };

        // 3. Device Code Flow
        if opts.device_code {
            let m365_tok = self
                .m365
                .login_device_code(&m365_opts, |prompt| {
                    eprintln!("\n[Microsoft SharePoint / OneDrive Login - Device Code]");
                    eprintln!("Open the following URL in your browser and enter the code:");
                    eprintln!("  URL : {}", prompt.verification_uri);
                    eprintln!("  Code: {}", prompt.user_code);
                    if let Some(msg) = prompt.message.as_deref().filter(|s| !s.trim().is_empty()) {
                        eprintln!("  {}", msg.trim());
                    }
                    eprintln!();
                })
                .await?;
            return self
                .store_tokens(m365_to_stored_tokens(m365_tok, "device_code", None))
                .await;
        }

        // 4. Interactive Browser Flow (Authorization Code + PKCE)
        eprintln!("\n[Microsoft SharePoint / OneDrive Login - Browser Auth (PKCE)]");
        eprintln!("Opening browser for Microsoft Entra ID authentication...");
        let m365_tok = self.m365.login_pkce_loopback(&m365_opts).await?;
        self.store_tokens(m365_to_stored_tokens(m365_tok, "pkce", None))
            .await
    }
}

pub(super) fn m365_to_stored_tokens(
    tok: M365Tokens,
    auth_mode: &str,
    previous: Option<&StoredTokens>,
) -> StoredTokens {
    let claims = parse_jwt_claims(&tok.access_token).unwrap_or_default();
    let user_id = previous
        .and_then(|p| p.user_id.clone())
        .or_else(|| claims_user_id(&claims));
    let user_display_name = previous
        .and_then(|p| p.user_display_name.clone())
        .or_else(|| claims.name.clone());
    let user_email = previous
        .and_then(|p| p.user_email.clone())
        .or_else(|| claims_user_email(&claims))
        .or(tok.account_hint);
    StoredTokens {
        access_token: tok.access_token,
        refresh_token: tok
            .refresh_token
            .or_else(|| previous.and_then(|p| p.refresh_token.clone())),
        expires_at: tok.expires_at_unix,
        client_id: tok.client_id,
        tenant_id: tok.tenant_id,
        user_id,
        user_display_name,
        user_email,
        auth_mode: auth_mode.to_string(),
    }
}

pub(super) fn stored_to_m365_tokens(tok: &StoredTokens) -> M365Tokens {
    M365Tokens {
        access_token: tok.access_token.clone(),
        refresh_token: tok.refresh_token.clone(),
        expires_at_unix: tok.expires_at,
        scope: None,
        tenant_id: tok.tenant_id.clone(),
        client_id: tok.client_id.clone(),
        account_hint: tok.user_email.clone(),
    }
}
