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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_gives_the_host_the_port_and_the_stream() {
        let address: RtspAddress = "rtsp://192.168.144.25:8554/main.264".parse().unwrap();
        assert_eq!(address.to_string(), "rtsp://192.168.144.25:8554/main.264");
        assert!(address.login.is_none());
        let address: RtspAddress = "rtsp://camera.local/live".parse().unwrap();
        assert_eq!(address.url.port_or_known_default(), None);
        assert_eq!(address.to_string(), "rtsp://camera.local/live");
    }

    #[test]
    fn a_login_is_taken_out_of_the_address_and_never_shown() {
        let address: RtspAddress = "rtsp://pilot:p%40ss%3Aword@10.0.0.2/cam".parse().unwrap();
        assert_eq!(address.to_string(), "rtsp://10.0.0.2/cam");
        assert_eq!(format!("{address:?}"), "rtsp://10.0.0.2/cam with a login");
        let login = address.login.unwrap();
        assert_eq!(
            (login.username.as_str(), login.password.as_str()),
            ("pilot", "p@ss:word")
        );

        let no_password: RtspAddress = "rtsp://pilot@10.0.0.2/cam".parse().unwrap();
        assert_eq!(no_password.login.unwrap().password, "");
        let no_username: RtspAddress = "rtsp://:word@10.0.0.2/cam".parse().unwrap();
        assert_eq!(no_username.to_string(), "rtsp://10.0.0.2/cam");
        assert_eq!(no_username.login.unwrap().password, "word");
    }

    #[test]
    fn an_address_that_is_not_an_rtsp_camera_is_refused_with_an_example() {
        for (text, reason) in [
            ("192.168.1.10:8554", "not an RTSP address"),
            ("http://192.168.1.10/video", "not an RTSP address"),
            ("rtsp:///video", "has no host"),
        ] {
            let error = text.parse::<RtspAddress>().unwrap_err();
            assert!(error.contains(reason), "{text}: {error}");
            assert!(error.contains(EXAMPLE), "{error}");
        }
    }

    #[test]
    fn a_refused_address_does_not_show_its_password() {
        for text in [
            "rtsp://pilot:s3cret@host:bad/cam",
            "http://pilot:s3cret@host/cam",
        ] {
            let error = text.parse::<RtspAddress>().unwrap_err();
            assert!(!error.contains("s3cret"), "{error}");
        }
    }
}
