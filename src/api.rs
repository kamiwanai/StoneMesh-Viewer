// Local HTTP API for agents. Bound to 127.0.0.1 only, started with --api.
mod compare_http;
mod stdio;
mod stdio_protocol;
mod transport;
use crate::{
    compare::{CompareError, CompareStatus},
    graphics::{Camera, Renderer},
    json::{self, Json},
};
use std::{
    cell::RefCell,
    ffi::OsString,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const DEFAULT_PORT: u16 = 17865;
pub const WAKE: u32 = WM_APP + 20;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_HEADER: usize = 64 << 10;
const MAX_BODY: usize = 1 << 20;
const DEFAULT_SHOT_SIDE: u32 = 512;

// Low-resolution presets keep agent image payloads small; width/height can
// still override them when a task genuinely needs more pixels.
fn resolution_side(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "thumb" => Some(256),
        "low" => Some(512),
        "medium" => Some(768),
        "high" => Some(1024),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    pub port: Option<u16>,
    pub headless: bool,
    pub stdio: bool,
    pub path: Option<PathBuf>,
}

fn default_port() -> Result<u16, String> {
    match std::env::var("STONEMESH_API_PORT") {
        Ok(value) if !value.trim().is_empty() => parse_port(value.trim()),
        _ => Ok(DEFAULT_PORT),
    }
}

fn parse_port(value: &str) -> Result<u16, String> {
    value
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| format!("invalid API port: {value}"))
}

pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Options, String> {
    let mut options = Options {
        port: None,
        headless: false,
        stdio: false,
        path: None,
    };
    let mut api_requested = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str();
        match text {
            Some("--api") => {
                api_requested = true;
                if options.port.is_none() {
                    options.port = Some(default_port()?);
                }
            }
            Some("--headless") => {
                options.headless = true;
            }
            Some("--stdio") => {
                options.stdio = true;
            }
            Some("--api-port") => {
                api_requested = true;
                let value = args
                    .next()
                    .ok_or_else(|| "--api-port requires a port number".to_owned())?;
                let value = value
                    .to_str()
                    .ok_or_else(|| "API port must be a number from 1 to 65535".to_owned())?;
                options.port = Some(parse_port(value)?);
            }
            Some(value) if value.starts_with("--api-port=") => {
                api_requested = true;
                options.port = Some(parse_port(&value["--api-port=".len()..])?);
            }
            Some("--") => {
                if let Some(path) = args.next() {
                    if options.path.replace(PathBuf::from(path)).is_some() {
                        return Err("only one model or folder path can be opened".into());
                    }
                }
                if args.next().is_some() {
                    return Err("only one model or folder path can be opened".into());
                }
            }
            Some(value) if value.starts_with("--") => {
                return Err(format!("unknown option: {value}"));
            }
            _ => {
                if options.path.replace(PathBuf::from(&arg)).is_some() {
                    return Err("only one model or folder path can be opened".into());
                }
            }
        }
    }
    if options.stdio && api_requested {
        return Err("--stdio cannot be combined with --api or --api-port".into());
    }
    if options.headless && !options.stdio && options.port.is_none() {
        options.port = Some(default_port()?);
    }
    Ok(options)
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn query(&self, key: &str) -> Option<&str> {
        self.query
            .iter()
            .find_map(|(name, value)| (name == key).then_some(value.as_str()))
    }

    pub fn json(&self) -> Result<Json, Response> {
        if self.body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Json::Obj(vec![]));
        }
        let text = std::str::from_utf8(&self.body)
            .map_err(|_| Response::error(400, "invalid_json", "request body is not UTF-8"))?;
        json::parse(text).map_err(|error| Response::error(400, "invalid_json", error))
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

impl Response {
    pub fn json(status: u16, value: &Json) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: value.stringify().into_bytes(),
            headers: Vec::new(),
        }
    }

    pub fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self::json(
            status,
            &Json::Obj(vec![(
                "error".into(),
                Json::Obj(vec![
                    ("code".into(), Json::Str(code.into())),
                    ("message".into(), Json::Str(message.into())),
                ]),
            )]),
        )
    }

    pub fn png(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            content_type: "image/png",
            body,
            headers: Vec::new(),
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct CameraPatch {
    pub reset: bool,
    pub yaw_deg: Option<f32>,
    pub pitch_deg: Option<f32>,
    pub zoom: Option<f32>,
    pub pan_x: Option<f32>,
    pub pan_y: Option<f32>,
}

fn preset(name: &str) -> Option<(f32, f32)> {
    let default = Camera::default();
    Some(
        match name.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "default" | "iso" | "three_quarter" | "threequarter" => {
                (default.yaw.to_degrees(), default.pitch.to_degrees())
            }
            "front" => (0., 0.),
            "back" => (180., 0.),
            "left" => (-90., 0.),
            "right" => (90., 0.),
            "top" => (0., 89.9),
            "bottom" => (0., -89.9),
            _ => return None,
        },
    )
}

fn normalize_deg(value: f32) -> f32 {
    let mut value = value % 360.;
    if value > 180. {
        value -= 360.;
    } else if value <= -180. {
        value += 360.;
    }
    value
}

fn parse_bool_value(value: &str, key: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(format!("{key} must be true or false")),
    }
}

fn parse_f32_value(value: &str, key: &str) -> Result<f32, String> {
    let parsed: f32 = value
        .trim()
        .parse()
        .map_err(|_| format!("{key} must be a number"))?;
    if !parsed.is_finite() {
        return Err(format!("{key} must be finite"));
    }
    Ok(parsed)
}

fn json_f32(value: &Json, key: &str) -> Result<Option<f32>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(number))
            if number.is_finite() && *number >= f32::MIN as f64 && *number <= f32::MAX as f64 =>
        {
            Ok(Some(*number as f32))
        }
        Some(_) => Err(format!("{key} must be a number")),
    }
}

