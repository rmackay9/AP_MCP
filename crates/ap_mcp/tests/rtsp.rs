//! Reads a camera from an RTSP server inside the test, which sends the fake camera's frames
//! as H.264 over RTP, the way an IP camera does.

// Helper functions in an integration test are not seen as test code by clippy.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::net::SocketAddr;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ap_mcp::camera::CameraSpec;
use ap_mcp_core::{
    CameraError, FAKE_CAMERA_HEIGHT_PX, FAKE_CAMERA_SHAPES, FAKE_CAMERA_WIDTH_PX, FakeCamera,
    Frame, FrameSource,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use openh264::encoder::Encoder;
use openh264::formats::{RgbSliceU8, YUVBuffer};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, watch};

const FRAME_PERIOD: Duration = Duration::from_millis(100);
/// On H.264's 90 kHz RTP clock.
const RTP_TICKS_PER_FRAME: u32 = 9_000;
const PAYLOAD_TYPE: u8 = 96;
const RTP_HEADER_BYTES: usize = 12;
const RTP_VERSION_2: u8 = 0x80;
const RTP_MARKER_BIT: u8 = 0x80;
const RTP_SOURCE_ID: u32 = 1;
const BYTES_PER_PIXEL: usize = 3;
const MAX_PACKET_BYTES: usize = u16::MAX as usize;
const COLOUR_TOLERANCE: u8 = 40;
/// Longer than the camera's own wait for a first frame.
const PATIENCE: Duration = Duration::from_secs(20);
const LONGER_THAN_CONNECTING: Duration = Duration::from_secs(11);
/// A square in the top left corner tells connections apart.
const SESSION_PATCH_PX: u32 = 32;
const FIRST_SESSION_RGB: [u8; 3] = [255, 255, 255];
const LATER_SESSION_RGB: [u8; 3] = [255, 255, 0];
const LOGIN: &str = "pilot:p@ss";
const LOGIN_IN_ADDRESS: &str = "pilot:p%40ss@";

const DESCRIPTION: &str = "v=0\r\n\
    o=- 0 0 IN IP4 127.0.0.1\r\n\
    s=fake camera\r\n\
    t=0 0\r\n\
    m=video 0 RTP/AVP 96\r\n\
    a=rtpmap:96 H264/90000\r\n\
    a=fmtp:96 packetization-mode=1\r\n\
    a=control:trackID=0\r\n";

struct FakeRtspServer {
    port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<String>>>,
    hang_ups: watch::Sender<u32>,
}

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Tcp,
    OnlyUdp,
    WantsLogin,
    OutOfService,
    StallsAtSetup,
}

/// `_reports` only holds the port after the video's, which the server tells the client is its.
struct UdpVideo {
    video: UdpSocket,
    _reports: UdpSocket,
    to: SocketAddr,
}

impl UdpVideo {
    async fn to_port(client_port: u16) -> Self {
        loop {
            let video = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let port = video.local_addr().unwrap().port();
            let Some(next) = port.checked_add(1) else {
                continue;
            };
            if let Ok(reports) = UdpSocket::bind(("127.0.0.1", next)).await {
                let to = SocketAddr::from(([127, 0, 0, 1], client_port));
                return Self {
                    video,
                    _reports: reports,
                    to,
                };
            }
        }
    }

    fn port(&self) -> u16 {
        self.video.local_addr().unwrap().port()
    }
}

impl FakeRtspServer {
    async fn start() -> Self {
        Self::start_as(Behaviour::Tcp).await
    }

    async fn start_as(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (hang_ups, _) = watch::channel(0);
        let server = Self {
            port,
            connections: Arc::clone(&connections),
            requests: Arc::clone(&requests),
            hang_ups: hang_ups.clone(),
        };
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let earlier = connections.fetch_add(1, Ordering::Relaxed);
                let patch_rgb = if earlier == 0 {
                    FIRST_SESSION_RGB
                } else {
                    LATER_SESSION_RGB
                };
                tokio::spawn(serve(
                    socket,
                    behaviour,
                    patch_rgb,
                    Arc::clone(&requests),
                    hang_ups.subscribe(),
                ));
            }
        });
        server
    }

    /// `login` is empty or like `user:word@`.
    fn camera(&self, login: &str) -> Arc<dyn FrameSource> {
        let address = format!("rtsp://{login}127.0.0.1:{}/cam", self.port);
        address.parse::<CameraSpec>().unwrap().open()
    }

    fn hang_up(&self) {
        self.hang_ups.send_modify(|count| *count += 1);
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    async fn wait_until(&self, what: &str, seen: impl Fn(&Self) -> bool) {
        let wait = async {
            while !seen(self) {
                tokio::time::sleep(FRAME_PERIOD).await;
            }
        };
        if tokio::time::timeout(PATIENCE, wait).await.is_err() {
            panic!("{what} never happened");
        }
    }
}

