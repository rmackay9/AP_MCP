//! Where an RTSP camera is.

use std::fmt;
use std::str::FromStr;

use percent_encoding::percent_decode_str;
use url::Url;

pub(in crate::camera) const SCHEME: &str = "rtsp";
pub(in crate::camera) const EXAMPLE: &str = "rtsp://192.168.144.25:8554/main.264";

/// An RTSP camera's address. The login is held apart so it is never shown or logged.
#[derive(Clone, PartialEq, Eq)]
pub struct RtspAddress {
    pub(super) url: Url,
    pub(super) login: Option<Login>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Login {
    pub(super) username: String,
    pub(super) password: String,
}

impl FromStr for RtspAddress {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        // The address is never repeated in an error: it may hold a password.
        let mut url = Url::parse(text)
            .map_err(|error| format!("not an RTSP address ({error}): use {EXAMPLE}"))?;
        if url.scheme() != SCHEME {
            return Err(format!("not an RTSP address: use {EXAMPLE}"));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(format!("the camera address has no host: use {EXAMPLE}"));
        }
        let decode = |part: &str| percent_decode_str(part).decode_utf8_lossy().into_owned();
        let has_login = !url.username().is_empty() || url.password().is_some();
        let login = has_login.then(|| Login {
            username: decode(url.username()),
            password: decode(url.password().unwrap_or_default()),
        });
        // Neither can fail on an address that has a host.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        Ok(Self { url, login })
    }
}

impl fmt::Display for RtspAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.url)
    }
}

impl fmt::Debug for RtspAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let login = if self.login.is_some() {
            " with a login"
        } else {
            ""
        };
        write!(f, "{}{login}", self.url)
    }
}