fn json_opt_f32(value: &Json, names: &[&str]) -> Result<Option<f32>, String> {
    for name in names {
        if let Some(found) = json_f32(value, name)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn json_opt_bool(value: &Json, names: &[&str]) -> Result<Option<bool>, String> {
    for name in names {
        match value.get(name) {
            None | Some(Json::Null) => {}
            Some(Json::Bool(found)) => return Ok(Some(*found)),
            Some(_) => return Err(format!("{name} must be true or false")),
        }
    }
    Ok(None)
}

fn json_opt_str<'a>(value: &'a Json, key: &str) -> Result<Option<&'a str>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(text)) => Ok(Some(text.as_str())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn patch_from_values(
    preset_name: Option<&str>,
    reset: Option<bool>,
    yaw_deg: Option<f32>,
    pitch_deg: Option<f32>,
    zoom: Option<f32>,
    pan_x: Option<f32>,
    pan_y: Option<f32>,
) -> Result<CameraPatch, String> {
    let mut patch = CameraPatch {
        reset: reset.unwrap_or(false),
        yaw_deg,
        pitch_deg,
        zoom,
        pan_x,
        pan_y,
    };
    if let Some(name) = preset_name {
        let (yaw, pitch) = preset(name).ok_or_else(|| {
            format!(
                "unknown camera preset: {name} (use default, front, back, left, right, top, or bottom)"
            )
        })?;
        // A preset replaces the angle; explicit yaw/pitch fields still win.
        if patch.yaw_deg.is_none() {
            patch.yaw_deg = Some(yaw);
        }
        if patch.pitch_deg.is_none() {
            patch.pitch_deg = Some(pitch);
        }
    }
    Ok(patch)
}

impl CameraPatch {
    pub fn is_empty(&self) -> bool {
        !self.reset
            && self.yaw_deg.is_none()
            && self.pitch_deg.is_none()
            && self.zoom.is_none()
            && self.pan_x.is_none()
            && self.pan_y.is_none()
    }

    pub fn from_json(value: &Json) -> Result<Self, String> {
        if !matches!(value, Json::Obj(_)) {
            return Err("request body must be a JSON object".into());
        }
        let preset_name = json_opt_str(value, "preset")?;
        patch_from_values(
            preset_name,
            json_opt_bool(value, &["reset_camera", "reset"])?,
            json_opt_f32(value, &["yaw_deg", "yaw"])?,
            json_opt_f32(value, &["pitch_deg", "pitch"])?,
            json_f32(value, "zoom")?,
            json_f32(value, "pan_x")?,
            json_f32(value, "pan_y")?,
        )
    }

    pub fn from_query(query: &[(String, String)]) -> Result<Self, String> {
        let get = |key: &str| {
            query
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value.as_str()))
        };
        let get_number = |names: &[&str]| -> Result<Option<f32>, String> {
            for name in names {
                if let Some(value) = get(name) {
                    return parse_f32_value(value, name).map(Some);
                }
            }
            Ok(None)
        };
        let get_bool = |names: &[&str]| -> Result<Option<bool>, String> {
            for name in names {
                if let Some(value) = get(name) {
                    return parse_bool_value(value, name).map(Some);
                }
            }
            Ok(None)
        };
        patch_from_values(
            get("preset"),
            get_bool(&["reset_camera", "reset"])?,
            get_number(&["yaw_deg", "yaw"])?,
            get_number(&["pitch_deg", "pitch"])?,
            get_number(&["zoom"])?,
            get_number(&["pan_x"])?,
            get_number(&["pan_y"])?,
        )
    }

    pub fn apply(&self, camera: &mut Camera) -> bool {
        if self.is_empty() {
            return false;
        }
        if self.reset {
            *camera = Camera::default();
        }
        if let Some(yaw) = self.yaw_deg {
            camera.yaw = normalize_deg(yaw).to_radians();
        }
        if let Some(pitch) = self.pitch_deg {
            camera.pitch = pitch.clamp(-89.9, 89.9).to_radians();
        }
        if let Some(zoom) = self.zoom {
            camera.zoom = zoom.clamp(0.03, 80.);
        }
        if let Some(x) = self.pan_x {
            camera.x = x.clamp(-10., 10.);
        }
        if let Some(y) = self.pan_y {
            camera.y = y.clamp(-10., 10.);
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShotOptions {
    pub width: u32,
    pub height: u32,
    pub textures: Option<bool>,
    pub edges: Option<bool>,
    pub save: Option<String>,
    pub camera: CameraPatch,
}

impl Default for ShotOptions {
    fn default() -> Self {
        Self {
            width: DEFAULT_SHOT_SIDE,
            height: DEFAULT_SHOT_SIDE,
            textures: None,
            edges: None,
            save: None,
            camera: CameraPatch::default(),
        }
    }
}

impl ShotOptions {
    pub fn from_json(value: &Json) -> Result<Self, String> {
        let mut options = Self::default();
        if !matches!(value, Json::Obj(_)) {
            return Err("request body must be a JSON object".into());
        }
        options.camera = CameraPatch::from_json(value)?;
        if let Some(name) = json_opt_str(value, "resolution")? {
            let side = resolution_side(name)
                .ok_or_else(|| "resolution must be thumb, low, medium, or high".to_owned())?;
            options.width = side;
            options.height = side;
        }
        match value.get("width") {
            None | Some(Json::Null) => {}
            Some(field) => {
                let width = field
                    .as_i64()
                    .filter(|width| (16..=4096).contains(width))
                    .ok_or_else(|| "width must be an integer from 16 to 4096".to_owned())?;
                options.width = width as u32;
            }
        }
        match value.get("height") {
            None | Some(Json::Null) => {}
            Some(field) => {
                let height = field
                    .as_i64()
                    .filter(|height| (16..=4096).contains(height))
                    .ok_or_else(|| "height must be an integer from 16 to 4096".to_owned())?;
                options.height = height as u32;
            }
        }
        if options.width as u64 * options.height as u64 > 16_777_216 {
            return Err("screenshot is limited to 16777216 pixels".into());
        }
        options.textures = json_opt_bool(value, &["textures"])?;
        options.edges = json_opt_bool(value, &["edges"])?;
        options.save = json_opt_str(value, "save")?.map(str::to_owned);
        if options
            .save
            .as_deref()
            .is_some_and(|save| save.trim().is_empty())
        {
            return Err("save must not be empty".into());
        }
        Ok(options)
    }

    pub fn from_query(query: &[(String, String)]) -> Result<Self, String> {
        let mut options = Self::default();
        options.camera = CameraPatch::from_query(query)?;
        let get = |key: &str| {
            query
                .iter()
                .find_map(|(name, value)| (name == key).then_some(value.as_str()))
        };
        if let Some(name) = get("resolution") {
            let side = resolution_side(name)
                .ok_or_else(|| "resolution must be thumb, low, medium, or high".to_owned())?;
            options.width = side;
            options.height = side;
        }
        if let Some(value) = get("width") {
            options.width = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|width| (16..=4096).contains(width))
                .ok_or_else(|| "width must be an integer from 16 to 4096".to_owned())?;
        }
        if let Some(value) = get("height") {
            options.height = value
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|height| (16..=4096).contains(height))
                .ok_or_else(|| "height must be an integer from 16 to 4096".to_owned())?;
        }
        if options.width as u64 * options.height as u64 > 16_777_216 {
            return Err("screenshot is limited to 16777216 pixels".into());
        }
        if let Some(value) = get("textures") {
            options.textures = Some(parse_bool_value(value, "textures")?);
        }
        if let Some(value) = get("edges") {
            options.edges = Some(parse_bool_value(value, "edges")?);
        }
        if let Some(value) = get("save") {
            if value.trim().is_empty() {
                return Err("save must not be empty".into());
            }
            options.save = Some(value.to_owned());
        }
        Ok(options)
    }
}

