//! Media: upload to the content repository and authenticated download of `mxc://` URIs.

use std::sync::Arc;

use reqwest::{Method, StatusCode};

use chirper_bridge::{Error, Result};

use super::rooms::segment;
use super::wire::Uploaded;
use super::{Api, Body, check};

/// The largest attachment either direction carries, in bytes (the 100 MiB the bridge allows).
pub const MAX_MEDIA_BYTES: usize = 100 << 20;

/// The server name and media id of an `mxc://` URI, when both have a sane shape.
pub fn mxc_parts(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("mxc://")?;
    let (server, media) = rest.split_once('/')?;
    let server_ok = !server.is_empty()
        && server
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    let media_ok = !media.is_empty()
        && media
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    (server_ok && media_ok).then_some((server, media))
}

impl Api {
    /// Upload a file and return its `mxc://` URI.
    pub async fn upload(&self, data: Arc<Vec<u8>>, mime: &str, file_name: &str) -> Result<String> {
        if data.len() > MAX_MEDIA_BYTES {
            return Err(Error::Unsupported("attachments larger than 100 MiB"));
        }
        let path = format!("/_matrix/media/v3/upload?filename={}", segment(file_name));
        let body = Body::Raw {
            data,
            mime: mime.to_owned(),
        };
        let uploaded: Uploaded = self.json(Method::POST, &path, body).await?;
        Ok(uploaded.content_uri)
    }

    /// Download an `mxc://` file with the access token. Files over 100 MiB are refused.
    pub async fn download(&self, uri: &str) -> Result<Vec<u8>> {
        let (server, media) = mxc_parts(uri)
            .ok_or_else(|| Error::Protocol("a media link is not an mxc URI".to_owned()))?;
        let path = format!(
            "/_matrix/client/v1/media/download/{}/{}",
            segment(server),
            segment(media)
        );
        let reply = self.request(Method::GET, &path, Body::Empty).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Err(Error::Protocol("Matrix has no such media".to_owned()));
        }
        check(&reply)?;
        if reply.body.len() > MAX_MEDIA_BYTES {
            return Err(Error::Protocol("attachment is too large".to_owned()));
        }
        Ok(reply.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mxc_uris_split_into_server_and_media() {
        assert_eq!(
            mxc_parts("mxc://matrix.org/AbC_12-x"),
            Some(("matrix.org", "AbC_12-x"))
        );
        assert_eq!(mxc_parts("https://matrix.org/x"), None);
        assert_eq!(mxc_parts("mxc://matrix.org/../etc"), None);
        assert_eq!(mxc_parts("mxc:///x"), None);
    }
}
