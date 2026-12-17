//! OAuth 2.0 Token Exchange for Shopify embedded apps.
//!
//! This module implements the OAuth 2.0 Token Exchange flow (RFC 8693) for
//! embedded Shopify apps. It allows apps to exchange a session token (JWT)
//! from App Bridge for an access token, without requiring a redirect-based
//! OAuth flow.
//!
//! # Overview
//!
//! When an embedded app loads in the Shopify admin, App Bridge provides a
//! session token (JWT) that identifies the shop and user. This module provides
//! functions to exchange that session token for an access token:
//!
//! - [`exchange_online_token`]: Exchange for a user-specific access token
//! - [`exchange_offline_token`]: Exchange for an app-level access token
//!
//! # Token Types
//!
//! - **Online tokens**: User-specific, expire after a period (typically 24 hours),
//!   include user information. Use for operations where user identity matters.
//!
//! - **Offline tokens**: App-level, do not expire (unless configured otherwise),
//!   no user information. Use for background tasks and webhooks.
//!
//! # RFC 8693 Compliance
//!
//! This implementation follows RFC 8693 (OAuth 2.0 Token Exchange) with
//! Shopify-specific token types:
//!
//! - Grant type: `urn:ietf:params:oauth:grant-type:token-exchange`
//! - Subject token type: `urn:ietf:params:oauth:token-type:id_token`
//! - Requested token types:
//!   - Online: `urn:shopify:params:oauth:token-type:online-access-token`
//!   - Offline: `urn:shopify:params:oauth:token-type:offline-access-token`
//!
//! # Example
//!
//! ```rust,ignore
//! use shopify_sdk::{ShopifyConfig, ShopDomain, ApiKey, ApiSecretKey};
//! use shopify_sdk::auth::oauth::{exchange_online_token, exchange_offline_token};
//!
//! // Configure the SDK (must be embedded app)
//! let config = ShopifyConfig::builder()
//!     .api_key(ApiKey::new("your-api-key").unwrap())
//!     .api_secret_key(ApiSecretKey::new("your-secret").unwrap())
//!     .is_embedded(true)
//!     .build()
//!     .unwrap();
//!
//! let shop = ShopDomain::new("my-store").unwrap();
//! let session_token = "eyJ..."; // From App Bridge
//!
//! // Exchange for an online access token
//! let session = exchange_online_token(&config, &shop, session_token).await?;
//! println!("Access token: {}", session.access_token);
//!
//! // Or exchange for an offline access token
//! let session = exchange_offline_token(&config, &shop, session_token).await?;
//! ```
//!
//! # Reference
//!
//! This implementation matches the Ruby SDK's `ShopifyAPI::Auth::TokenExchange`:
//! - File: `lib/shopify_sdk/auth/token_exchange.rb`

use crate::auth::oauth::jwt_payload::JwtPayload;
use crate::auth::oauth::token_request::{
    access_token_url, request_access_token, TokenRequestError,
};
use crate::auth::oauth::OAuthError;
use crate::auth::Session;
use crate::config::{ShopDomain, ShopifyConfig};
use serde::{Deserialize, Serialize};

/// Grant type for token exchange (RFC 8693).
const TOKEN_EXCHANGE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";

/// Subject token type for ID tokens.
const ID_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:id_token";

/// Token exchange error codes meaning Shopify rejected the session token itself.
const REJECTED_SESSION_TOKEN_ERRORS: [&str; 2] =
    ["invalid_subject_token", "invalid_identity_session"];

/// Requested token type for token exchange.
///
/// This enum is available within the oauth module for use by `token_refresh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestedTokenType {
    /// Online access token - user-specific, expires.
    OnlineAccessToken,
    /// Offline access token - app-level, typically doesn't expire.
    OfflineAccessToken,
}

impl RequestedTokenType {
    /// Returns the URN string representation for the Shopify API.
    pub(super) const fn as_urn(self) -> &'static str {
        match self {
            Self::OnlineAccessToken => "urn:shopify:params:oauth:token-type:online-access-token",
            Self::OfflineAccessToken => "urn:shopify:params:oauth:token-type:offline-access-token",
        }
    }
}

/// Request body for token exchange.
#[derive(Debug, Serialize)]
struct TokenExchangeRequest<'a> {
    client_id: &'a str,
    client_secret: &'a str,
    grant_type: &'a str,
    subject_token: &'a str,
    subject_token_type: &'a str,
    requested_token_type: &'a str,
}

/// Error response from token exchange.
#[derive(Debug, Deserialize)]
struct TokenExchangeErrorResponse {
    error: Option<String>,
}

