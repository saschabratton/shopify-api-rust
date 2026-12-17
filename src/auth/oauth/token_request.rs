//! Shared transport for requests to a shop's OAuth access token endpoint.
//!
//! Every OAuth flow that obtains an access token (authorization code, token
//! exchange, client credentials, token refresh and token migration) posts the
//! app's client secret to the shop's `/admin/oauth/access_token`. They all
//! send that request through [`request_access_token`], so they share one
//! redirect policy and one route.
//!
//! # Route
//!
//! The request goes where the shop's API requests go (see [`ShopEndpoint`]):
//! the shop's own domain, or the configured
//! [`api_host`](crate::config::ShopifyConfig::api_host) over HTTP/1.1 with the
//! shop's domain as the `Host` header.
//!
//! # Redirects
//!
//! Redirects are never followed. On a `307` or `308`, an HTTP client resends
//! the request body, client secret included, to the redirect target. A
//! redirect response is returned as an error naming its status and the
//! target's origin. The rest of the target is left out of the error, since a
//! sign-in or signed URL may carry credentials in it.

use crate::auth::session::AccessTokenResponse;
use crate::clients::ShopEndpoint;
use crate::config::{ShopDomain, ShopifyConfig};
use reqwest::header::{HeaderValue, HOST, LOCATION};
use reqwest::redirect::Policy;
use reqwest::Url;
use serde::Serialize;

/// Path of a shop's OAuth access token endpoint.
const ACCESS_TOKEN_PATH: &str = "/admin/oauth/access_token";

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

/// Returns the URL of the access token endpoint at `endpoint`.
fn access_token_url(endpoint: &ShopEndpoint) -> String {
    format!("{}{ACCESS_TOKEN_PATH}", endpoint.base_uri)
}

/// Describes the target of a redirect from `request_url` for an error
/// message.
///
/// Only the target's origin (scheme, host and port) is kept: its userinfo,
/// path, query and fragment may carry credentials. A relative `location` is
/// resolved against `request_url`.
fn redirect_target(request_url: &Url, location: Option<&HeaderValue>) -> String {
    let Some(location) = location else {
        return "<no location>".to_string();
    };
    let origin = std::str::from_utf8(location.as_bytes())
        .ok()
        .and_then(|location| request_url.join(location).ok())
        .map(|target| target.origin());
    match origin {
        Some(origin) if origin.is_tuple() => origin.ascii_serialization(),
        _ => "<unrecognized location>".to_string(),
    }
}

/// Posts `body` as JSON to `shop`'s access token endpoint and parses the
/// access token response.
///
/// The request is routed like the shop's API requests and never follows
/// redirects (see the [module documentation](self)).
///
/// # Errors
///
/// Returns a [`TokenRequestError`] with:
/// - status `0` if the HTTP client cannot be built or no response is received
/// - the response status and a message naming the target's origin for a
///   redirect
/// - the response status and body for any other non-success response
/// - the response status if a success response cannot be parsed
pub(super) async fn request_access_token<B>(
    config: &ShopifyConfig,
    shop: &ShopDomain,
    body: &B,
) -> Result<AccessTokenResponse, TokenRequestError>
where
    B: Serialize + Sync + ?Sized,
{
    let endpoint = ShopEndpoint::new(shop, Some(config));
    let client = client_builder(&endpoint)
        .build()
        .map_err(|e| TokenRequestError {
            status: 0,
            message: format!("Failed to build HTTP client: {e}"),
        })?;
    post_token_request(&client, &endpoint, body).await
}

/// Returns a builder for the HTTP client that sends access token requests to
/// `endpoint`: the endpoint's protocol settings, and redirects never followed.
///
/// Tests build their client from this too, adding only `no_proxy()`, so they
/// exercise the configuration production uses.
fn client_builder(endpoint: &ShopEndpoint) -> reqwest::ClientBuilder {
    endpoint.client_builder().redirect(Policy::none())
}

