//! Decoding the H.264 video an RTSP camera sends.

use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use ap_mcp_core::Frame;
use openh264::OpenH264API;
use openh264::decoder::{Decoder, DecoderConfig, Flush};
use openh264::formats::YUVSource;
use retina::codec::VideoFrame;
use tokio::sync::watch;

const DECODE_QUEUE_FRAMES: usize = 8;

pub(super) struct Received {
    pub(super) frame: Frame,
    pub(super) at: Instant,
}

pub(super) struct Feed {
    pub(super) newest: watch::Sender<Option<Arc<Received>>>,
    pub(super) problem: watch::Sender<Option<String>>,
}

/// Closed when its connection ends, so a late decoder cannot overwrite a newer one's frames.
struct Outlet {
    open: Mutex<bool>,
    feed: Arc<Feed>,
}

impl Outlet {
    fn new(feed: Arc<Feed>) -> Self {
        Self {
            open: Mutex::new(true),
            feed,
        }
    }

    /// Returns whether the outlet is still open.
    fn publish(&self, decoded: Result<Picture, String>, at: Instant) -> bool {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if !*open {
            return false;
        }
        let sequence = self
            .feed
            .newest
            .borrow()
            .as_ref()
            .map_or(0, |last| last.frame.sequence() + 1);
        let frame = decoded.and_then(|picture| {
            Frame::new(picture.width_px, picture.height_px, sequence, picture.rgb)
                .map_err(|error| error.to_string())
        });
        match frame {
            Ok(frame) => {
                let received = Arc::new(Received { frame, at });
                self.feed.newest.send_replace(Some(received));
                self.feed.problem.send_replace(None);
            }
            Err(error) => {
                let problem = format!("its video could not be decoded: {error}");
                self.feed.problem.send_replace(Some(problem));
            }
        }
        true
    }

    fn close(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = false;
    }
}

/// Frames waiting for the decoder thread; decoding is too slow to do between network reads.
pub(super) struct DecodeQueue {
    waiting: SyncSender<(Instant, Vec<u8>)>,
    skipping: bool,
    outlet: Arc<Outlet>,
}

impl DecodeQueue {
    pub(super) fn start(feed: Arc<Feed>) -> Result<Self, String> {
        let decoder = new_h264_decoder()
            .map_err(|error| format!("the H.264 decoder could not be started: {error}"))?;
        let (waiting, compressed) = sync_channel(DECODE_QUEUE_FRAMES);
        let outlet = Arc::new(Outlet::new(feed));
        let worker_outlet = Arc::clone(&outlet);
        std::thread::Builder::new()
            .name("camera-decode".to_owned())
            .spawn(move || decode(decoder, &compressed, &worker_outlet))
            .map_err(|error| format!("the decoder thread could not be started: {error}"))?;
        Ok(Self {
            waiting,
            skipping: false,
            outlet,
        })
    }

    /// After a loss or a full queue, frames are dropped until the next key frame.
    pub(super) fn push(&mut self, frame: VideoFrame) -> Result<(), String> {
        if frame.loss() > 0 {
            self.skipping = true;
        }
        if self.skipping && !frame.is_random_access_point() {
            return Ok(());
        }
        match self.waiting.try_send((Instant::now(), frame.into_data())) {
            Ok(()) => self.skipping = false,
            Err(TrySendError::Full(_)) => self.skipping = true,
            Err(TrySendError::Disconnected(_)) => return Err("the decoder stopped".to_owned()),
        }
        Ok(())
    }

    pub(super) fn skip_to_key_frame(&mut self) {
        self.skipping = true;
    }
}

impl Drop for DecodeQueue {
    fn drop(&mut self) {
        self.outlet.close();
    }
}

struct Picture {
    width_px: u32,
    height_px: u32,
    rgb: Vec<u8>,
}

fn decode(mut decoder: Decoder, compressed: &Receiver<(Instant, Vec<u8>)>, outlet: &Outlet) {
    for (at, data) in compressed {
        let open = match decode_h264(&mut decoder, &data) {
            Ok(Some(picture)) => outlet.publish(Ok(picture), at),
            // The decoder needs more of the stream before it has a picture.
            Ok(None) => true,
            Err(error) => outlet.publish(Err(error), at),
        };
        if !open {
            return;
        }
    }
}

/// The library's default flushes after every frame, which breaks streams with B-frames.
fn new_h264_decoder() -> Result<Decoder, openh264::Error> {
    let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    Decoder::with_api_config(OpenH264API::from_source(), config)
}

fn decode_h264(decoder: &mut Decoder, data: &[u8]) -> Result<Option<Picture>, String> {
    let Some(picture) = decoder.decode(data).map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let (width_px, height_px) = picture.dimensions();
    let mut rgb = vec![0; picture.rgb8_len()];
    picture.write_rgb8(&mut rgb);
    let size = u32::try_from(width_px)
        .ok()
        .zip(u32::try_from(height_px).ok());
    let (width_px, height_px) = size.ok_or("the picture is too large")?;
    Ok(Some(Picture {
        width_px,
        height_px,
        rgb,
    }))
}
