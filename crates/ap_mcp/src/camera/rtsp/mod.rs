//! A camera read over RTSP, played in the background so the newest frame is ready when asked.

mod address;
mod decode;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use ap_mcp_core::{CameraError, Frame, FrameSource};
use async_trait::async_trait;
use futures::StreamExt;
use retina::client::{
    Credentials, Demuxed, PlayOptions, Session, SessionOptions, SetupOptions, TcpTransportOptions,
    Transport, UdpTransportOptions,
};
use retina::codec::{CodecItem, FrameFormat};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use address::RtspAddress;
pub(super) use address::{EXAMPLE, SCHEME};
use decode::{DecodeQueue, Feed, Received};

const USER_AGENT: &str = concat!("ap_mcp/", env!("CARGO_PKG_VERSION"));
const H264: &str = "h264";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const VIDEO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRAME_AGE: Duration = Duration::from_secs(2);
const FRAME_WAIT: Duration = Duration::from_secs(5);
const RECONNECT_FIRST_WAIT: Duration = Duration::from_secs(1);
const RECONNECT_MAX_WAIT: Duration = Duration::from_secs(10);
const RECONNECT_WAIT_GROWTH: u32 = 2;
const STEADY_PLAY: Duration = Duration::from_secs(10);
const UNSUPPORTED_TRANSPORT: u16 = 461;
const MAX_ERRORS_IN_A_ROW: u32 = 30;

pub(crate) struct RtspCamera {
    address: RtspAddress,
    newest: watch::Receiver<Option<Arc<Received>>>,
    problem: watch::Receiver<Option<String>>,
    reader: JoinHandle<()>,
}

impl RtspCamera {
    /// Must be called inside the async runtime.
    pub(crate) fn spawn(address: RtspAddress) -> Self {
        let (newest_sender, newest) = watch::channel(None);
        let (problem_sender, problem) = watch::channel(None);
        let feed = Arc::new(Feed {
            newest: newest_sender,
            problem: problem_sender,
        });
        let reader = tokio::spawn(read(address.clone(), feed));
        Self {
            address,
            newest,
            problem,
            reader,
        }
    }
}

impl Drop for RtspCamera {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[async_trait]
impl FrameSource for RtspCamera {
    fn name(&self) -> &str {
        "RTSP"
    }

    async fn latest_frame(&self) -> Result<Frame, CameraError> {
        let mut newest = self.newest.clone();
        let new_enough = |received: &Option<Arc<Received>>| {
            received
                .as_ref()
                .is_some_and(|received| received.at.elapsed() <= MAX_FRAME_AGE)
        };
        // Copied after the channel is let go of, so the decoder is not held up.
        let received = match tokio::time::timeout(FRAME_WAIT, newest.wait_for(new_enough)).await {
            Ok(Ok(received)) => received.clone(),
            _ => None,
        };
        if let Some(received) = received {
            return Ok(received.frame.clone());
        }
        let why = self
            .problem
            .borrow()
            .as_ref()
            .map_or(String::new(), |problem| format!(": {problem}"));
        Err(CameraError::Unavailable(format!(
            "{} sent no picture in the last {} s{why}",
            self.address,
            FRAME_WAIT.as_secs()
        )))
    }
}

async fn read(address: RtspAddress, feed: Arc<Feed>) {
    let mut wait = None;
    let mut transport = VideoTransport::Tcp;
    loop {
        let stop = play(&address, transport, &feed).await;
        let error = stop.why;
        if stop.transport_refused {
            let asked = transport;
            transport = asked.other();
            if asked == VideoTransport::Tcp {
                tracing::info!("camera {address}: {error}; asking for the video over UDP");
                continue;
            }
        }
        let this_wait = next_wait(wait, stop.played_for);
        wait = Some(this_wait);
        tracing::warn!(
            "camera {address}: {error}; trying again in {} s",
            this_wait.as_secs()
        );
        feed.problem.send_replace(Some(error));
        tokio::time::sleep(this_wait).await;
    }
}

fn next_wait(last_wait: Option<Duration>, played_for: Duration) -> Duration {
    match last_wait {
        Some(last_wait) if played_for < STEADY_PLAY => {
            (last_wait * RECONNECT_WAIT_GROWTH).min(RECONNECT_MAX_WAIT)
        }
        _ => RECONNECT_FIRST_WAIT,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VideoTransport {
    Tcp,
    Udp,
}

impl VideoTransport {
    fn other(self) -> Self {
        match self {
            Self::Tcp => Self::Udp,
            Self::Udp => Self::Tcp,
        }
    }
}

impl fmt::Display for VideoTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tcp => "inside the RTSP connection",
            Self::Udp => "over UDP",
        })
    }
}

