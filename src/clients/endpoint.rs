//! Where requests for a shop are sent.
//!
//! Every request the SDK sends to Shopify for a shop (Admin API, Storefront
//! API and the OAuth access token requests) is routed by [`ShopEndpoint`] and
//! sent by a client from [`ShopEndpoint::client_builder`], so they all honor
//! [`ShopifyConfig::api_host`] the same way.

use crate::config::{ShopDomain, ShopifyConfig};

/// The base URI and `Host` header for requests to a shop.
///
/// Requests go to the shop's own domain, or to the configured
/// [`api_host`](ShopifyConfig::api_host) over HTTP/1.1 with the shop's domain
/// sent as the `Host` header. The app's own [`host`](ShopifyConfig::host) is
/// never used: these requests carry access tokens and the API secret key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShopEndpoint {
    /// `https://{api_host host and port, or shop domain}`, without a trailing
    /// slash.
    pub base_uri: String,
    /// The shop's domain, to send as the `Host` header when the request goes
    /// to the `api_host`.
    pub host_header: Option<String>,
}

impl ShopEndpoint {
    /// Returns where requests for `shop` are sent under `config`.
    pub fn new(shop: &ShopDomain, config: Option<&ShopifyConfig>) -> Self {
        config.and_then(ShopifyConfig::api_host).map_or_else(
            || Self {
                base_uri: format!("https://{}", shop.as_ref()),
                host_header: None,
            },
            |api_host| Self {
                base_uri: format!("https://{}", api_host.authority()),
                host_header: Some(shop.as_ref().to_string()),
            },
        )
    }

    /// Returns a builder for the HTTP client that sends requests to this
    /// endpoint.
    ///
    /// When there is a `Host` header to send, the client only speaks
    /// HTTP/1.1, where the `Host` header names the request's target. Over
    /// HTTP/2 the target is the `:authority` pseudo-header, which comes from
    /// the URL and so would name the `api_host` rather than the shop, and a
    /// client must not send a `Host` header that differs from it (RFC 9113,
    /// section 8.3.1). Requests to the shop's own domain negotiate the
    /// protocol as usual.
    pub fn client_builder(&self) -> reqwest::ClientBuilder {
        let builder = reqwest::Client::builder();
        if self.host_header.is_some() {
            builder.http1_only()
        } else {
            builder
        }
    }
}