/// Posts `body` as JSON with `client` to the access token endpoint at
/// `endpoint` and parses the access token response.
///
/// See [`request_access_token`] for the errors.
async fn post_token_request<B>(
    client: &reqwest::Client,
    endpoint: &ShopEndpoint,
    body: &B,
) -> Result<AccessTokenResponse, TokenRequestError>
where
    B: Serialize + Sync + ?Sized,
{
    let mut request = client.post(access_token_url(endpoint)).json(body);
    if let Some(host) = &endpoint.host_header {
        request = request.header(HOST, host);
    }

    let response = request.send().await.map_err(|e| TokenRequestError {
        status: 0,
        message: format!("Network error: {e}"),
    })?;

    let status = response.status();

    if status.is_redirection() {
        let target = redirect_target(response.url(), response.headers().get(LOCATION));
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
    use crate::clients::test_support::{capture_client_hello, offers_alpn};
    use crate::config::{ApiKey, ApiSecretKey, HostUrl};
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN_PATH: &str = "/admin/oauth/access_token";

    fn endpoint(base_uri: impl Into<String>, host_header: Option<&str>) -> ShopEndpoint {
        ShopEndpoint {
            base_uri: base_uri.into(),
            host_header: host_header.map(str::to_string),
        }
    }

    fn request_body() -> serde_json::Value {
        serde_json::json!({ "client_id": "key", "client_secret": "secret" })
    }

    /// Posts a token request with the production client, minus system proxy
    /// settings, so an `HTTP_PROXY` or `ALL_PROXY` in the environment cannot
    /// divert requests meant for a loopback test server.
    async fn post(endpoint: &ShopEndpoint) -> Result<AccessTokenResponse, TokenRequestError> {
        let client = client_builder(endpoint).no_proxy().build().unwrap();
        post_token_request(&client, endpoint, &request_body()).await
    }

    fn config(api_host: Option<&str>) -> ShopifyConfig {
        let mut builder = ShopifyConfig::builder()
            .api_key(ApiKey::new("key").unwrap())
            .api_secret_key(ApiSecretKey::new("secret").unwrap())
            .host(HostUrl::new("https://myapp.example.com").unwrap());
        if let Some(api_host) = api_host {
            builder = builder.api_host(HostUrl::new(api_host).unwrap());
        }
        builder.build().unwrap()
    }

    #[test]
    fn test_access_token_url_uses_shop_domain() {
        let shop = ShopDomain::new("my-store").unwrap();
        let endpoint = ShopEndpoint::new(&shop, Some(&config(None)));

        assert_eq!(
            access_token_url(&endpoint),
            "https://my-store.myshopify.com/admin/oauth/access_token"
        );
        assert_eq!(endpoint.host_header, None);
    }

    #[test]
    fn test_access_token_url_uses_api_host_with_shop_as_host_header() {
        let shop = ShopDomain::new("my-store").unwrap();
        let endpoint =
            ShopEndpoint::new(&shop, Some(&config(Some("https://shopify-proxy.internal"))));

        assert_eq!(
            access_token_url(&endpoint),
            "https://shopify-proxy.internal/admin/oauth/access_token"
        );
        assert_eq!(
            endpoint.host_header.as_deref(),
            Some("my-store.myshopify.com")
        );
    }

    #[tokio::test]
    async fn test_host_header_is_sent_when_given() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(header("host", "my-store.myshopify.com"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "shpat_token",
                "scope": "read_products"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = post(&endpoint(server.uri(), Some("my-store.myshopify.com")))
            .await
            .unwrap();

        assert_eq!(response.access_token, "shpat_token");
    }

    #[tokio::test]
    async fn test_host_header_requests_only_offer_http1() {
        let client_hello = capture_client_hello(|url| async move {
            post(&endpoint(url, Some("my-store.myshopify.com"))).await
        })
        .await;

        assert!(offers_alpn(&client_hello, &["http/1.1"]));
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

        let response = post(&endpoint(server.uri(), None)).await.unwrap();

        assert_eq!(response.access_token, "shpat_token");
        assert_eq!(response.scope, "read_products");
    }

    #[test]
    fn test_redirect_target_is_reduced_to_its_origin() {
        let request_url = Url::parse("https://proxy.internal/admin/oauth/access_token").unwrap();
        let cases = [
            (
                "https://user:pass@sso.example.com/login?token=secret#frag",
                "https://sso.example.com",
            ),
            (
                "https://sso.example.com:8443/signed?sig=secret",
                "https://sso.example.com:8443",
            ),
            ("/login?token=secret", "https://proxy.internal"),
            ("//other.example/path?sig=secret", "https://other.example"),
            (
                "https://sso.example.com/ünïcode?sig=secret",
                "https://sso.example.com",
            ),
            ("http://[invalid", "<unrecognized location>"),
            ("mailto:someone@example.com", "<unrecognized location>"),
        ];

        for (location, expected) in cases {
            let location = HeaderValue::from_bytes(location.as_bytes()).unwrap();
            assert_eq!(
                redirect_target(&request_url, Some(&location)),
                expected,
                "for location {location:?}"
            );
        }
        assert_eq!(redirect_target(&request_url, None), "<no location>");
    }

    #[tokio::test]
    async fn test_redirects_are_not_followed() {
        for status in [301, 302, 303, 307, 308] {
            let server = MockServer::start().await;
            let target = format!("{}/elsewhere?token=leaked#leaked", server.uri());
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

            let error = post(&endpoint(server.uri(), None)).await.unwrap_err();

            assert_eq!(error.status, status);
            assert!(
                error.message.contains(&server.uri()),
                "expected the message to name the redirect target's origin, got: {}",
                error.message
            );
            assert!(
                !error.message.contains("/elsewhere") && !error.message.contains("leaked"),
                "expected the message to omit the rest of the redirect target, got: {}",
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

        let error = post(&endpoint(server.uri(), None)).await.unwrap_err();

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

        let error = post(&endpoint(server.uri(), None)).await.unwrap_err();

        assert_eq!(error.status, 200);
        assert!(error.message.starts_with("Failed to parse token response"));
    }

    #[tokio::test]
    async fn test_network_error_has_status_zero() {
        // Nothing listens on port 1.
        let error = post(&endpoint("http://127.0.0.1:1", None))
            .await
            .unwrap_err();

        assert_eq!(error.status, 0);
        assert!(error.message.starts_with("Network error"));
    }
}