struct Stop {
    why: String,
    transport_refused: bool,
    played_for: Duration,
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self {
            why,
            transport_refused: false,
            played_for: Duration::ZERO,
        }
    }
}

/// The first line of an RTSP error; the lines after it only name the connection.
fn brief(error: retina::Error) -> String {
    let text = error.to_string();
    text.lines().next().unwrap_or_default().to_owned()
}

async fn play(address: &RtspAddress, transport: VideoTransport, feed: &Arc<Feed>) -> Stop {
    let playing = match tokio::time::timeout(CONNECT_TIMEOUT, connect(address, transport)).await {
        Ok(Ok(playing)) => playing,
        Ok(Err(stop)) => return stop,
        Err(_) => {
            let seconds = CONNECT_TIMEOUT.as_secs();
            return format!("it did not answer within {seconds} s").into();
        }
    };
    tracing::info!("camera {address}: playing H.264 video {transport}");
    let started = Instant::now();
    let why = pass_frames(address, playing, feed).await;
    Stop {
        why,
        transport_refused: false,
        played_for: started.elapsed(),
    }
}

async fn connect(address: &RtspAddress, transport: VideoTransport) -> Result<Demuxed, Stop> {
    let credentials = address.login.as_ref().map(|login| Credentials {
        username: login.username.clone(),
        password: login.password.clone(),
    });
    let options = SessionOptions::default()
        .creds(credentials)
        .user_agent(USER_AGENT.to_owned());
    let mut session = Session::describe(address.url.clone(), options)
        .await
        .map_err(brief)?;

    let streams = session.streams();
    let playable = |stream: &retina::client::Stream| {
        stream.media() == "video" && stream.encoding_name() == H264
    };
    let Some(index) = streams.iter().position(playable) else {
        let offered: Vec<_> = streams.iter().map(|s| s.encoding_name()).collect();
        return Err(format!("it offers no H.264 video, only {}", offered.join(", ")).into());
    };
    let transport = match transport {
        VideoTransport::Tcp => Transport::Tcp(TcpTransportOptions::default()),
        VideoTransport::Udp => Transport::Udp(UdpTransportOptions::default()),
    };
    let setup = SetupOptions::default()
        .transport(transport)
        .frame_format(FrameFormat::SIMPLE);
    session.setup(index, setup).await.map_err(|error| Stop {
        transport_refused: error.status_code() == Some(UNSUPPORTED_TRANSPORT),
        ..brief(error).into()
    })?;
    let playing = session
        .play(PlayOptions::default())
        .await
        .and_then(Session::demuxed)
        .map_err(brief)?;
    Ok(playing)
}

/// Returns why the stream stopped.
async fn pass_frames(address: &RtspAddress, mut playing: Demuxed, feed: &Arc<Feed>) -> String {
    let mut queue = match DecodeQueue::start(Arc::clone(feed)) {
        Ok(queue) => queue,
        Err(why) => return why,
    };
    feed.problem.send_replace(None);
    let mut errors_in_a_row = 0;
    let mut last_video = Instant::now();
    loop {
        let deadline = last_video + VIDEO_TIMEOUT;
        let item = match tokio::time::timeout_at(deadline, playing.next()).await {
            Ok(Some(item)) => item,
            Ok(None) => return "it ended the stream".to_owned(),
            Err(_) => return format!("it sent no video for {} s", VIDEO_TIMEOUT.as_secs()),
        };
        match item {
            Ok(CodecItem::VideoFrame(frame)) => {
                errors_in_a_row = 0;
                last_video = Instant::now();
                if let Err(why) = queue.push(frame) {
                    return why;
                }
            }
            Ok(_) => {}
            // One bad packet spoils the frames up to the next key frame, not the stream.
            Err(error) => {
                errors_in_a_row += 1;
                if errors_in_a_row >= MAX_ERRORS_IN_A_ROW {
                    return brief(error);
                }
                tracing::debug!("camera {address}: {}", brief(error));
                queue.skip_to_key_frame();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_to_connect_again_grows_until_a_stream_has_played_steadily() {
        let seconds = Duration::from_secs;
        let failed_at_once = Duration::ZERO;
        assert_eq!(next_wait(None, failed_at_once), seconds(1));
        assert_eq!(next_wait(Some(seconds(1)), failed_at_once), seconds(2));
        assert_eq!(next_wait(Some(seconds(8)), failed_at_once), seconds(10));
        assert_eq!(next_wait(Some(seconds(10)), seconds(9)), seconds(10));
        assert_eq!(next_wait(Some(seconds(10)), seconds(10)), seconds(1));
    }
}