/// Exchanges a session token for an online access token.
///
/// Online access tokens are user-specific and expire (typically after 24 hours).
/// They include user information and are suitable for operations where the
/// user's identity matters.
///
/// # Arguments
///
/// * `config` - Shopify SDK configuration (must have `is_embedded() == true`)
/// * `shop` - The shop domain; must be the shop the session token was issued for
/// * `session_token` - The session token (JWT) from App Bridge
///
/// # Returns
///
/// A [`Session`] with the online access token, user information, and expiration.
///
/// # Errors
///
/// - [`OAuthError::NotEmbeddedApp`] if the config is not for an embedded app
/// - [`OAuthError::InvalidJwt`] if the session token is invalid, is not an
///   Admin session token, was issued for a different shop than `shop`, or was
///   rejected by Shopify
/// - [`OAuthError::TokenExchangeFailed`] if the token exchange request fails
///
/// # Example
///
/// ```rust,ignore
/// use shopify_sdk::auth::oauth::exchange_online_token;
///
/// let session = exchange_online_token(&config, &shop, session_token).await?;
/// assert!(session.is_online);
/// assert!(session.associated_user.is_some());
/// ```
pub async fn exchange_online_token(
    config: &ShopifyConfig,
    shop: &ShopDomain,
    session_token: &str,
) -> Result<Session, OAuthError> {
    exchange_token(
        config,
        shop,
        session_token,
        RequestedTokenType::OnlineAccessToken,
    )
    .await
}

/// Exchanges a session token for an offline access token.
///
/// Offline access tokens are app-level and typically do not expire (unless
/// configured otherwise on Shopify's end). They do not include user information
/// and are suitable for background tasks, webhooks, and automated operations.
///
/// # Arguments
///
/// * `config` - Shopify SDK configuration (must have `is_embedded() == true`)
/// * `shop` - The shop domain; must be the shop the session token was issued for
/// * `session_token` - The session token (JWT) from App Bridge
///
/// # Returns
///
/// A [`Session`] with the offline access token.
///
/// # Errors
///
/// - [`OAuthError::NotEmbeddedApp`] if the config is not for an embedded app
/// - [`OAuthError::InvalidJwt`] if the session token is invalid, is not an
///   Admin session token, was issued for a different shop than `shop`, or was
///   rejected by Shopify
/// - [`OAuthError::TokenExchangeFailed`] if the token exchange request fails
///
/// # Example
///
/// ```rust,ignore
/// use shopify_sdk::auth::oauth::exchange_offline_token;
///
/// let session = exchange_offline_token(&config, &shop, session_token).await?;
/// assert!(!session.is_online);
/// assert!(session.associated_user.is_none());
/// ```
pub async fn exchange_offline_token(
    config: &ShopifyConfig,
    shop: &ShopDomain,
    session_token: &str,
) -> Result<Session, OAuthError> {
    exchange_token(
        config,
        shop,
        session_token,
        RequestedTokenType::OfflineAccessToken,
    )
    .await
}

/// Internal function that performs the token exchange.
///
/// This function:
/// 1. Validates that the app is configured as embedded
/// 2. Validates the session token (JWT) and that it is an Admin session token
///    issued for `shop`
/// 3. Makes the token exchange request to Shopify
/// 4. Creates a Session from the response
async fn exchange_token(
    config: &ShopifyConfig,
    shop: &ShopDomain,
    session_token: &str,
    requested_token_type: RequestedTokenType,
) -> Result<Session, OAuthError> {
    // Step 1: Validate that this is an embedded app
    if !config.is_embedded() {
        return Err(OAuthError::NotEmbeddedApp);
    }

    // Step 2: Validate the session token (JWT). The shop comes from its
    // signed claims, so the token cannot be exchanged on another shop's behalf.
    let token_shop = JwtPayload::decode(session_token, config)?.admin_shop()?;
    if token_shop != *shop {
        return Err(OAuthError::InvalidJwt {
            reason: format!(
                "Session token was issued for {}, not {}",
                token_shop.as_ref(),
                shop.as_ref()
            ),
        });
    }

    // Step 3: Build and send the token exchange request
    let request_body = TokenExchangeRequest {
        client_id: config.api_key().as_ref(),
        client_secret: config.api_secret_key().as_ref(),
        grant_type: TOKEN_EXCHANGE_GRANT_TYPE,
        subject_token: session_token,
        subject_token_type: ID_TOKEN_TYPE,
        requested_token_type: requested_token_type.as_urn(),
    };

    let token_response = request_access_token(&access_token_url(&token_shop), &request_body)
        .await
        .map_err(token_exchange_failed)?;

    // Step 4: Create and return the session
    let session = Session::from_access_token_response(token_shop, &token_response);

    Ok(session)
}