async fn serve(
    socket: TcpStream,
    behaviour: Behaviour,
    patch_rgb: [u8; 3],
    seen: Arc<Mutex<Vec<String>>>,
    mut hang_up: watch::Receiver<u32>,
) {
    let (reader, mut writer) = socket.into_split();
    let (sender, mut requests) = mpsc::unbounded_channel();
    tokio::spawn(read_requests(reader, sender));
    let mut stream: Option<H264Stream> = None;
    let mut udp: Option<UdpVideo> = None;
    let mut tick = tokio::time::interval(FRAME_PERIOD);
    loop {
        tokio::select! {
            _ = hang_up.changed() => return,
            request = requests.recv() => {
                let Some(request) = request else { return };
                seen.lock().unwrap().push(request.clone());
                let method = request.split(' ').next().unwrap();
                if behaviour == Behaviour::StallsAtSetup && method == "SETUP" {
                    continue;
                }
                let mut status = "200 OK";
                let login = format!("Basic {}", BASE64.encode(LOGIN));
                let logged_in = find_header(&request, "Authorization") == Some(login.as_str());
                let extra = match method {
                    _ if behaviour == Behaviour::WantsLogin && !logged_in => {
                        status = "401 Unauthorized";
                        "WWW-Authenticate: Basic realm=\"camera\"\r\n".to_owned()
                    }
                    "DESCRIBE" if behaviour == Behaviour::OutOfService => {
                        status = "503 Service Unavailable";
                        String::new()
                    }
                    "OPTIONS" => "Public: OPTIONS, DESCRIBE, SETUP, PLAY, TEARDOWN\r\n".to_owned(),
                    "DESCRIBE" => format!(
                        "Content-Type: application/sdp\r\nContent-Length: {}\r\n",
                        DESCRIPTION.len()
                    ),
                    "SETUP" => {
                        let asked = header(&request, "Transport");
                        let client_port = asked
                            .split_once("client_port=")
                            .map(|(_, ports)| ports.split('-').next().unwrap().parse().unwrap());
                        match (behaviour, client_port) {
                            (Behaviour::OnlyUdp, None) => {
                                status = "461 Unsupported Transport";
                                String::new()
                            }
                            (_, None) => "Session: 1;timeout=60\r\n\
                                Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n".to_owned(),
                            (_, Some(client_port)) => {
                                let sockets = UdpVideo::to_port(client_port).await;
                                let port = sockets.port();
                                udp = Some(sockets);
                                format!(
                                    "Session: 1;timeout=60\r\nTransport: RTP/AVP/UDP;unicast;\
                                     client_port={client_port}-{};server_port={port}-{}\r\n",
                                    client_port + 1,
                                    port + 1
                                )
                            }
                        }
                    }
                    "PLAY" => {
                        let mut playing = H264Stream::new(patch_rgb);
                        if let Some(udp) = &udp {
                            // A client that joins a UDP stream starts in the middle of a frame.
                            let stray = playing.end_of_an_earlier_frame();
                            udp.video.send_to(&stray, udp.to).await.unwrap();
                        }
                        stream = Some(playing);
                        "Session: 1\r\n".to_owned()
                    }
                    _ => "Session: 1\r\n".to_owned(),
                };
                let described = method == "DESCRIBE" && status == "200 OK";
                let body = if described { DESCRIPTION } else { "" };
                let sequence = header(&request, "CSeq");
                let reply = format!("RTSP/1.0 {status}\r\nCSeq: {sequence}\r\n{extra}\r\n{body}");
                if writer.write_all(reply.as_bytes()).await.is_err() {
                    return;
                }
            }
            _ = tick.tick(), if stream.is_some() => {
                let packets = stream.as_mut().unwrap().next_frame().await;
                for packet in packets {
                    if let Some(udp) = &udp {
                        udp.video.send_to(&packet, udp.to).await.unwrap();
                        continue;
                    }
                    // RTP inside RTSP: a dollar sign, the channel and the length.
                    let length = u16::try_from(packet.len()).unwrap().to_be_bytes();
                    let mut framed = vec![b'$', 0, length[0], length[1]];
                    framed.extend(packet);
                    if writer.write_all(&framed).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// Passes on each request and drops the reports a client sends inside the connection.
async fn read_requests(reader: OwnedReadHalf, requests: mpsc::UnboundedSender<String>) {
    let mut reader = BufReader::new(reader);
    loop {
        let Ok(first) = reader.read_u8().await else {
            return;
        };
        if first == b'$' {
            let _channel = reader.read_u8().await;
            let Ok(length) = reader.read_u16().await else {
                return;
            };
            let mut report = vec![0; usize::from(length)];
            if reader.read_exact(&mut report).await.is_err() {
                return;
            }
            continue;
        }
        let mut request = String::from(char::from(first));
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            request.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        if requests.send(request).is_err() {
            return;
        }
    }
}

fn find_header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim)
}

fn header<'a>(request: &'a str, name: &str) -> &'a str {
    find_header(request, name).unwrap_or_else(|| panic!("no {name} in {request:?}"))
}

struct H264Stream {
    camera: FakeCamera,
    patch_rgb: [u8; 3],
    encoder: Encoder,
    frames: u32,
    packets: u16,
}

impl H264Stream {
    fn new(patch_rgb: [u8; 3]) -> Self {
        Self {
            camera: FakeCamera::new(),
            patch_rgb,
            encoder: Encoder::new().unwrap(),
            frames: 0,
            packets: 0,
        }
    }

    fn end_of_an_earlier_frame(&mut self) -> Vec<u8> {
        // A fragment (type 28) of a picture slice, with neither its start nor its end bit set.
        self.packet(0, false, &[0x7c, 0x05, 1, 2, 3])
    }

    fn packet(&mut self, timestamp_ticks: u32, ends_frame: bool, payload: &[u8]) -> Vec<u8> {
        let marker = if ends_frame { RTP_MARKER_BIT } else { 0 };
        let mut packet = vec![RTP_VERSION_2, marker | PAYLOAD_TYPE];
        packet.extend(self.packets.to_be_bytes());
        packet.extend(timestamp_ticks.to_be_bytes());
        packet.extend(RTP_SOURCE_ID.to_be_bytes());
        packet.extend(payload);
        self.packets = self.packets.wrapping_add(1);
        packet
    }

    async fn next_frame(&mut self) -> Vec<Vec<u8>> {
        let frame = self.camera.latest_frame().await.unwrap();
        let size = (frame.width_px() as usize, frame.height_px() as usize);
        let mut rgb = frame.rgb().to_vec();
        let patch_px = SESSION_PATCH_PX as usize;
        for y_px in 0..patch_px {
            let row = y_px * size.0 * BYTES_PER_PIXEL;
            let (pixels, _) =
                rgb[row..row + patch_px * BYTES_PER_PIXEL].as_chunks_mut::<BYTES_PER_PIXEL>();
            pixels.fill(self.patch_rgb);
        }
        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&rgb, size));
        let encoded = self.encoder.encode(&yuv).unwrap().to_vec();
        self.frames += 1;
        let timestamp_ticks = self.frames * RTP_TICKS_PER_FRAME;

        let parts = split_at_start_codes(&encoded);
        let last = parts.len() - 1;
        let mut packets = Vec::new();
        for (index, part) in parts.into_iter().enumerate() {
            let packet_bytes = part.len() + RTP_HEADER_BYTES;
            assert!(packet_bytes <= MAX_PACKET_BYTES, "{packet_bytes} bytes");
            packets.push(self.packet(timestamp_ticks, index == last, part));
        }
        packets
    }
}