pub struct ApiCall {
    pub request: Request,
    pub reply: mpsc::SyncSender<Response>,
    pub cancel: Arc<AtomicBool>,
}

pub struct ApiServer {
    rx: mpsc::Receiver<ApiCall>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ApiServer {
    pub fn start(hwnd: HWND, port: u16) -> Result<Self, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|error| format!("Could not start API on 127.0.0.1:{port}: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("Could not configure API listener: {error}"))?;
        listener
            .local_addr()
            .map_err(|error| format!("Could not read API listener address: {error}"))?;
        let (tx, rx) = mpsc::sync_channel::<ApiCall>(transport::PENDING_CALLS);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let hwnd_bits = hwnd.0 as usize;
        let mut worker_txs = Vec::with_capacity(transport::HTTP_WORKERS);
        for index in 0..transport::HTTP_WORKERS {
            let (stream_tx, stream_rx) =
                mpsc::sync_channel::<TcpStream>(transport::STREAM_QUEUE_PER_WORKER);
            let worker_tx = tx.clone();
            let _worker = thread::Builder::new()
                .name(format!("stonemesh-api-http-{index}"))
                .spawn(move || {
                    while let Ok(stream) = stream_rx.recv() {
                        serve_connection(stream, &worker_tx, hwnd_bits);
                    }
                })
                .map_err(|error| format!("Could not start API worker: {error}"))?;
            worker_txs.push(stream_tx);
        }
        let thread = thread::Builder::new()
            .name("stonemesh-api".into())
            .spawn(move || {
                let mut cursor = 0usize;
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let worker_count = worker_txs.len();
                            let mut pending = Some(stream);
                            let mut admitted = false;
                            for offset in 0..worker_count {
                                let index = (cursor + offset) % worker_count;
                                let Some(stream) = pending.take() else {
                                    break;
                                };
                                match worker_txs[index].try_send(stream) {
                                    Ok(()) => {
                                        cursor = (index + 1) % worker_count;
                                        admitted = true;
                                        break;
                                    }
                                    Err(mpsc::TrySendError::Full(returned))
                                    | Err(mpsc::TrySendError::Disconnected(returned)) => {
                                        pending = Some(returned);
                                    }
                                }
                            }
                            if !admitted {
                                if let Some(mut stream) = pending {
                                    reject_busy(&mut stream);
                                }
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(8));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|error| format!("Could not start API thread: {error}"))?;
        Ok(Self {
            rx,
            stop,
            thread: Some(thread),
        })
    }

    pub fn try_recv(&self) -> Result<ApiCall, mpsc::TryRecvError> {
        self.rx.try_recv()
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        // shortcut: an active compare runs on the owner thread and is bounded by
        // its request deadline/watchdog; Drop only stops the accept loop.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Optional API transports selected at startup. HTTP stays the default; stdio
// owns the child's stdin/stdout and opens no listener.
pub(crate) enum ApiEndpoint {
    Http(ApiServer),
    Stdio(stdio::StdioServer),
}

impl ApiEndpoint {
    pub(crate) fn start_http(hwnd: HWND, port: u16) -> Result<Self, String> {
        Ok(Self::Http(ApiServer::start(hwnd, port)?))
    }

    pub(crate) fn start_stdio(hwnd: HWND) -> Result<Self, String> {
        Ok(Self::Stdio(stdio::StdioServer::start(hwnd)?))
    }

    pub(crate) fn try_recv(&self) -> Result<ApiCall, mpsc::TryRecvError> {
        match self {
            Self::Http(server) => server.try_recv(),
            Self::Stdio(server) => server.try_recv(),
        }
    }

    pub(crate) fn stop_requested(&self) -> bool {
        match self {
            Self::Http(_) => false,
            Self::Stdio(server) => server.stop_requested(),
        }
    }
}

fn busy_response() -> Response {
    let mut response = Response::error(
        transport::BUSY_STATUS,
        transport::BUSY_CODE,
        transport::BUSY_MESSAGE,
    );
    response.headers.push((
        "Retry-After".into(),
        transport::BUSY_RETRY_AFTER_SECONDS.to_string(),
    ));
    response
}

fn reject_busy(stream: &mut TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
    let _ = write_response(stream, &busy_response());
}

fn client_closed(stream: &TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let result = stream.peek(&mut byte);
    let _ = stream.set_nonblocking(false);
    match result {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::NotConnected
        ),
    }
}

fn wait_for_reply(
    stream: &TcpStream,
    reply_rx: &mpsc::Receiver<Response>,
    cancel: &AtomicBool,
    watch_disconnect: bool,
) -> Option<Response> {
    let deadline = Instant::now() + Duration::from_secs(120);
    if !watch_disconnect {
        return Some(
            reply_rx
                .recv_timeout(Duration::from_secs(120))
                .unwrap_or_else(|_| {
                    cancel.store(true, Ordering::Relaxed);
                    Response::error(504, "viewer_timeout", "viewer did not answer the request")
                }),
        );
    }
    loop {
        match reply_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(response) => return Some(response),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                cancel.store(true, Ordering::Relaxed);
                return None;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if client_closed(stream) {
                    cancel.store(true, Ordering::Relaxed);
                    return None;
                }
                if Instant::now() >= deadline {
                    cancel.store(true, Ordering::Relaxed);
                    return Some(Response::error(
                        504,
                        "viewer_timeout",
                        "viewer did not answer the request",
                    ));
                }
            }
        }
    }
}

fn serve_connection(mut stream: TcpStream, tx: &mpsc::SyncSender<ApiCall>, hwnd_bits: usize) {
    let trace = std::env::var_os("STONEMESH_API_TRACE").is_some();
    if trace {
        eprintln!("api: accepted");
    }
    // Windows may let an accepted socket inherit the listener's non-blocking
    // mode; force blocking reads with timeouts, otherwise a request whose
    // bytes have not arrived yet fails with WouldBlock and resets the client.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(120)));
    let response = match read_request(&mut stream) {
        Ok(request) => {
            if trace {
                eprintln!("api: request {} {}", request.method, request.path);
            }
            let watch_disconnect =
                request.method == "POST" && request.path.trim_end_matches('/') == "/v1/compare";
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            let cancel = Arc::new(AtomicBool::new(false));
            let call = ApiCall {
                request,
                reply: reply_tx,
                cancel: cancel.clone(),
            };
            if transport::try_admit(tx, call).is_err() {
                if trace {
                    eprintln!("api: busy");
                }
                let _ = write_response(&mut stream, &busy_response());
                return;
            }
            let posted = unsafe { PostMessageW(HWND(hwnd_bits as _), WAKE, WPARAM(0), LPARAM(0)) };
            if trace {
                eprintln!("api: posted {posted:?}");
            }
            match wait_for_reply(&stream, &reply_rx, &cancel, watch_disconnect) {
                Some(response) => response,
                None => {
                    if trace {
                        eprintln!("api: client closed");
                    }
                    return;
                }
            }
        }
        Err(response) => {
            if trace {
                eprintln!("api: read error {}", response.status);
            }
            response
        }
    };
    let written = write_response(&mut stream, &response);
    if trace {
        eprintln!(
            "api: wrote {:?} body {}",
            written.as_ref().map(|_| response.status),
            response.body.len()
        );
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(text: &str, plus_as_space: bool) -> Result<String, String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut input = text.as_bytes().iter().copied();
    while let Some(byte) = input.next() {
        match byte {
            b'%' => {
                let high = input.next().and_then(hex_digit);
                let low = input.next().and_then(hex_digit);
                let (Some(high), Some(low)) = (high, low) else {
                    return Err("invalid percent-encoding".into());
                };
                bytes.push(high * 16 + low);
            }
            b'+' if plus_as_space => bytes.push(b' '),
            _ => bytes.push(byte),
        }
    }
    String::from_utf8(bytes).map_err(|_| "URL is not valid UTF-8".into())
}

fn parse_query(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut query = Vec::new();
    for part in text.split('&').filter(|part| !part.is_empty()) {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        query.push((percent_decode(key, true)?, percent_decode(value, true)?));
    }
    Ok(query)
}

fn read_request(stream: &mut TcpStream) -> Result<Request, Response> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buf, b"\r\n\r\n") {
            break position;
        }
        if buf.len() > MAX_HEADER {
            return Err(Response::error(
                431,
                "header_too_large",
                "HTTP headers are too large",
            ));
        }
        let read = stream
            .read(&mut chunk)
            .map_err(|_| Response::error(400, "bad_request", "could not read HTTP request"))?;
        if read == 0 {
            return Err(Response::error(
                400,
                "bad_request",
                "empty or incomplete HTTP request",
            ));
        }
        buf.extend_from_slice(&chunk[..read]);
    };
    if header_end > MAX_HEADER {
        return Err(Response::error(
            431,
            "header_too_large",
            "HTTP headers are too large",
        ));
    }
    let (method, target, content_length) = {
        let head = std::str::from_utf8(&buf[..header_end])
            .map_err(|_| Response::error(400, "bad_request", "HTTP headers are not UTF-8"))?;
        let mut lines = head.split("\r\n");
        let request_line = lines
            .next()
            .ok_or_else(|| Response::error(400, "bad_request", "missing request line"))?;
        let mut parts = request_line.split_whitespace();
        let method = parts
            .next()
            .ok_or_else(|| Response::error(400, "bad_request", "missing HTTP method"))?;
        let target = parts
            .next()
            .ok_or_else(|| Response::error(400, "bad_request", "missing request target"))?;
        let version = parts
            .next()
            .ok_or_else(|| Response::error(400, "bad_request", "missing HTTP version"))?;
        if parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
            return Err(Response::error(
                400,
                "bad_request",
                "unsupported HTTP request line",
            ));
        }
        let mut content_length = 0usize;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| Response::error(400, "bad_request", "invalid Content-Length"))?;
            } else if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                return Err(Response::error(
                    400,
                    "bad_request",
                    "chunked request bodies are not supported",
                ));
            }
        }
        (
            method.to_ascii_uppercase(),
            target.to_owned(),
            content_length,
        )
    };
    if content_length > MAX_BODY {
        return Err(Response::error(
            413,
            "request_too_large",
            "request body is too large",
        ));
    }
    let body_start = header_end + 4;
    let total = body_start + content_length;
    while buf.len() < total {
        let read = stream
            .read(&mut chunk)
            .map_err(|_| Response::error(400, "bad_request", "could not read HTTP body"))?;
        if read == 0 {
            return Err(Response::error(
                400,
                "bad_request",
                "HTTP body is incomplete",
            ));
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    if !raw_path.starts_with('/') {
        return Err(Response::error(
            400,
            "bad_request",
            "request target must start with /",
        ));
    }
    let path = percent_decode(raw_path, false)
        .map_err(|error| Response::error(400, "bad_request", error))?;
    let query =
        parse_query(raw_query).map_err(|error| Response::error(400, "bad_request", error))?;
    Ok(Request {
        method,
        path,
        query,
        body: buf[body_start..total].to_vec(),
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

fn write_response(stream: &mut TcpStream, response: &Response) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        response.status,
        reason(response.status),
        response.content_type,
        response.body.len()
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

struct DeadlineGuard {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl DeadlineGuard {
    fn arm(token: Arc<AtomicBool>, deadline: Instant) -> Result<Self, String> {
        if Instant::now() >= deadline {
            token.store(true, Ordering::Relaxed);
            return Ok(Self {
                stop: None,
                thread: None,
            });
        }
        let (stop, receive) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("stonemesh-compare-deadline".into())
            .spawn(move || {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    token.store(true, Ordering::Relaxed);
                    return;
                }
                match receive.recv_timeout(wait) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => token.store(true, Ordering::Relaxed),
                }
            })
            .map_err(|error| format!("could not start compare deadline timer: {error}"))?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct CompareFailure {
    status: CompareStatus,
    timed_out: bool,
    body: compare_http::CompareErrorBody,
}

struct CompareRun {
    views: Vec<compare_http::ViewResult>,
    reference: compare_http::InputIdentity,
    candidate: compare_http::InputIdentity,
    failure: Option<CompareFailure>,
}

fn compare_format(path: &Path) -> Option<String> {
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    matches!(extension.as_str(), "obj" | "fbx" | "glb" | "gltf").then_some(extension)
}

enum CompareLoadError {
    Changed(String),
    Parse(String),
}

fn deadline_passed(token: &AtomicBool, deadline: Instant) -> bool {
    token.load(Ordering::Relaxed) || Instant::now() >= deadline
}

fn load_compare_model_checked(
    path: &Path,
    key: &str,
    expected: &compare_http::InputIdentity,
    token: &AtomicBool,
    deadline: Instant,
) -> Result<crate::model::Model, CompareLoadError> {
    if deadline_passed(token, deadline) {
        return Err(CompareLoadError::Parse(
            crate::i18n::tr("Cancelled", "Отменено").into(),
        ));
    }
    let data = crate::model::read(path, compare_http::MAX_MODEL_BYTES as usize)
        .map_err(CompareLoadError::Parse)?;
    let size_bytes = data.len() as u64;
    let (hashed_size, hash) = compare_http::hash_reader_chunked(
        &mut std::io::Cursor::new(&data),
        compare_http::MAX_MODEL_BYTES,
        || deadline_passed(token, deadline),
    )
    .map_err(|error| match error {
        compare_http::HashReadError::Cancelled => {
            CompareLoadError::Parse(crate::i18n::tr("Cancelled", "Отменено").into())
        }
        compare_http::HashReadError::Io(message) => CompareLoadError::Parse(message),
        compare_http::HashReadError::TooLarge { limit } => {
            CompareLoadError::Parse(format!("File is too large ({limit} bytes limit)"))
        }
    })?;
    let content_hash = compare_http::content_hash_string(hash);
    if hashed_size != size_bytes
        || !compare_http::identity_matches(expected, hashed_size, &content_hash)
    {
        return Err(CompareLoadError::Changed(format!(
            "{key} file changed during compare (expected {} bytes {}; got {} bytes {})",
            expected.size_bytes,
            expected.content_hash.as_deref().unwrap_or("unknown hash"),
            hashed_size,
            content_hash
        )));
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let format = compare_format(path);
    let mut loaded = match format.as_deref() {
        Some("obj") => crate::obj::load(&data, dir),
        Some("fbx") => crate::fbx::load(&data, dir),
        Some("glb" | "gltf") => crate::gltf_loader::load(&data, dir),
        _ => Err(crate::i18n::tr("Unknown format", "Неизвестный формат").into()),
    }
    .map_err(CompareLoadError::Parse)?;
    loaded.meta.content_hash = content_hash;
    Ok(loaded)
}

fn resolve_and_hash_compare_input(
    raw: &str,
    key: &str,
    token: &AtomicBool,
    deadline: Instant,
    budget_ms: u64,
) -> Result<(PathBuf, compare_http::InputIdentity), CompareFailure> {
    if deadline_passed(token, deadline) {
        return Err(cancelled_failure_at(None, deadline, budget_ms));
    }
    compare_http::validate_local_path(raw, key).map_err(request_failure)?;
    let path = PathBuf::from(raw);
    let metadata = std::fs::metadata(&path).map_err(|error| {
        request_failure(compare_http::RequestError::new(
            404,
            "path_not_found",
            format!("{key} file not found: {}: {error}", path.display()),
        ))
    })?;
    if !metadata.is_file() {
        return Err(request_failure(compare_http::RequestError::new(
            400,
            "unsupported_path",
            format!("{key} must be a model file path: {}", path.display()),
        )));
    }
    let Some(format) = compare_format(&path) else {
        return Err(request_failure(compare_http::RequestError::new(
            400,
            "unsupported_path",
            format!(
                "{key} must be an OBJ, FBX, GLB, or glTF file: {}",
                path.display()
            ),
        )));
    };
    let declared_size = metadata.len();
    if declared_size > compare_http::MAX_MODEL_BYTES {
        return Err(request_failure(compare_http::RequestError::limit(format!(
            "{key} file is too large ({declared_size} bytes; limit {} bytes)",
            compare_http::MAX_MODEL_BYTES
        ))));
    }
    if deadline_passed(token, deadline) {
        return Err(cancelled_failure_at(None, deadline, budget_ms));
    }
    let mut file = std::fs::File::open(&path).map_err(|error| {
        request_failure(compare_http::RequestError::new(
            404,
            "path_not_found",
            format!(
                "{key} file could not be opened: {}: {error}",
                path.display()
            ),
        ))
    })?;
    let (size_bytes, hash) =
        compare_http::hash_reader_chunked(&mut file, compare_http::MAX_MODEL_BYTES, || {
            deadline_passed(token, deadline)
        })
        .map_err(|error| match error {
            compare_http::HashReadError::Cancelled => {
                cancelled_failure_at(None, deadline, budget_ms)
            }
            compare_http::HashReadError::Io(message) => {
                request_failure(compare_http::RequestError::new(
                    500,
                    "io_error",
                    format!("{key} could not be read: {message}"),
                ))
            }
            compare_http::HashReadError::TooLarge { limit } => {
                request_failure(compare_http::RequestError::limit(format!(
                    "{key} file is too large (limit {limit} bytes)"
                )))
            }
        })?;
    if size_bytes != declared_size {
        return Err(input_changed_failure(
            format!(
                "{key} file changed during preflight hash (expected {declared_size} bytes; read {size_bytes} bytes)"
            ),
            None,
        ));
    }
    if deadline_passed(token, deadline) {
        return Err(cancelled_failure_at(None, deadline, budget_ms));
    }
    let identity = compare_http::InputIdentity {
        path: raw.to_owned(),
        format,
        size_bytes,
        content_hash: Some(compare_http::content_hash_string(hash)),
    };
    Ok((path, identity))
}

fn request_failure(error: compare_http::RequestError) -> CompareFailure {
    CompareFailure {
        status: CompareStatus::Error,
        timed_out: false,
        body: error.body(),
    }
}

fn model_failure(message: String, view_index: usize) -> CompareFailure {
    CompareFailure {
        status: CompareStatus::Error,
        timed_out: false,
        body: compare_http::CompareErrorBody::new("model_error", message).with_view(view_index),
    }
}

fn cancelled_failure_at(
    view_index: Option<usize>,
    deadline: Instant,
    budget_ms: u64,
) -> CompareFailure {
    let timed_out = Instant::now() >= deadline;
    let mut body = if timed_out {
        compare_http::CompareErrorBody::new(
            "timeout",
            format!("compare did not finish within the {budget_ms} ms time budget"),
        )
        .with_reason("time_budget_exceeded")
    } else {
        compare_http::CompareErrorBody::new("cancelled", "compare was cancelled")
            .with_reason("cancelled")
    }
    .with_qa("QA_INCOMPLETE");
    if let Some(view_index) = view_index {
        body = body.with_view(view_index);
    }
    CompareFailure {
        status: CompareStatus::Cancelled,
        timed_out,
        body,
    }
}

fn cancelled_failure(view_index: usize, deadline: Instant, budget_ms: u64) -> CompareFailure {
    cancelled_failure_at(Some(view_index), deadline, budget_ms)
}

fn input_changed_failure(message: String, view_index: Option<usize>) -> CompareFailure {
    CompareFailure {
        status: CompareStatus::Error,
        timed_out: false,
        body: compare_http::input_changed_error(message, view_index),
    }
}

fn compare_error_failure(
    error: CompareError,
    view_index: usize,
    deadline: Instant,
    budget_ms: u64,
) -> CompareFailure {
    match error {
        CompareError::Cancelled => cancelled_failure(view_index, deadline, budget_ms),
        CompareError::InvalidInput(message) => CompareFailure {
            status: CompareStatus::Error,
            timed_out: false,
            body: compare_http::CompareErrorBody::new("invalid_input", message)
                .with_view(view_index),
        },
        CompareError::LimitExceeded(message) => CompareFailure {
            status: CompareStatus::Error,
            timed_out: false,
            body: compare_http::CompareErrorBody::new("limit_exceeded", message)
                .with_view(view_index),
        },
        CompareError::Incomplete { reason, detail } => CompareFailure {
            status: CompareStatus::Incomplete,
            timed_out: false,
            body: compare_http::CompareErrorBody::new(
                "incomplete",
                detail.unwrap_or_else(|| format!("compare is incomplete: {}", reason.code())),
            )
            .with_reason(reason.code())
            .with_view(view_index)
            .with_qa("QA_INCOMPLETE"),
        },
        CompareError::RenderFailed(message) => CompareFailure {
            status: CompareStatus::Incomplete,
            timed_out: false,
            body: compare_http::render_failed_error(message).with_view(view_index),
        },
    }
}

fn failed_view(
    index: usize,
    camera: compare_http::CompareView,
    viewport: (u32, u32),
    started: Instant,
    failure: &CompareFailure,
) -> compare_http::ViewResult {
    compare_http::ViewResult {
        index,
        status: failure.status,
        camera,
        viewport,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
        frame: None,
        comparison: None,
        error: Some(failure.body.clone()),
    }
}

fn compare_response_with_limit(
    request: Option<&compare_http::CompareRequest>,
    reference: Option<&compare_http::InputIdentity>,
    candidate: Option<&compare_http::InputIdentity>,
    failure: Option<&CompareFailure>,
    views: &[compare_http::ViewResult],
    elapsed_ms: f64,
    time_budget_ms: Option<u64>,
) -> Response {
    let status = failure.map_or(CompareStatus::Complete, |failure| failure.status);
    let timed_out = failure.is_some_and(|failure| failure.timed_out);
    let http =
        compare_http::http_status_for(status, failure.map(|failure| &failure.body), timed_out);
    let value = compare_http::response_json(
        VERSION,
        request,
        reference,
        candidate,
        status,
        failure.map(|failure| &failure.body),
        views,
        elapsed_ms,
        timed_out,
        time_budget_ms,
    );
    let mut response = Response::json(http, &value);
    if response.body.len() > compare_http::MAX_RESPONSE_BYTES {
        let error = compare_http::CompareErrorBody::new(
            "response_too_large",
            format!(
                "compare response exceeded {} bytes",
                compare_http::MAX_RESPONSE_BYTES
            ),
        );
        let fallback = compare_http::response_json(
            VERSION,
            request,
            reference,
            candidate,
            CompareStatus::Error,
            Some(&error),
            &[],
            elapsed_ms,
            false,
            time_budget_ms,
        );
        response = Response::json(500, &fallback);
        if response.body.len() > compare_http::MAX_RESPONSE_BYTES {
            response = Response::error(
                500,
                "response_too_large",
                "compare response exceeded the response size limit",
            );
        }
    }
    response
}

pub fn compare_capabilities(headless: bool) -> Json {
    compare_http::capabilities_json(VERSION, headless)
}

pub fn compare_endpoint(
    request: &Request,
    renderer: &Renderer,
    headless: bool,
    cancel: Arc<AtomicBool>,
) -> Response {
    let started = Instant::now();
    let elapsed_ms = || started.elapsed().as_secs_f64() * 1000.0;
    if !headless {
        let failure = CompareFailure {
            status: CompareStatus::Error,
            timed_out: false,
            body: compare_http::headless_required_error(),
        };
        return compare_response_with_limit(
            None,
            None,
            None,
            Some(&failure),
            &[],
            elapsed_ms(),
            None,
        );
    }
    let body = match compare_http::parse_json_body(&request.body) {
        Ok(body) => body,
        Err(error) => {
            let failure = request_failure(error);
            return compare_response_with_limit(
                None,
                None,
                None,
                Some(&failure),
                &[],
                elapsed_ms(),
                None,
            );
        }
    };
    let parsed = match compare_http::parse_compare_request(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            let failure = request_failure(error);
            return compare_response_with_limit(
                None,
                None,
                None,
                Some(&failure),
                &[],
                elapsed_ms(),
                None,
            );
        }
    };
    let deadline = started + Duration::from_millis(parsed.time_budget_ms);
    let token = cancel;
    let guard = match DeadlineGuard::arm(token.clone(), deadline) {
        Ok(guard) => guard,
        Err(message) => {
            let failure = CompareFailure {
                status: CompareStatus::Error,
                timed_out: false,
                body: compare_http::CompareErrorBody::new("internal_error", message),
            };
            return compare_response_with_limit(
                Some(&parsed),
                None,
                None,
                Some(&failure),
                &[],
                elapsed_ms(),
                Some(parsed.time_budget_ms),
            );
        }
    };
    let mut reference_input: Option<(PathBuf, compare_http::InputIdentity)> = None;
    let mut candidate_input: Option<(PathBuf, compare_http::InputIdentity)> = None;
    let preflight_failure =
        crate::model::with_cancel(token.clone(), || -> Option<CompareFailure> {
            match resolve_and_hash_compare_input(
                &parsed.reference,
                "reference",
                &token,
                deadline,
                parsed.time_budget_ms,
            ) {
                Ok(value) => reference_input = Some(value),
                Err(failure) => return Some(failure),
            }
            match resolve_and_hash_compare_input(
                &parsed.candidate,
                "candidate",
                &token,
                deadline,
                parsed.time_budget_ms,
            ) {
                Ok(value) => candidate_input = Some(value),
                Err(failure) => return Some(failure),
            }
            None
        });
    if let Some(failure) = preflight_failure {
        drop(guard);
        let reference = reference_input.as_ref().map(|(_, identity)| identity);
        let candidate = candidate_input.as_ref().map(|(_, identity)| identity);
        return compare_response_with_limit(
            Some(&parsed),
            reference,
            candidate,
            Some(&failure),
            &[],
            elapsed_ms(),
            Some(parsed.time_budget_ms),
        );
    }
    let (reference_path, reference_identity) = reference_input.unwrap();
    let (candidate_path, candidate_identity) = candidate_input.unwrap();
    let run = crate::model::with_cancel(token.clone(), || {
        let mut views = Vec::new();
        let options = parsed.compare_options();
        let limits = parsed.compare_limits();
        let viewport = (parsed.size, parsed.size);
        for (index, view) in parsed.views.iter().enumerate() {
            let view_started = Instant::now();
            if deadline_passed(&token, deadline) {
                let failure = cancelled_failure(index, deadline, parsed.time_budget_ms);
                views.push(failed_view(index, *view, viewport, view_started, &failure));
                return CompareRun {
                    views,
                    reference: reference_identity.clone(),
                    candidate: candidate_identity.clone(),
                    failure: Some(failure),
                };
            }
            let source = match load_compare_model_checked(
                &reference_path,
                "reference",
                &reference_identity,
                &token,
                deadline,
            ) {
                Ok(model) => model,
                Err(error) => {
                    let failure = if deadline_passed(&token, deadline) {
                        cancelled_failure(index, deadline, parsed.time_budget_ms)
                    } else {
                        match error {
                            CompareLoadError::Changed(message) => {
                                input_changed_failure(message, Some(index))
                            }
                            CompareLoadError::Parse(message) => model_failure(
                                format!("reference {}: {message}", reference_path.display()),
                                index,
                            ),
                        }
                    };
                    views.push(failed_view(index, *view, viewport, view_started, &failure));
                    return CompareRun {
                        views,
                        reference: reference_identity.clone(),
                        candidate: candidate_identity.clone(),
                        failure: Some(failure),
                    };
                }
            };
            let candidate_error = RefCell::new(None);
            let load_path = candidate_path.clone();
            let camera = view.to_camera();
            let pair_result = unsafe {
                crate::graphics::render_pair_passes(
                    renderer,
                    source,
                    camera,
                    viewport,
                    &options,
                    &limits,
                    || deadline_passed(&token, deadline),
                    || match load_compare_model_checked(
                        &load_path,
                        "candidate",
                        &candidate_identity,
                        &token,
                        deadline,
                    ) {
                        Ok(model) => Ok(model),
                        Err(error) => {
                            let message = match &error {
                                CompareLoadError::Changed(message)
                                | CompareLoadError::Parse(message) => message.clone(),
                            };
                            *candidate_error.borrow_mut() = Some(error);
                            Err(message)
                        }
                    },
                )
            };
            let candidate_error = candidate_error.into_inner();
            let pair = match pair_result {
                Ok(pair) => pair,
                Err(error) => {
                    let cancelled = deadline_passed(&token, deadline)
                        || matches!(&error, CompareError::Cancelled);
                    let failure = if cancelled {
                        cancelled_failure(index, deadline, parsed.time_budget_ms)
                    } else {
                        match candidate_error {
                            Some(CompareLoadError::Changed(message)) => {
                                input_changed_failure(message, Some(index))
                            }
                            Some(CompareLoadError::Parse(message)) => model_failure(
                                format!("candidate {}: {message}", load_path.display()),
                                index,
                            ),
                            None => {
                                compare_error_failure(error, index, deadline, parsed.time_budget_ms)
                            }
                        }
                    };
                    views.push(failed_view(index, *view, viewport, view_started, &failure));
                    return CompareRun {
                        views,
                        reference: reference_identity.clone(),
                        candidate: candidate_identity.clone(),
                        failure: Some(failure),
                    };
                }
            };
            let frame = compare_http::FrameSummary {
                bounds_min: pair.frame.bounds_min,
                bounds_max: pair.frame.bounds_max,
                center: pair.frame.center,
                span: pair.frame.span,
                fit: pair.frame.fit,
            };
            let comparison =
                crate::compare::compare_view(&pair.reference, &pair.candidate, &options, &limits);
            let view_elapsed_ms = view_started.elapsed().as_secs_f64() * 1000.0;
            match comparison {
                Ok(comparison) => {
                    if deadline_passed(&token, deadline) {
                        let failure = cancelled_failure(index, deadline, parsed.time_budget_ms);
                        views.push(failed_view(index, *view, viewport, view_started, &failure));
                        return CompareRun {
                            views,
                            reference: reference_identity.clone(),
                            candidate: candidate_identity.clone(),
                            failure: Some(failure),
                        };
                    }
                    views.push(compare_http::ViewResult {
                        index,
                        status: CompareStatus::Complete,
                        camera: *view,
                        viewport,
                        elapsed_ms: view_elapsed_ms,
                        frame: Some(frame),
                        comparison: Some(comparison),
                        error: None,
                    });
                }
                Err(error) => {
                    let failure = if deadline_passed(&token, deadline)
                        || matches!(&error, CompareError::Cancelled)
                    {
                        cancelled_failure(index, deadline, parsed.time_budget_ms)
                    } else {
                        compare_error_failure(error, index, deadline, parsed.time_budget_ms)
                    };
                    views.push(failed_view(index, *view, viewport, view_started, &failure));
                    return CompareRun {
                        views,
                        reference: reference_identity.clone(),
                        candidate: candidate_identity.clone(),
                        failure: Some(failure),
                    };
                }
            }
        }
        CompareRun {
            views,
            reference: reference_identity.clone(),
            candidate: candidate_identity.clone(),
            failure: None,
        }
    });
    drop(guard);
    compare_response_with_limit(
        Some(&parsed),
        Some(&run.reference),
        Some(&run.candidate),
        run.failure.as_ref(),
        &run.views,
        elapsed_ms(),
        Some(parsed.time_budget_ms),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_cli_options_and_paths() {
        let options = parse_args(os(&["--api", "--api-port", "9001", "C:\\Models"])).unwrap();
        assert_eq!(
            options,
            Options {
                port: Some(9001),
                headless: false,
                stdio: false,
                path: Some(PathBuf::from(r"C:\Models")),
            }
        );
        let options = parse_args(os(&["--headless", "--api-port=9002", "model.glb"])).unwrap();
        assert_eq!(options.port, Some(9002));
        assert!(options.headless);
        assert_eq!(options.path, Some(PathBuf::from("model.glb")));
        assert!(parse_args(os(&["--api-port", "0"])).is_err());
        assert!(parse_args(os(&["--api-port", "70000"])).is_err());
        assert!(parse_args(os(&["--unknown"])).is_err());
        assert!(parse_args(os(&["one.glb", "two.glb"])).is_err());
        let stdio = parse_args(os(&["--stdio", "--headless", "model.glb"])).unwrap();
        assert!(stdio.stdio && stdio.headless);
        assert_eq!(stdio.port, None);
        assert!(parse_args(os(&["--stdio", "--api"])).is_err());
        assert!(parse_args(os(&["--stdio", "--api-port", "9003"])).is_err());
    }

    #[test]
    fn camera_presets_and_explicit_overrides() {
        let mut camera = Camera::default();
        let patch = CameraPatch::from_json(&json::parse(r#"{"preset":"back"}"#).unwrap()).unwrap();
        assert!(patch.apply(&mut camera));
        assert_eq!(camera.yaw.to_degrees().round(), 180.0);
        assert_eq!(camera.pitch, 0.0);
        let patch =
            CameraPatch::from_query(&parse_query("preset=top&zoom=2.5&pan_x=0.25").unwrap())
                .unwrap();
        patch.apply(&mut camera);
        assert!((camera.pitch.to_degrees() - 89.9).abs() < 0.01);
        assert_eq!(camera.zoom, 2.5);
        assert_eq!(camera.x, 0.25);
        assert_eq!(camera.y, 0.0);
        let patch = CameraPatch::from_query(&parse_query("reset_camera=true").unwrap()).unwrap();
        patch.apply(&mut camera);
        assert_eq!(camera.zoom, 1.0);
        assert_eq!(camera.yaw, Camera::default().yaw);
        assert!(CameraPatch::from_json(&json::parse(r#"{"preset":"nope"}"#).unwrap()).is_err());
        let patch = CameraPatch::from_json(
            &json::parse(r#"{"preset":"front","yaw_deg":450,"pitch_deg":200}"#).unwrap(),
        )
        .unwrap();
        patch.apply(&mut camera);
        assert!((camera.yaw.to_degrees() - 90.0).abs() < 0.01);
        assert!((camera.pitch.to_degrees() - 89.9).abs() < 0.01);
    }

    #[test]
    fn parses_shot_options_from_json_and_query() {
        let options = ShotOptions::from_json(
            &json::parse(r#"{"width":640,"height":480,"preset":"left","textures":false,"edges":true,"save":"a.png"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(options.width, 640);
        assert_eq!(options.height, 480);
        assert_eq!(options.textures, Some(false));
        assert_eq!(options.edges, Some(true));
        assert_eq!(options.save.as_deref(), Some("a.png"));
        assert_eq!(options.camera.yaw_deg, Some(-90.0));
        let options = ShotOptions::from_query(
            &parse_query("width=800&height=600&yaw_deg=45&textures=off&edges=1").unwrap(),
        )
        .unwrap();
        assert_eq!(options.width, 800);
        assert_eq!(options.camera.yaw_deg, Some(45.0));
        assert_eq!(options.textures, Some(false));
        assert_eq!(options.edges, Some(true));
        let defaults = ShotOptions::default();
        assert_eq!((defaults.width, defaults.height), (512, 512));
        let thumb =
            ShotOptions::from_json(&json::parse(r#"{"resolution":"thumb"}"#).unwrap()).unwrap();
        assert_eq!((thumb.width, thumb.height), (256, 256));
        let medium =
            ShotOptions::from_json(&json::parse(r#"{"resolution":"medium","width":640}"#).unwrap())
                .unwrap();
        assert_eq!((medium.width, medium.height), (640, 768));
        let high =
            ShotOptions::from_query(&parse_query("resolution=high&height=600").unwrap()).unwrap();
        assert_eq!((high.width, high.height), (1024, 600));
        assert!(ShotOptions::from_query(&parse_query("resolution=ultra").unwrap()).is_err());
        assert!(
            ShotOptions::from_json(&json::parse(r#"{"resolution":"ultra"}"#).unwrap()).is_err()
        );
        for bad in [
            r#"{"width":1}"#,
            r#"{"height":5000}"#,
            r#"{"width":4096,"height":4097}"#,
            r#"{"zoom":"big"}"#,
            r#"{"save":""}"#,
        ] {
            let parsed = json::parse(bad).unwrap();
            assert!(ShotOptions::from_json(&parsed).is_err(), "accepted {bad}");
        }
        assert!(
            ShotOptions::from_json(&json::parse(r#"{"width":4096,"height":4096}"#).unwrap())
                .is_ok()
        );
    }

    #[test]
    fn decodes_query_and_percent_encoding() {
        let query =
            parse_query("path=C%3A%5CModels%5C%D0%94%D0%BE%D0%BC+1.glb&save=a%2Bb.png").unwrap();
        assert_eq!(query[0].1, r"C:\Models\Дом 1.glb");
        assert_eq!(query[1].1, "a+b.png");
        assert!(percent_decode("%zz", true).is_err());
        assert_eq!(percent_decode("a+b", false).unwrap(), "a+b");
    }

    #[test]
    fn reads_http_request_from_socket() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(b"POST /v1/open?x=1 HTTP/1.1\r\nHost: localhost\r\nContent-Length: 12\r\n\r\n{\"path\":\"a\"}")
                .unwrap();
        });
        let (mut stream, _) = listener.accept().unwrap();
        let request = read_request(&mut stream).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/open");
        assert_eq!(request.query("x"), Some("1"));
        assert_eq!(request.body, br#"{"path":"a"}"#);
        assert_eq!(
            request.json().unwrap().get("path").and_then(Json::as_str),
            Some("a")
        );
        client.join().unwrap();
    }
}
