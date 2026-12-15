//! The cameras the server can read. Each kind of camera is a module here
//! that implements [`FrameSource`], and a variant of [`CameraSpec`].

mod rtsp;

use std::str::FromStr;
use std::sync::Arc;

use ap_mcp_core::FrameSource;

pub use rtsp::RtspAddress;
use rtsp::RtspCamera;

/// The camera the server was asked to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraSpec {
    /// A camera or video server that speaks RTSP.
    Rtsp(RtspAddress),
}

impl FromStr for CameraSpec {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let scheme = text.split_once("://").map_or("", |(scheme, _)| scheme);
        match scheme.to_ascii_lowercase().as_str() {
            rtsp::SCHEME => text.parse().map(Self::Rtsp),
            // The address is never repeated in an error: it may hold a password.
            _ => Err(format!("not a camera address: use {}", rtsp::EXAMPLE)),
        }
    }
}

impl CameraSpec {
    /// Starts reading the camera. Must be called inside the async runtime.
    pub fn open(&self) -> Arc<dyn FrameSource> {
        match self {
            Self::Rtsp(address) => Arc::new(RtspCamera::spawn(address.clone())),
        }
    }
}
