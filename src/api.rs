// Local HTTP API for agents. Bound to 127.0.0.1 only, started with --api.
use crate::{
    graphics::Camera,
    json::{self, Json},
};
use std::{
    ffi::OsString,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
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
        path: None,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str();
        match text {
            Some("--api") => {
                if options.port.is_none() {
                    options.port = Some(default_port()?);
                }
            }
            Some("--headless") => {
                options.headless = true;
                if options.port.is_none() {
                    options.port = Some(default_port()?);
                }
            }
            Some("--api-port") => {
                let value = args
                    .next()
                    .ok_or_else(|| "--api-port requires a port number".to_owned())?;
                let value = value
                    .to_str()
                    .ok_or_else(|| "API port must be a number from 1 to 65535".to_owned())?;
                options.port = Some(parse_port(value)?);
            }
            Some(value) if value.starts_with("--api-port=") => {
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
    if options.headless && options.port.is_none() {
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
        let (tx, rx) = mpsc::channel::<ApiCall>();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let hwnd_bits = hwnd.0 as usize;
        let thread = thread::Builder::new()
            .name("stonemesh-api".into())
            .spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let tx = tx.clone();
                            let spawned = thread::Builder::new()
                                .name("stonemesh-api-http".into())
                                .spawn(move || serve_connection(stream, tx, hwnd_bits));
                            if let Err(error) = spawned {
                                if std::env::var_os("STONEMESH_API_TRACE").is_some() {
                                    eprintln!("api: spawn failed: {error}");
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
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve_connection(mut stream: TcpStream, tx: mpsc::Sender<ApiCall>, hwnd_bits: usize) {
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
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx
                .send(ApiCall {
                    request,
                    reply: reply_tx,
                })
                .is_err()
            {
                return;
            }
            let posted = unsafe { PostMessageW(HWND(hwnd_bits as _), WAKE, WPARAM(0), LPARAM(0)) };
            if trace {
                eprintln!("api: posted {posted:?}");
            }
            reply_rx
                .recv_timeout(Duration::from_secs(120))
                .unwrap_or_else(|_| {
                    Response::error(504, "viewer_timeout", "viewer did not answer the request")
                })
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