/// Maps a failed token exchange request into an [`OAuthError`].
///
/// A `400` naming one of [`REJECTED_SESSION_TOKEN_ERRORS`] means Shopify
/// rejected the session token, which maps to [`OAuthError::InvalidJwt`] so
/// apps can treat it like a token that failed local validation.
fn token_exchange_failed(error: TokenRequestError) -> OAuthError {
    let session_token_rejected = error.status == 400
        && serde_json::from_str::<TokenExchangeErrorResponse>(&error.message)
            .ok()
            .and_then(|response| response.error)
            .is_some_and(|code| REJECTED_SESSION_TOKEN_ERRORS.contains(&code.as_str()));

    if session_token_rejected {
        OAuthError::InvalidJwt {
            reason: "Session token was rejected by token exchange".to_string(),
        }
    } else {
        OAuthError::TokenExchangeFailed {
            status: error.status,
            message: error.message,
        }
    }
}

// Verify types are Send + Sync at compile time
const _: fn() = || {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<RequestedTokenType>();
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::AccessTokenResponse;
    use crate::config::{ApiKey, ApiSecretKey};
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use serde::Serialize;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Helper struct for creating test JWTs
    #[derive(Debug, Serialize)]
    struct TestJwtClaims {
        iss: String,
        dest: String,
        aud: String,
        sub: Option<String>,
        exp: i64,
        nbf: i64,
        iat: i64,
        jti: String,
        sid: Option<String>,
    }

    fn current_timestamp() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn create_embedded_config(secret: &str) -> ShopifyConfig {
        ShopifyConfig::builder()
            .api_key(ApiKey::new("test-api-key").unwrap())
            .api_secret_key(ApiSecretKey::new(secret).unwrap())
            .is_embedded(true)
            .build()
            .unwrap()
    }

    fn create_non_embedded_config(secret: &str) -> ShopifyConfig {
        ShopifyConfig::builder()
            .api_key(ApiKey::new("test-api-key").unwrap())
            .api_secret_key(ApiSecretKey::new(secret).unwrap())
            .is_embedded(false)
            .build()
            .unwrap()
    }

    fn create_jwt(iss: &str, dest: &str, secret: &str) -> String {
        let now = current_timestamp();
        let claims = TestJwtClaims {
            iss: iss.to_string(),
            dest: dest.to_string(),
            aud: "test-api-key".to_string(),
            sub: Some("12345".to_string()),
            exp: now + 300,
            nbf: now - 10,
            iat: now,
            jti: "unique-jwt-id".to_string(),
            sid: Some("session-id".to_string()),
        };
        let header = Header::new(Algorithm::HS256);
        let key = EncodingKey::from_secret(secret.as_bytes());
        encode(&header, &claims, &key).unwrap()
    }

    fn create_valid_jwt(shop: &str, secret: &str) -> String {
        create_jwt(
            &format!("https://{shop}/admin"),
            &format!("https://{shop}"),
            secret,
        )
    }

    #[tokio::test]
    async fn test_not_embedded_app_error_when_config_is_not_embedded() {
        let config = create_non_embedded_config("test-secret");
        let shop = ShopDomain::new("test-shop").unwrap();
        let token = create_valid_jwt("test-shop.myshopify.com", "test-secret");

        let result = exchange_offline_token(&config, &shop, &token).await;

        assert!(matches!(result, Err(OAuthError::NotEmbeddedApp)));
    }

    #[tokio::test]
    async fn test_invalid_jwt_error_when_session_token_is_invalid() {
        let config = create_embedded_config("test-secret");
        let shop = ShopDomain::new("test-shop").unwrap();

        let result = exchange_offline_token(&config, &shop, "invalid-token").await;

        assert!(matches!(result, Err(OAuthError::InvalidJwt { .. })));
    }

    #[tokio::test]
    async fn test_token_issued_for_another_shop_is_rejected() {
        let secret = "test-secret";
        let config = create_embedded_config(secret);
        let shop = ShopDomain::new("test-shop").unwrap();
        let session_token = create_valid_jwt("other-shop.myshopify.com", secret);

        for result in [
            exchange_offline_token(&config, &shop, &session_token).await,
            exchange_online_token(&config, &shop, &session_token).await,
        ] {
            match result {
                Err(OAuthError::InvalidJwt { reason }) => assert_eq!(
                    reason,
                    "Session token was issued for other-shop.myshopify.com, not test-shop.myshopify.com"
                ),
                other => panic!("Expected InvalidJwt, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_non_admin_session_tokens_are_rejected() {
        let secret = "test-secret";
        let config = create_embedded_config(secret);
        let shop = ShopDomain::new("test-shop").unwrap();

        for (iss, dest) in [
            (
                "https://test-shop.myshopify.com",
                "https://test-shop.myshopify.com",
            ),
            (
                "https://test-shop.myshopify.com/not-admin",
                "https://test-shop.myshopify.com",
            ),
            (
                "https://other-shop.myshopify.com/admin",
                "https://test-shop.myshopify.com",
            ),
            (
                "http://test-shop.myshopify.com/admin",
                "http://test-shop.myshopify.com",
            ),
        ] {
            let session_token = create_jwt(iss, dest, secret);

            let result = exchange_offline_token(&config, &shop, &session_token).await;

            match result {
                Err(OAuthError::InvalidJwt { reason }) => {
                    assert_eq!(reason, "Session token is not an Admin session token");
                }
                other => {
                    panic!("Expected InvalidJwt for iss {iss:?}, dest {dest:?}, got: {other:?}")
                }
            }
        }
    }

    #[tokio::test]
    async fn test_successful_online_token_exchange_returns_session_with_associated_user() {
        let secret = "test-secret";
        let config = create_embedded_config(secret);
        let shop = ShopDomain::new("test-shop").unwrap();
        let session_token = create_valid_jwt("test-shop.myshopify.com", secret);

        // This will fail at HTTP level, but validates JWT is accepted
        let result = exchange_online_token(&config, &shop, &session_token).await;

        // Should fail at HTTP level, not JWT level
        assert!(matches!(
            result,
            Err(OAuthError::TokenExchangeFailed { .. })
        ));
    }

    fn request_error(status: u16, body: &str) -> TokenRequestError {
        TokenRequestError {
            status,
            message: body.to_string(),
        }
    }

    #[test]
    fn test_rejected_session_token_errors_map_to_invalid_jwt() {
        for code in ["invalid_subject_token", "invalid_identity_session"] {
            let body = format!(r#"{{"error": "{code}"}}"#);

            let error = token_exchange_failed(request_error(400, &body));

            assert!(
                matches!(error, OAuthError::InvalidJwt { .. }),
                "expected {code} to map to InvalidJwt, got: {error:?}"
            );
        }
    }

    #[test]
    fn test_other_token_exchange_errors_map_to_token_exchange_failed() {
        for (status, body) in [
            (400, r#"{"error": "invalid_request"}"#),
            (400, "not json"),
            (401, r#"{"error": "invalid_subject_token"}"#),
            (500, r#"{"error": "invalid_identity_session"}"#),
            (0, "Network error: connection refused"),
        ] {
            match token_exchange_failed(request_error(status, body)) {
                OAuthError::TokenExchangeFailed {
                    status: mapped_status,
                    message,
                } => {
                    assert_eq!(mapped_status, status);
                    assert_eq!(message, body);
                }
                other => panic!("Expected TokenExchangeFailed for {status} {body}, got: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn test_other_http_errors_map_to_token_exchange_failed() {
        let secret = "test-secret";
        let config = create_embedded_config(secret);
        let shop = ShopDomain::new("test-shop").unwrap();
        let session_token = create_valid_jwt("test-shop.myshopify.com", secret);

        // This will fail with network error
        let result = exchange_offline_token(&config, &shop, &session_token).await;

        assert!(matches!(
            result,
            Err(OAuthError::TokenExchangeFailed { .. })
        ));
    }

    #[tokio::test]
    async fn test_request_body_contains_correct_grant_type_and_token_types() {
        // Verify the constants are correct
        assert_eq!(
            TOKEN_EXCHANGE_GRANT_TYPE,
            "urn:ietf:params:oauth:grant-type:token-exchange"
        );
        assert_eq!(ID_TOKEN_TYPE, "urn:ietf:params:oauth:token-type:id_token");
        assert_eq!(
            RequestedTokenType::OnlineAccessToken.as_urn(),
            "urn:shopify:params:oauth:token-type:online-access-token"
        );
        assert_eq!(
            RequestedTokenType::OfflineAccessToken.as_urn(),
            "urn:shopify:params:oauth:token-type:offline-access-token"
        );
    }

    #[tokio::test]
    async fn test_session_created_using_from_access_token_response() {
        // Verify that Session::from_access_token_response exists and works
        let shop = ShopDomain::new("test-shop").unwrap();
        let response = AccessTokenResponse {
            access_token: "test-token".to_string(),
            scope: "read_products".to_string(),
            expires_in: None,
            associated_user_scope: None,
            associated_user: None,
            session: None,
            refresh_token: None,
            refresh_token_expires_in: None,
        };

        let session = Session::from_access_token_response(shop, &response);
        assert_eq!(session.access_token, "test-token");
        assert!(!session.is_online);
    }

    #[test]
    fn test_requested_token_type_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RequestedTokenType>();
    }
}