fn split_at_start_codes(encoded: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= encoded.len() {
        if encoded[at..at + 3] == [0, 0, 1] {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut parts = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(encoded.len(), |next| next - 3);
        let part = &encoded[*start..end];
        // A four-byte start code leaves its first zero on the part before it.
        let part = part
            .strip_suffix(&[0])
            .filter(|_| end != encoded.len())
            .unwrap_or(part);
        parts.push(part);
    }
    parts
}

fn close(seen: [u8; 3], sent: [u8; 3]) -> bool {
    seen.iter()
        .zip(sent)
        .all(|(seen, sent)| seen.abs_diff(sent) <= COLOUR_TOLERANCE)
}

async fn frame_where(camera: &Arc<dyn FrameSource>, wanted: impl Fn(&Frame) -> bool) -> Frame {
    let wait = async {
        loop {
            if let Ok(frame) = camera.latest_frame().await
                && wanted(&frame)
            {
                return frame;
            }
            tokio::time::sleep(FRAME_PERIOD).await;
        }
    };
    tokio::time::timeout(PATIENCE, wait)
        .await
        .expect("no such frame")
}

fn session_patch(frame: &Frame) -> [u8; 3] {
    let middle_px = SESSION_PATCH_PX / 2;
    frame.pixel(middle_px, middle_px).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_read_over_rtsp_shows_what_the_camera_sent() {
    let server = FakeRtspServer::start().await;
    let camera = server.camera("");
    assert_eq!(camera.name(), "RTSP");

    let frame = camera.latest_frame().await.unwrap();
    assert_eq!(frame.width_px(), FAKE_CAMERA_WIDTH_PX);
    assert_eq!(frame.height_px(), FAKE_CAMERA_HEIGHT_PX);
    for shape in FAKE_CAMERA_SHAPES {
        let x_px = (shape.left_px + shape.right_px) / 2;
        let y_px = (shape.top_px + shape.bottom_px) / 2;
        let seen = frame.pixel(x_px, y_px).unwrap();
        assert!(close(seen, shape.rgb), "{}: {seen:?}", shape.name);
    }

    frame_where(&camera, |later| later.sequence() > frame.sequence()).await;
    assert_eq!(server.connections(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_only_sends_video_over_udp_is_read_that_way() {
    let server = FakeRtspServer::start_as(Behaviour::OnlyUdp).await;
    let camera = server.camera("");

    let frame = frame_where(&camera, |_| true).await;
    assert_eq!(frame.width_px(), FAKE_CAMERA_WIDTH_PX);
    let square = FAKE_CAMERA_SHAPES[0];
    let seen = frame
        .pixel(square.left_px + 10, square.top_px + 10)
        .unwrap();
    assert!(close(seen, square.rgb), "{seen:?}");
    let requests = server.requests();
    let setups: Vec<_> = requests.iter().filter(|r| r.starts_with("SETUP")).collect();
    assert!(setups[0].contains("RTP/AVP/TCP"), "{setups:?}");
    assert!(setups[1].contains("client_port="), "{setups:?}");
    // The piece of a frame it joined in the middle of was skipped, not treated as a failure.
    frame_where(&camera, |later| later.sequence() > frame.sequence()).await;
    assert_eq!(server.connections(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_camera_is_read_again_after_its_stream_drops() {
    let server = FakeRtspServer::start().await;
    let camera = server.camera("");
    let before = frame_where(&camera, |_| true).await;
    assert!(close(session_patch(&before), FIRST_SESSION_RGB));

    server.hang_up();
    let after = frame_where(&camera, |f| close(session_patch(f), LATER_SESSION_RGB)).await;
    assert!(after.sequence() > before.sequence());
    assert_eq!(server.connections(), 2);
}

#[tokio::test]
async fn a_camera_that_stops_answering_while_connecting_is_connected_to_again() {
    let server = FakeRtspServer::start_as(Behaviour::StallsAtSetup).await;
    let _camera = server.camera("");
    let asked_to_set_up =
        |server: &FakeRtspServer| server.requests().iter().any(|r| r.starts_with("SETUP"));
    server.wait_until("SETUP", asked_to_set_up).await;

    // Time is moved on, not waited out, to keep the test short.
    tokio::time::pause();
    tokio::time::advance(LONGER_THAN_CONNECTING).await;
    tokio::time::resume();
    server
        .wait_until("a second connection", |server| server.connections() >= 2)
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_sent_only_when_the_camera_asks_and_is_never_shown() {
    let server = FakeRtspServer::start_as(Behaviour::WantsLogin).await;
    let address = format!("rtsp://{LOGIN_IN_ADDRESS}127.0.0.1:{}/cam", server.port);
    let spec: CameraSpec = address.parse().unwrap();
    let shown = format!("{spec:?}");
    assert!(
        !shown.contains("p@ss") && !shown.contains("p%40ss"),
        "{shown}"
    );

    // A frame arrives only if the server was given the login, with %40 read as @.
    let camera = spec.open();
    frame_where(&camera, |_| true).await;
    let requests = server.requests();
    assert!(requests[0].starts_with("DESCRIBE rtsp://127.0.0.1:"));
    assert_eq!(find_header(&requests[0], "Authorization"), None);
    for request in &requests {
        let line = request.lines().next().unwrap();
        assert!(!line.contains("pilot") && !line.contains("ss@"), "{line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_camera_that_refuses_is_explained_without_its_password() {
    let server = FakeRtspServer::start_as(Behaviour::OutOfService).await;
    let camera = server.camera(LOGIN_IN_ADDRESS);

    let error = camera.latest_frame().await.unwrap_err();
    assert!(matches!(error, CameraError::Unavailable(_)), "{error:?}");
    let said = error.to_string();
    let address = format!("rtsp://127.0.0.1:{}/cam", server.port);
    assert!(said.contains(&address), "{said}");
    assert!(said.contains("503"), "{said}");
    assert!(!said.contains("p@ss") && !said.contains("p%40ss"), "{said}");
}

struct Executable {
    child: Arc<Mutex<Child>>,
    stdin: ChildStdin,
    stdout: StdBufReader<ChildStdout>,
}

impl Executable {
    fn start(camera: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ap_mcp"))
            .args(["--no-param-docs", "--connection", "udpin:127.0.0.1:0"])
            .args(["--camera", camera])
            .env_remove("AP_MCP_CONNECTION")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = StdBufReader::new(child.stdout.take().unwrap());
        let child = Arc::new(Mutex::new(child));
        // A read from an executable that never answers ends when it is killed.
        let watched = Arc::downgrade(&child);
        std::thread::spawn(move || {
            std::thread::sleep(PATIENCE);
            if let Some(child) = watched.upgrade() {
                let _ = child.lock().unwrap().kill();
            }
        });
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn request(&mut self, message: &Value) -> Value {
        self.send(message);
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}"))
    }
}

impl Drop for Executable {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn ask_the_executable_for_a_picture(address: &str) -> Value {
    let mut server = Executable::start(address);
    let initialized = server.request(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}
        }
    }));
    assert!(initialized["result"].is_object(), "{initialized}");
    server.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let call = json!({"name": "get_camera_image", "arguments": {}});
    server.request(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": call}))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_executable_sends_a_picture_from_its_rtsp_camera_without_a_vehicle() {
    let server = FakeRtspServer::start().await;
    let address = format!("rtsp://127.0.0.1:{}/cam", server.port);
    let reply = tokio::task::spawn_blocking(move || ask_the_executable_for_a_picture(&address))
        .await
        .unwrap();
    let result = &reply["result"];
    assert_ne!(result["isError"], true, "{reply}");

    let content = result["content"].as_array().unwrap();
    let kinds: Vec<&str> = content
        .iter()
        .map(|c| c["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["text", "text", "image"]);
    let said = content[0]["text"].as_str().unwrap();
    assert!(
        said.contains("640 by 480 pixel picture from the RTSP camera"),
        "{said}"
    );
    assert_eq!(content[2]["mimeType"], "image/jpeg");
    let jpeg = BASE64.decode(content[2]["data"].as_str().unwrap()).unwrap();
    let picture = image::load_from_memory(&jpeg).unwrap();
    assert_eq!(
        (picture.width(), picture.height()),
        (FAKE_CAMERA_WIDTH_PX, FAKE_CAMERA_HEIGHT_PX)
    );
    assert!(result.get("structuredContent").is_none(), "{result}");
}
