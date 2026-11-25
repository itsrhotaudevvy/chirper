//! The web requests the Meta drivers make: a page load with the account's cookies, and the mapping of
//! a response status onto the bridge's errors.

use std::collections::BTreeMap;
use std::time::Duration;

use chirper_bridge::Error;
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};

use crate::page::USER_AGENT;

/// How long a rate-limited request waits when the server does not say.
const DEFAULT_RETRY: Duration = Duration::from_secs(60);

/// The `cookie` header for a set of cookies, in name order.
pub fn cookie_header(cookies: &BTreeMap<String, String>) -> String {
    cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The bridge error a non-success answer means, or `None` when the answer is a success.
pub fn status_error(status: StatusCode, headers: &HeaderMap) -> Option<Error> {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Some(Error::Auth(format!(
            "the request refused the cookies (HTTP {})",
            status.as_u16()
        )));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry = headers
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.parse::<u64>().ok())
            .map_or(DEFAULT_RETRY, Duration::from_secs);
        return Some(Error::RateLimited {
            retry_after_ms: u64::try_from(retry.as_millis()).unwrap_or(u64::MAX),
        });
    }
    if status.is_server_error() {
        return Some(Error::Network(format!(
            "the request failed (HTTP {})",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Some(Error::Protocol(format!(
            "the request answered HTTP {}",
            status.as_u16()
        )));
    }
    None
}

/// Load a page as the logged-in browser would and return its body.
///
/// A login page the server redirects to ends up here as a page without an account, which the page
/// parsers report as an authentication failure.
pub async fn get_page(
    http: &reqwest::Client,
    url: &str,
    cookies: &BTreeMap<String, String>,
) -> Result<String, Error> {
    let response = http
        .get(url)
        .header(reqwest::header::COOKIE, cookie_header(cookies))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .send()
        .await
        .map_err(|err| Error::Network(format!("loading {url}: {err}")))?;
    if let Some(err) = status_error(response.status(), response.headers()) {
        return Err(err);
    }
    response
        .text()
        .await
        .map_err(|err| Error::Network(format!("reading {url}: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_sent_in_name_order() {
        let cookies = BTreeMap::from([
            ("xs".to_owned(), "b".to_owned()),
            ("c_user".to_owned(), "a".to_owned()),
        ]);
        assert_eq!(cookie_header(&cookies), "c_user=a; xs=b");
    }

    #[test]
    fn statuses_map_onto_the_bridge_errors() {
        let headers = HeaderMap::new();
        assert!(status_error(StatusCode::OK, &headers).is_none());
        assert!(matches!(
            status_error(StatusCode::FORBIDDEN, &headers),
            Some(Error::Auth(_))
        ));
        assert!(matches!(
            status_error(StatusCode::BAD_GATEWAY, &headers),
            Some(Error::Network(_))
        ));
        assert!(matches!(
            status_error(StatusCode::NOT_FOUND, &headers),
            Some(Error::Protocol(_))
        ));
        assert!(matches!(
            status_error(StatusCode::TOO_MANY_REQUESTS, &headers),
            Some(Error::RateLimited {
                retry_after_ms: 60_000
            })
        ));
    }
}
