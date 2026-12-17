//! Where requests for a shop are sent.
//!
//! Every request the SDK sends to Shopify for a shop (Admin API, Storefront
//! API and the OAuth access token requests) is routed by [`ShopEndpoint`], so
//! they all honor [`ShopifyConfig::api_host`] the same way.

use crate::config::{ShopDomain, ShopifyConfig};

/// The base URI and `Host` header for requests to a shop.
///
/// Requests go to the shop's own domain, or to the configured
/// [`api_host`](ShopifyConfig::api_host) with the shop's domain sent as the
/// `Host` header. The app's own [`host`](ShopifyConfig::host) is never used:
/// these requests carry access tokens and the API secret key.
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
}

#[cfg(test)]
mod tests {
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
}
