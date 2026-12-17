//! Shared transport for requests to a shop's OAuth access token endpoint.
//!
//! Every OAuth flow that obtains an access token (authorization code, token
//! exchange, client credentials, token refresh and token migration) posts the
//! app's client secret to `https://{shop}/admin/oauth/access_token`. They all
//! send that request through [`request_access_token`], so they share one
//! redirect policy.
//!
//! # Redirects
//!
//! Redirects are never followed. On a `307` or `308`, an HTTP client resends
//! the request body, client secret included, to the redirect target. A
//! redirect response is returned as an error naming its status and target.

use crate::auth::session::AccessTokenResponse;
use crate::config::ShopDomain;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use serde::Serialize;

/// A failed request to the access token endpoint.
///
/// Each OAuth flow maps this into its own [`OAuthError`](super::OAuthError)
/// variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TokenRequestError {
    /// HTTP status code, or `0` if no response was received.
    pub status: u16,
    /// The response body, or a description of the failure.
    pub message: String,
}

/// Returns the URL of the shop's OAuth access token endpoint.
pub(super) fn access_token_url(shop: &ShopDomain) -> String {
    format!("https://{}/admin/oauth/access_token", shop.as_ref())
}

/// Posts `body` as JSON to `url` and parses the access token response.
///
/// Redirects are not followed (see the [module documentation](self)).
///
/// # Errors
///
/// Returns a [`TokenRequestError`] with:
/// - status `0` if the HTTP client cannot be built or no response is received
/// - the response status and a message naming the target for a redirect
/// - the response status and body for any other non-success response
/// - the response status if a success response cannot be parsed
pub(super) async fn request_access_token<B>(
    url: &str,
    body: &B,
) -> Result<AccessTokenResponse, TokenRequestError>
where
    B: Serialize + Sync + ?Sized,
{
    let client = reqwest::Client::builder()
        .redirect(Policy::none())
        .build()
        .map_err(|e| TokenRequestError {
            status: 0,
            message: format!("Failed to build HTTP client: {e}"),
        })?;

    let response = client
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|e| TokenRequestError {
            status: 0,
            message: format!("Network error: {e}"),
        })?;

    let status = response.status();

    if status.is_redirection() {
        let target = response
            .headers()
            .get(LOCATION)
            .and_then(|location| location.to_str().ok())
            .unwrap_or("<no location>");
        return Err(TokenRequestError {
            status: status.as_u16(),
            message: format!(
                "Access token endpoint redirected to {target}; redirects are not followed for requests that carry the client secret"
            ),
        });
    }

    if !status.is_success() {
        return Err(TokenRequestError {
            status: status.as_u16(),
            message: response.text().await.unwrap_or_default(),
        });
    }

    response.json().await.map_err(|e| TokenRequestError {
        status: status.as_u16(),
        message: format!("Failed to parse token response: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN_PATH: &str = "/admin/oauth/access_token";

    fn token_url(server: &MockServer) -> String {
        format!("{}{TOKEN_PATH}", server.uri())
    }

    fn request_body() -> serde_json::Value {
        serde_json::json!({ "client_id": "key", "client_secret": "secret" })
    }

    #[test]
    fn test_access_token_url_uses_shop_domain() {
        let shop = ShopDomain::new("my-store").unwrap();

        assert_eq!(
            access_token_url(&shop),
            "https://my-store.myshopify.com/admin/oauth/access_token"
        );
    }

    #[tokio::test]
    async fn test_success_response_is_parsed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(body_json(request_body()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "shpat_token",
                "scope": "read_products"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = request_access_token(&token_url(&server), &request_body())
            .await
            .unwrap();

        assert_eq!(response.access_token, "shpat_token");
        assert_eq!(response.scope, "read_products");
    }

    #[tokio::test]
    async fn test_redirects_are_not_followed() {
        for status in [301, 302, 303, 307, 308] {
            let server = MockServer::start().await;
            let target = format!("{}/elsewhere", server.uri());
            Mock::given(method("POST"))
                .and(path(TOKEN_PATH))
                .respond_with(
                    ResponseTemplate::new(status).insert_header("Location", target.as_str()),
                )
                .expect(1)
                .mount(&server)
                .await;
            // The redirect target must never receive a request, whatever its method.
            Mock::given(path("/elsewhere"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;

            let error = request_access_token(&token_url(&server), &request_body())
                .await
                .unwrap_err();

            assert_eq!(error.status, status);
            assert!(
                error.message.contains(&target),
                "expected the message to name the redirect target, got: {}",
                error.message
            );
        }
    }

    #[tokio::test]
    async fn test_error_response_body_is_returned() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .respond_with(
                ResponseTemplate::new(400).set_body_string(r#"{"error":"invalid_request"}"#),
            )
            .mount(&server)
            .await;

        let error = request_access_token(&token_url(&server), &request_body())
            .await
            .unwrap_err();

        assert_eq!(
            error,
            TokenRequestError {
                status: 400,
                message: r#"{"error":"invalid_request"}"#.to_string(),
            }
        );
    }

    #[tokio::test]
    async fn test_unparseable_success_response_is_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;

        let error = request_access_token(&token_url(&server), &request_body())
            .await
            .unwrap_err();

        assert_eq!(error.status, 200);
        assert!(error.message.starts_with("Failed to parse token response"));
    }

    #[tokio::test]
    async fn test_network_error_has_status_zero() {
        // Nothing listens on port 1.
        let error = request_access_token(
            "http://127.0.0.1:1/admin/oauth/access_token",
            &request_body(),
        )
        .await
        .unwrap_err();

        assert_eq!(error.status, 0);
        assert!(error.message.starts_with("Network error"));
    }
}
