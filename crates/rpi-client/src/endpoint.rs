//! Server endpoint parsing and validation for HTTP(S) and Unix Domain Socket targets.

use crate::error::ClientError;
use std::{fmt, path::PathBuf, str::FromStr};
use url::Url;

/// Target endpoint for [`crate::HttpClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Endpoint {
    /// TCP HTTP or HTTPS endpoint (`http://host:port[/prefix]` or `https://host:port[/prefix]`).
    Http(Url),
    /// Local Unix Domain Socket endpoint (`unix:///path/to/rpi.sock`).
    Unix(PathBuf),
}

impl Endpoint {
    /// Parses an endpoint string (`http://...`, `https://...`, or `unix://...`).
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidEndpoint`] if the input is empty, uses an unsupported scheme,
    /// has an empty Unix socket path, or fails URL validation.
    pub fn parse(raw: &str) -> Result<Self, ClientError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ClientError::InvalidEndpoint(
                "endpoint must not be empty".into(),
            ));
        }
        if let Some(path) = trimmed.strip_prefix("unix://") {
            return Self::unix(path);
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let url = Url::parse(trimmed)
                .map_err(|err| ClientError::InvalidEndpoint(format!("invalid URL: {err}")))?;
            return Self::http(url);
        }
        Err(ClientError::InvalidEndpoint(format!(
            "unsupported endpoint scheme `{trimmed}`; expected `http://`, `https://`, or `unix://`"
        )))
    }

    /// Validates and wraps an HTTP or HTTPS [`Url`].
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidEndpoint`] if the URL scheme is not `http`/`https`, lacks a
    /// host, or contains query/fragment components.
    pub fn http(url: Url) -> Result<Self, ClientError> {
        match url.scheme() {
            "http" | "https" => {}
            other => {
                return Err(ClientError::InvalidEndpoint(format!(
                    "unsupported URL scheme `{other}`; expected `http` or `https`"
                )));
            }
        }
        if !url.has_host() {
            return Err(ClientError::InvalidEndpoint(
                "HTTP endpoint must include a host".into(),
            ));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(ClientError::InvalidEndpoint(
                "HTTP base endpoint must not contain query parameters or fragments".into(),
            ));
        }
        Ok(Self::Http(url))
    }

    /// Validates and wraps a Unix Domain Socket filesystem path.
    ///
    /// # Errors
    /// Returns [`ClientError::InvalidEndpoint`] if the path is empty or contains NUL bytes.
    pub fn unix(path: impl Into<PathBuf>) -> Result<Self, ClientError> {
        let path = path.into();
        let raw = path.as_os_str();
        if raw.is_empty() {
            return Err(ClientError::InvalidEndpoint(
                "unix endpoint must include a non-empty socket path".into(),
            ));
        }
        if raw.to_string_lossy().contains('\0') {
            return Err(ClientError::InvalidEndpoint(
                "unix endpoint path must not contain NUL bytes".into(),
            ));
        }
        Ok(Self::Unix(path))
    }
}

impl FromStr for Endpoint {
    type Err = ClientError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(url) => fmt::Display::fmt(url, f),
            Self::Unix(path) => write!(f, "unix://{}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_https_and_unix_endpoints() {
        let http = Endpoint::parse("http://127.0.0.1:4096").expect("valid http");
        assert!(matches!(http, Endpoint::Http(_)));
        assert_eq!(http.to_string(), "http://127.0.0.1:4096/");

        let https = Endpoint::parse("https://api.example.com/rpi").expect("valid https");
        assert!(matches!(https, Endpoint::Http(_)));
        assert_eq!(https.to_string(), "https://api.example.com/rpi");

        let unix = Endpoint::parse("unix:///tmp/rpi.sock").expect("valid unix");
        assert_eq!(unix, Endpoint::Unix(PathBuf::from("/tmp/rpi.sock")));
        assert_eq!(unix.to_string(), "unix:///tmp/rpi.sock");
    }

    #[test]
    fn rejects_invalid_endpoints() {
        assert!(matches!(
            Endpoint::parse(""),
            Err(ClientError::InvalidEndpoint(_))
        ));
        assert!(matches!(
            Endpoint::parse("unix://"),
            Err(ClientError::InvalidEndpoint(_))
        ));
        assert!(matches!(
            Endpoint::parse("ftp://example.com"),
            Err(ClientError::InvalidEndpoint(_))
        ));
        assert!(matches!(
            Endpoint::parse("http://127.0.0.1:4096?foo=bar"),
            Err(ClientError::InvalidEndpoint(_))
        ));
        assert!(matches!(
            Endpoint::parse("127.0.0.1:4096"),
            Err(ClientError::InvalidEndpoint(_))
        ));
    }
}