/// Helpers for tests that check which protocols a client offers.
#[cfg(test)]
pub mod test_support {
    use std::future::Future;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    /// Returns the TLS `ClientHello` that `send` sends when it requests the
    /// `https` URL it is given.
    ///
    /// The URL points at a local listener that reads the `ClientHello` and
    /// then closes the connection, so the request fails.
    pub async fn capture_client_hello<F, Fut>(send: F) -> Vec<u8>
    where
        F: FnOnce(String) -> Fut,
        Fut: Future,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let read_client_hello = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            // A TLS record header ends with the length of the record.
            let mut header = [0; 5];
            stream.read_exact(&mut header).await.unwrap();
            let mut client_hello = vec![0; usize::from(u16::from_be_bytes([header[3], header[4]]))];
            stream.read_exact(&mut client_hello).await.unwrap();
            client_hello
        };

        let (client_hello, _) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(read_client_hello, send(url))
        })
        .await
        .expect("no TLS ClientHello was received");
        client_hello
    }

    /// Returns whether `client_hello` offers exactly `protocols`, in order,
    /// through ALPN (RFC 7301).
    pub fn offers_alpn(client_hello: &[u8], protocols: &[&str]) -> bool {
        let list: Vec<u8> = protocols
            .iter()
            .flat_map(|protocol| {
                std::iter::once(u8::try_from(protocol.len()).unwrap()).chain(protocol.bytes())
            })
            .collect();
        let list_len = u16::try_from(list.len()).unwrap();
        // Extension type 16 (ALPN), extension length, list length, list.
        let extension = [
            &16_u16.to_be_bytes()[..],
            &(list_len + 2).to_be_bytes(),
            &list_len.to_be_bytes(),
            &list,
        ]
        .concat();
        client_hello
            .windows(extension.len())
            .any(|window| window == extension)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{capture_client_hello, offers_alpn};
    use super::*;
    use crate::config::{ApiKey, ApiSecretKey, HostUrl};

    fn config(host: Option<&str>, api_host: Option<&str>) -> ShopifyConfig {
        let mut builder = ShopifyConfig::builder()
            .api_key(ApiKey::new("key").unwrap())
            .api_secret_key(ApiSecretKey::new("secret").unwrap());
        if let Some(host) = host {
            builder = builder.host(HostUrl::new(host).unwrap());
        }
        if let Some(api_host) = api_host {
            builder = builder.api_host(HostUrl::new(api_host).unwrap());
        }
        builder.build().unwrap()
    }

    fn shop() -> ShopDomain {
        ShopDomain::new("my-store").unwrap()
    }

    #[test]
    fn test_requests_go_to_the_shop_without_config() {
        assert_eq!(
            ShopEndpoint::new(&shop(), None),
            ShopEndpoint {
                base_uri: "https://my-store.myshopify.com".to_string(),
                host_header: None,
            }
        );
    }

    #[test]
    fn test_requests_go_to_the_shop_when_only_the_app_host_is_set() {
        let config = config(Some("https://myapp.example.com"), None);

        assert_eq!(
            ShopEndpoint::new(&shop(), Some(&config)),
            ShopEndpoint {
                base_uri: "https://my-store.myshopify.com".to_string(),
                host_header: None,
            }
        );
    }

    #[test]
    fn test_requests_go_to_the_api_host_with_the_shop_as_host_header() {
        let config = config(
            Some("https://myapp.example.com"),
            Some("https://shopify-proxy.internal"),
        );

        assert_eq!(
            ShopEndpoint::new(&shop(), Some(&config)),
            ShopEndpoint {
                base_uri: "https://shopify-proxy.internal".to_string(),
                host_header: Some("my-store.myshopify.com".to_string()),
            }
        );
    }

    #[test]
    fn test_requests_go_to_the_api_host_port_over_https() {
        for (api_host, base_uri) in [
            (
                "https://shopify-proxy.internal:8443",
                "https://shopify-proxy.internal:8443",
            ),
            (
                "http://shopify-proxy.internal:8080/",
                "https://shopify-proxy.internal:8080",
            ),
            (
                "https://shopify-proxy.internal:443",
                "https://shopify-proxy.internal",
            ),
            (
                "http://shopify-proxy.internal",
                "https://shopify-proxy.internal",
            ),
            ("https://[::1]:8443", "https://[::1]:8443"),
            ("https://[::1]", "https://[::1]"),
        ] {
            let config = config(None, Some(api_host));

            assert_eq!(
                ShopEndpoint::new(&shop(), Some(&config)).base_uri,
                base_uri,
                "api_host {api_host}"
            );
        }
    }

    async fn client_hello_from(endpoint: &ShopEndpoint) -> Vec<u8> {
        let client = endpoint.client_builder().build().unwrap();
        capture_client_hello(|url| client.get(url).send()).await
    }

    #[tokio::test]
    async fn test_requests_to_the_shop_offer_http2_and_http1() {
        let endpoint = ShopEndpoint::new(&shop(), None);

        let client_hello = client_hello_from(&endpoint).await;

        assert!(offers_alpn(&client_hello, &["h2", "http/1.1"]));
    }

    #[tokio::test]
    async fn test_requests_to_the_api_host_only_offer_http1() {
        let config = config(None, Some("https://shopify-proxy.internal"));
        let endpoint = ShopEndpoint::new(&shop(), Some(&config));

        let client_hello = client_hello_from(&endpoint).await;

        assert!(offers_alpn(&client_hello, &["http/1.1"]));
    }
}
