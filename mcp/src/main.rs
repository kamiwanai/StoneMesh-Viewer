// StoneMesh Viewer MCP server: stdio JSON-RPC + loopback HTTP client.
// No third-party crates; the viewer is started on demand and stopped when idle.

mod http;
#[path = "../../src/json.rs"]
mod json;
mod sheet;
#[path = "../../src/api/stdio_protocol.rs"]
mod stdio_protocol;
mod stdio;
mod tools;

use crate::{
    http::{Failure, Probe},
    json::Json,
    tools::ToolError,
};
use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{mpsc, OnceLock},
    thread,
    time::{Duration, Instant},
};

const DEFAULT_PORT: u16 = 17865;
const DEFAULT_MAX_SIDE: u32 = 2048;
const DEFAULT_STARTUP_TIMEOUT: f64 = 20.0;
const DEFAULT_IDLE_SECONDS: u64 = 60;
const SERVER_NAME: &str = "stonemesh-viewer";
const DEFAULT_PROTOCOL: &str = "2025-03-26";
pub(crate) const API_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportKind {
    Http,
    Stdio,
}

pub struct Config {
    pub port: u16,
    pub port_fixed: bool,
    pub transport: TransportKind,
    pub exe: Option<PathBuf>,
    pub auto_launch: bool,
    pub show: bool,
    pub startup_timeout: Duration,
    pub max_side: u32,
    pub idle_timeout: Option<Duration>,
    pub debug: bool,
}

pub struct Viewer {
    pub max_side: u32,
    port: u16,
    port_fixed: bool,
    transport: TransportKind,
    exe: Option<PathBuf>,
    auto_launch: bool,
    show: bool,
    startup_timeout: Duration,
    idle_timeout: Option<Duration>,
    child: Option<Child>,
    stdio: Option<stdio::StdioClient>,
    last_activity: Instant,
    debug: bool,
}

impl Viewer {
    fn new(config: Config) -> Self {
        Self {
            max_side: config.max_side,
            port: config.port,
            port_fixed: config.port_fixed,
            transport: config.transport,
            exe: config.exe,
            auto_launch: config.auto_launch,
            show: config.show,
            startup_timeout: config.startup_timeout,
            idle_timeout: config.idle_timeout,
            child: None,
            stdio: None,
            last_activity: Instant::now(),
            debug: config.debug,
        }
    }

    pub fn debug(&self, message: &str) {
        if self.debug {
            eprintln!("[stonemesh-mcp] {message}");
        }
    }

    fn probe(&self) -> Probe {
        if self.transport == TransportKind::Stdio {
            let Some(client) = &self.stdio else {
                return Probe::Closed;
            };
            return match client.request_raw(
                "GET",
                "/v1/health",
                None,
                Duration::from_millis(1500),
            ) {
                Ok(response) => match http::own_health(&response) {
                    Some(value) => Probe::Ours(value),
                    None => Probe::Foreign,
                },
                Err(_) => Probe::Closed,
            };
        }
        http::health(self.port, Duration::from_millis(1500))
    }

    fn free_port() -> Result<u16, ToolError> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|error| ToolError(format!("could not find a free local port: {error}")))?;
        listener
            .local_addr()
            .map(|address| address.port())
            .map_err(|error| ToolError(format!("could not read the free local port: {error}")))
    }

    fn find_exe(&self) -> Result<PathBuf, ToolError> {
        if let Some(configured) = &self.exe {
            if configured.is_file() {
                return Ok(configured.clone());
            }
            return Err(ToolError(format!(
                "STONEMESH_EXE points to a missing file: {}. Point it to dist\\StoneMeshViewer.exe.",
                configured.display()
            )));
        }
        let mut candidates = Vec::new();
        if let Ok(current) = env::current_exe() {
            if let Some(dir) = current.parent() {
                candidates.push(dir.join("StoneMeshViewer.exe"));
            }
        }
        if let Ok(cwd) = env::current_dir() {
            candidates.push(cwd.join("dist").join("StoneMeshViewer.exe"));
            candidates.push(
                cwd.join("target")
                    .join("release")
                    .join("StoneMeshViewer.exe"),
            );
            candidates.push(cwd.join("StoneMeshViewer.exe"));
        }
        for candidate in &candidates {
            if candidate.is_file() {
                return Ok(candidate.clone());
            }
        }
        if let Some(path) = env::var_os("PATH") {
            for dir in env::split_paths(&path) {
                let candidate = dir.join("StoneMeshViewer.exe");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        Err(ToolError(
            "StoneMeshViewer.exe was not found next to StoneMeshMcp.exe or in dist/target. \
             Set STONEMESH_EXE to the full path of StoneMeshViewer.exe."
                .into(),
        ))
    }

    fn read_stderr(pipe: Option<impl Read>) -> String {
        let Some(mut pipe) = pipe else {
            return String::new();
        };
        let mut raw = Vec::new();
        let _ = pipe.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw).trim().to_owned();
        text.chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect()
    }

    // Returns Some(message) when the owned viewer process has exited.
    fn check_child(&mut self) -> Option<String> {
        let code = {
            let child = self.child.as_mut()?;
            match child.try_wait() {
                Ok(Some(status)) => Some(
                    status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "?".into()),
                ),
                _ => None,
            }
        }?;
        let stderr = if let Some(client) = &self.stdio {
            client.finish_stderr()
        } else {
            Self::read_stderr(self.child.as_mut().and_then(|child| child.stderr.take()))
        };
        self.child = None;
        self.stdio = None;
        let suffix = if stderr.is_empty() {
            String::new()
        } else {
            format!(": {stderr}")
        };
        let message = format!("StoneMesh Viewer exited with code {code}{suffix}");
        self.debug(&message);
        Some(message)
    }

    fn stop_child(&mut self) -> Option<u32> {
        let mut child = self.child.take()?;
        // Close our pipes first so a stdio viewer sees EOF; then kill only
        // this owned child if it has not exited promptly.
        let stdio = self.stdio.is_some();
        self.stdio = None;
        let pid = child.id();
        if stdio {
            for _ in 0..30 {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => thread::sleep(Duration::from_millis(10)),
                    Err(_) => break,
                }
            }
        }
        if child.try_wait().ok().flatten().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        Some(pid)
    }

    pub fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    pub fn idle_wait(&mut self) -> Option<Duration> {
        if self.child.is_none() {
            return None;
        }
        if self.check_child().is_some() {
            return None;
        }
        let timeout = self.idle_timeout?;
        Some(timeout.saturating_sub(self.last_activity.elapsed()))
    }

    pub fn idle_shutdown(&mut self) {
        if let Some(pid) = self.stop_child() {
            self.debug(&format!("stopped idle viewer process {pid}"));
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.stop_child();
    }

    pub fn ensure_started(&mut self) -> Result<Json, ToolError> {
        if self.transport == TransportKind::Stdio {
            return self.ensure_started_stdio();
        }
        if self.child.is_some() {
            if let Some(message) = self.check_child() {
                self.debug(&message);
            }
        }
        if self.child.is_some() {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Probe::Ours(health) = self.probe() {
                    self.touch();
                    return Ok(health);
                }
                if let Some(message) = self.check_child() {
                    self.debug(&message);
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(ToolError(
                        "StoneMesh Viewer process is running but its API is not answering. \
                         Call close_viewer and retry."
                            .into(),
                    ));
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
        match self.probe() {
            Probe::Ours(health) => {
                self.touch();
                return Ok(health);
            }
            Probe::Foreign => {
                if self.auto_launch && !self.port_fixed {
                    let new_port = Self::free_port()?;
                    self.debug(&format!(
                        "port {} is busy; switching to free port {new_port}",
                        self.port
                    ));
                    self.port = new_port;
                } else {
                    return Err(ToolError(format!(
                        "Port 127.0.0.1:{} is already in use by another service (not StoneMesh Viewer). \
                         Set STONEMESH_API_PORT to a free port.",
                        self.port
                    )));
                }
            }
            Probe::Closed => {}
        }
        if !self.auto_launch {
            return Err(ToolError(format!(
                "StoneMesh Viewer API is not running at http://127.0.0.1:{}. \
                 Start it with: StoneMeshViewer.exe --api --api-port {}",
                self.port, self.port
            )));
        }
        self.launch()
    }

    fn ensure_started_stdio(&mut self) -> Result<Json, ToolError> {
        if self.child.is_some() {
            if let Some(message) = self.check_child() {
                self.debug(&message);
            }
        }
        if self.child.is_some() {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                if let Probe::Ours(health) = self.probe() {
                    self.touch();
                    return Ok(health);
                }
                if let Some(message) = self.check_child() {
                    self.debug(&message);
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(ToolError(
                        "StoneMesh Viewer process is running but its stdio transport is not answering. \
                         Call close_viewer and retry."
                            .into(),
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        if !self.auto_launch {
            return Err(ToolError(
                "StoneMesh Viewer stdio transport is not running. Remove --no-launch or attach over HTTP."
                    .into(),
            ));
        }
        self.launch()
    }

    fn launch(&mut self) -> Result<Json, ToolError> {
        if self.transport == TransportKind::Stdio {
            self.launch_stdio()
        } else {
            self.launch_http()
        }
    }

    fn launch_stdio(&mut self) -> Result<Json, ToolError> {
        let exe = self.find_exe()?;
        let mut command = Command::new(&exe);
        command.arg("--stdio");
        if !self.show {
            command.arg("--headless");
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        self.debug(&format!(
            "launching {} --stdio{}",
            exe.display(),
            if self.show { "" } else { " --headless" }
        ));
        let mut child = command.spawn().map_err(|error| {
            ToolError(format!(
                "Could not start StoneMesh Viewer ({}): {error}",
                exe.display()
            ))
        })?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (
            child.stdin.take(),
            child.stdout.take(),
            child.stderr.take(),
        ) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolError(
                "Could not capture stdio pipes for StoneMesh Viewer".into(),
            ));
        };
        let client = match stdio::StdioClient::spawn(stdin, stdout, stderr) {
            Ok(client) => client,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolError(format!(
                    "Could not start stdio transport for StoneMesh Viewer: {error}"
                )));
            }
        };
        match client.request_raw("GET", "/v1/health", None, self.startup_timeout) {
            Ok(response) => match http::own_health(&response) {
                Some(health) => {
                    self.child = Some(child);
                    self.stdio = Some(client);
                    self.touch();
                    self.debug("viewer started");
                    Ok(health)
                }
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stderr = client.finish_stderr();
                    let suffix = if stderr.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr}")
                    };
                    Err(ToolError(format!(
                        "StoneMesh Viewer did not answer /v1/health on stdio during startup (status {}){suffix}.",
                        response.status
                    )))
                }
            },
            Err(failure) => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = client.finish_stderr();
                let suffix = if stderr.is_empty() {
                    String::new()
                } else {
                    format!("; viewer stderr: {stderr}")
                };
                Err(ToolError(format!(
                    "StoneMesh Viewer stdio startup failed: {}{suffix}",
                    self.failure(failure)
                )))
            }
        }
    }

    fn launch_http(&mut self) -> Result<Json, ToolError> {
        let exe = self.find_exe()?;
        let mut command = Command::new(&exe);
        command
            .arg("--api")
            .arg("--api-port")
            .arg(self.port.to_string());
        if !self.show {
            command.arg("--headless");
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        self.debug(&format!(
            "launching {} --api --api-port {}",
            exe.display(),
            self.port
        ));
        let mut child = command.spawn().map_err(|error| {
            ToolError(format!(
                "Could not start StoneMesh Viewer ({}): {error}",
                exe.display()
            ))
        })?;
        let deadline = Instant::now() + self.startup_timeout;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                let stderr = Self::read_stderr(child.stderr.take());
                let code = status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "?".into());
                let suffix = if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                };
                return Err(ToolError(format!(
                    "StoneMesh Viewer exited with code {code} during startup{suffix} (API port {}).",
                    self.port
                )));
            }
            if let Probe::Ours(health) = self.probe() {
                self.child = Some(child);
                self.touch();
                self.debug("viewer started");
                return Ok(health);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = Self::read_stderr(child.stderr.take());
                let suffix = if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                };
                return Err(ToolError(format!(
                    "StoneMesh Viewer did not open its API on http://127.0.0.1:{} within {:.0}s{suffix}.",
                    self.port,
                    self.startup_timeout.as_secs_f64()
                )));
            }
            thread::sleep(Duration::from_millis(80));
        }
    }

    fn failure(&self, failure: Failure) -> ToolError {
        match failure {
            Failure::Unavailable(reason) => {
                if self.transport == TransportKind::Stdio {
                    ToolError(format!(
                        "StoneMesh Viewer stdio transport is not responding: {reason}. \
                         Call viewer_status or open_model to restart it."
                    ))
                } else {
                    ToolError(format!(
                        "StoneMesh Viewer API at http://127.0.0.1:{} is not responding: {reason}. \
                         Call viewer_status or open_model to restart it.",
                        self.port
                    ))
                }
            }
            Failure::Api {
                status,
                code,
                message,
            } => ToolError(format!(
                "StoneMesh Viewer API error: {message} (HTTP {status}, {code})"
            )),
            Failure::Protocol(message) => {
                ToolError(format!("StoneMesh Viewer API protocol error: {message}"))
            }
            Failure::Timeout(reason) => {
                if self.transport == TransportKind::Stdio {
                    ToolError(format!("StoneMesh Viewer stdio request timed out: {reason}"))
                } else {
                    ToolError(format!(
                        "StoneMesh Viewer API at http://127.0.0.1:{} timed out: {reason}",
                        self.port
                    ))
                }
            }
        }
    }

    fn transport_request_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<http::Response, Failure> {
        if self.transport == TransportKind::Stdio {
            self.stdio
                .as_ref()
                .ok_or_else(|| Failure::Unavailable("stdio transport is not started".into()))?
                .request_raw(method, path, body, timeout)
        } else {
            http::request_raw(self.port, method, path, body, timeout)
        }
    }

    fn decode_json_response(response: http::Response) -> Result<Json, ToolError> {
        if !response.content_type.to_ascii_lowercase().contains("json") {
            return Err(ToolError(format!(
                "StoneMesh Viewer API returned unexpected content type: {}",
                response.content_type
            )));
        }
        let text = String::from_utf8(response.body)
            .map_err(|_| ToolError("StoneMesh Viewer API returned invalid UTF-8".into()))?;
        let value = json::parse(&text).map_err(|error| {
            ToolError(format!(
                "StoneMesh Viewer API returned invalid JSON: {error}"
            ))
        })?;
        if !matches!(value, Json::Obj(_)) {
            return Err(ToolError(
                "StoneMesh Viewer API returned a non-object JSON value".into(),
            ));
        }
        Ok(value)
    }

    pub fn api_json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Json>,
    ) -> Result<Json, ToolError> {
        let body_text = body.map(Json::stringify);
        let response = self
            .transport_request_raw(
                method,
                path,
                body_text.as_deref().map(str::as_bytes),
                API_TIMEOUT,
            )
            .and_then(http::check_response)
            .map_err(|failure| self.failure(failure))?;
        Self::decode_json_response(response)
    }

    pub fn api_json_status(
        &self,
        method: &str,
        path: &str,
        body: Option<&Json>,
        timeout: Duration,
    ) -> Result<(u16, Json), ToolError> {
        let body_text = body.map(Json::stringify);
        let response = self
            .transport_request_raw(
                method,
                path,
                body_text.as_deref().map(str::as_bytes),
                timeout,
            )
            .map_err(|failure| self.failure(failure))?;
        let status = response.status;
        Ok((status, Self::decode_json_response(response)?))
    }

    pub fn get_info(&self) -> Result<Json, ToolError> {
        self.api_json("GET", "/v1/info", None)
    }

    pub fn api_png(&self, body: &Json) -> Result<Vec<u8>, ToolError> {
        let text = body.stringify();
        let response = self
            .transport_request_raw(
                "POST",
                "/v1/screenshot",
                Some(text.as_bytes()),
                API_TIMEOUT,
            )
            .and_then(http::check_response)
            .map_err(|failure| self.failure(failure))?;
        if !response
            .content_type
            .to_ascii_lowercase()
            .starts_with("image/png")
            || !response.body.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            return Err(ToolError(
                "StoneMesh Viewer API did not return a PNG image".into(),
            ));
        }
        Ok(response.body)
    }

    pub fn wait_for_loaded(&self, timeout_ms: u64) -> Result<Json, ToolError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut delay = Duration::from_millis(30);
        loop {
            let info = self.get_info()?;
            if info.get("state").and_then(Json::as_str) != Some("loading") {
                return Ok(info);
            }
            if Instant::now() >= deadline {
                return Err(ToolError(format!(
                    "Timed out after {timeout_ms} ms waiting for the model to load. Last info: {}",
                    info.stringify()
                )));
            }
            thread::sleep(delay);
            delay = Duration::from_millis((delay.as_millis() as u64 * 135 / 100).min(120));
        }
    }

    pub fn close_viewer(&mut self) -> Result<Json, ToolError> {
        if self.child.is_some() {
            if let Some(pid) = self.stop_child() {
                return Ok(Json::Obj(vec![
                    ("closed".into(), Json::Bool(true)),
                    ("pid".into(), Json::Num(pid as f64)),
                ]));
            }
        }
        if self.transport == TransportKind::Stdio {
            return Ok(Json::Obj(vec![
                ("closed".into(), Json::Bool(false)),
                ("reason".into(), Json::Str("viewer is not running".into())),
            ]));
        }
        match self.probe() {
            Probe::Ours(_) => Ok(Json::Obj(vec![
                ("closed".into(), Json::Bool(false)),
                (
                    "reason".into(),
                    Json::Str("viewer is running externally and was left running".into()),
                ),
            ])),
            _ => Ok(Json::Obj(vec![
                ("closed".into(), Json::Bool(false)),
                ("reason".into(), Json::Str("viewer is not running".into())),
            ])),
        }
    }
}

enum Input {
    Line(String),
    Eof,
}

struct RpcError {
    code: i64,
    message: String,
}

fn rpc_error(code: i64, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
    }
}

fn tools_json() -> &'static Json {
    static TOOLS: OnceLock<Json> = OnceLock::new();
    TOOLS.get_or_init(|| {
        json::parse(include_str!("tools.json")).expect("bundled tools.json must be valid JSON")
    })
}

fn send_message(message: &Json) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(message.stringify().as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

fn send_result(id: &Json, result: &Json) {
    send_message(&Json::Obj(vec![
        ("jsonrpc".into(), Json::Str("2.0".into())),
        ("id".into(), id.clone()),
        ("result".into(), result.clone()),
    ]));
}

fn send_error(id: &Json, code: i64, message: &str) {
    send_message(&Json::Obj(vec![
        ("jsonrpc".into(), Json::Str("2.0".into())),
        ("id".into(), id.clone()),
        (
            "error".into(),
            Json::Obj(vec![
                ("code".into(), Json::Num(code as f64)),
                ("message".into(), Json::Str(message.into())),
            ]),
        ),
    ]));
}

fn valid_protocol_version(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
}

fn dispatch(viewer: &mut Viewer, method: &str, params: &Json) -> Result<Json, RpcError> {
    match method {
        "initialize" => {
            let protocol = params
                .get("protocolVersion")
                .and_then(Json::as_str)
                .filter(|value| valid_protocol_version(value))
                .unwrap_or(DEFAULT_PROTOCOL);
            Ok(Json::Obj(vec![
                ("protocolVersion".into(), Json::Str(protocol.into())),
                (
                    "capabilities".into(),
                    Json::Obj(vec![(
                        "tools".into(),
                        Json::Obj(vec![("listChanged".into(), Json::Bool(false))]),
                    )]),
                ),
                (
                    "serverInfo".into(),
                    Json::Obj(vec![
                        ("name".into(), Json::Str(SERVER_NAME.into())),
                        (
                            "version".into(),
                            Json::Str(env!("CARGO_PKG_VERSION").into()),
                        ),
                    ]),
                ),
                (
                    "instructions".into(),
                    Json::Str(include_str!("instructions.txt").trim_end().into()),
                ),
            ]))
        }
        "ping" => Ok(Json::Obj(vec![])),
        "tools/list" => Ok(Json::Obj(vec![("tools".into(), tools_json().clone())])),
        "tools/call" => {
            if !matches!(params, Json::Obj(_)) {
                return Err(rpc_error(-32602, "Invalid params: expected an object"));
            }
            let Some(name) = params.get("name").and_then(Json::as_str) else {
                return Err(rpc_error(-32602, "Invalid params: tool name is required"));
            };
            if !tools::has_tool(name) {
                return Err(rpc_error(-32602, format!("Unknown tool: {name}")));
            }
            let arguments = match params.get("arguments") {
                None | Some(Json::Null) => Json::Obj(vec![]),
                Some(value) => value.clone(),
            };
            match tools::call(viewer, name, &arguments) {
                Ok(result) => Ok(result),
                Err(ToolError(message)) => {
                    viewer.debug(&format!("tool {name} failed: {message}"));
                    Ok(tools::text_result(
                        &Json::Str(format!("Error: {message}")),
                        true,
                    ))
                }
            }
        }
        "shutdown" => Ok(Json::Null),
        _ => Err(rpc_error(-32601, format!("Method not found: {method}"))),
    }
}

fn handle_message(viewer: &mut Viewer, message: &Json) {
    if !matches!(message, Json::Obj(_)) {
        send_error(&Json::Null, -32600, "Invalid Request");
        return;
    }
    let Some(method) = message.get("method").and_then(Json::as_str) else {
        // Response to a server-initiated request; this server sends none.
        return;
    };
    let Some(id) = message.get("id") else {
        // Notifications (initialized, cancelled, ...) need no reply.
        return;
    };
    let params = match message.get("params") {
        Some(value @ Json::Obj(_)) => value.clone(),
        Some(Json::Null) | None => Json::Obj(vec![]),
        Some(_) if method.starts_with("tools/") => {
            send_error(id, -32602, "Invalid params: expected an object");
            return;
        }
        Some(_) => Json::Obj(vec![]),
    };
    match dispatch(viewer, method, &params) {
        Ok(result) => send_result(id, &result),
        Err(error) => send_error(id, error.code, &error.message),
    }
}

fn handle_line(viewer: &mut Viewer, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let message = match json::parse(line) {
        Ok(message) => message,
        Err(_) => {
            send_error(&Json::Null, -32700, "Parse error");
            return;
        }
    };
    if let Json::Arr(items) = message {
        if items.is_empty() {
            send_error(&Json::Null, -32600, "Invalid Request");
            return;
        }
        for item in &items {
            handle_message(viewer, item);
        }
    } else {
        handle_message(viewer, &message);
    }
}

fn serve(viewer: &mut Viewer) -> i32 {
    let (tx, rx) = mpsc::channel::<Input>();
    let reader = thread::Builder::new()
        .name("stdin".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = tx.send(Input::Eof);
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Input::Line(line.clone())).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(Input::Eof);
                        break;
                    }
                }
            }
        });
    if reader.is_err() {
        eprintln!("stonemesh-mcp: could not start the stdin reader");
        return 1;
    }
    loop {
        let event = if let Some(wait) = viewer.idle_wait() {
            match rx.recv_timeout(wait) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    viewer.idle_shutdown();
                    None
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(event) => Some(event),
                Err(_) => break,
            }
        };
        let Some(event) = event else {
            continue;
        };
        match event {
            Input::Line(line) => {
                handle_line(viewer, &line);
                viewer.touch();
            }
            Input::Eof => break,
        }
    }
    viewer.shutdown();
    0
}

struct Parsed {
    config: Config,
    help: Option<String>,
}

fn env_flag(name: &str) -> bool {
    env::var(name)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn parse_transport(value: &str) -> Result<TransportKind, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "http" => Ok(TransportKind::Http),
        "stdio" => Ok(TransportKind::Stdio),
        other => Err(format!(
            "unsupported transport {other:?}; expected http or stdio"
        )),
    }
}

fn help_text() -> String {
    format!(
        "stonemesh-mcp {}\n\n\
Stdio MCP server for StoneMesh Viewer.\n\n\
USAGE:\n  StoneMeshMcp.exe [OPTIONS]\n\n\
OPTIONS:\n\
  --exe PATH                 Path to StoneMeshViewer.exe (default: $STONEMESH_EXE or auto-detect)\n\
  --transport http|stdio     Viewer transport (default: $STONEMESH_TRANSPORT or http)\n\
  --port PORT                Viewer API port, HTTP transport only (default: $STONEMESH_API_PORT or {DEFAULT_PORT})\n\
  --api-url URL              Attach to an existing local API, HTTP transport only, http://127.0.0.1:PORT\n\
  --no-launch                Never start the viewer; HTTP transport only\n\
  --show                     Show the viewer window when auto-launching\n\
  --startup-timeout SEC      Seconds to wait for the API (default: 20)\n\
  --max-side PX              Maximum screenshot side in pixels (default: 2048)\n\
  --idle-seconds SEC         Stop an owned viewer after idle time, 0 disables (default: 60)\n\
  --version                  Print version\n\
  --help                     Print this help\n\n\
ENVIRONMENT:\n\
  STONEMESH_EXE              Path to StoneMeshViewer.exe\n\
  STONEMESH_TRANSPORT        http (default) or stdio direct child transport\n\
  STONEMESH_API_PORT         Default viewer API port (HTTP only; ignored with stdio)\n\
  STONEMESH_API_URL          Existing local API URL (HTTP)\n\
  STONEMESH_VISIBLE          1 to show the viewer window on auto-launch\n\
  STONEMESH_MCP_MAX_SIDE     Maximum screenshot side in pixels (16-4096)\n\
  STONEMESH_IDLE_TIMEOUT     Seconds before stopping an idle viewer (0 disables)\n\
  STONEMESH_STARTUP_TIMEOUT  Seconds to wait for viewer startup\n\
  STONEMESH_MCP_DEBUG        1 to log diagnostics to stderr\n",
        env!("CARGO_PKG_VERSION")
    )
}

fn parse_local_api_url(url: &str) -> Result<u16, String> {
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(format!(
            "unsupported API URL (only local http://127.0.0.1:PORT is supported): {url}"
        ));
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| format!("API URL must include a port: {url}"))?;
    if !matches!(host, "127.0.0.1" | "localhost") {
        return Err(format!(
            "only local API URLs (127.0.0.1/localhost) are supported: {url}"
        ));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| format!("invalid API port in URL: {url}"))?;
    if port == 0 {
        return Err("API port must be from 1 to 65535".into());
    }
    Ok(port)
}

fn parse_config(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, String> {
    // Support both "--key value" and "--key=value".
    let mut expanded: Vec<String> = Vec::new();
    for arg in args {
        let text = arg.to_string_lossy().into_owned();
        if text.starts_with("--") {
            if let Some((key, value)) = text.split_once('=') {
                expanded.push(key.to_owned());
                expanded.push(value.to_owned());
                continue;
            }
        }
        expanded.push(text);
    }
    let mut args = expanded.into_iter();
    let mut port: Option<u16> = None;
    let mut api_url: Option<String> = None;
    let mut transport = match env::var("STONEMESH_TRANSPORT") {
        Ok(raw) if !raw.trim().is_empty() => parse_transport(&raw)?,
        _ => TransportKind::Http,
    };
    let mut exe: Option<PathBuf> = env::var("STONEMESH_EXE")
        .ok()
        .map(|value| value.trim().trim_matches('"').to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let mut auto_launch = true;
    let mut show = env_flag("STONEMESH_VISIBLE");
    let mut startup_timeout: Option<f64> = None;
    let mut max_side: Option<u32> = None;
    let mut idle_seconds: Option<u64> = None;
    let mut env_port_raw: Option<String> = None;
    if let Ok(raw) = env::var("STONEMESH_API_PORT") {
        let raw = raw.trim();
        if !raw.is_empty() {
            env_port_raw = Some(raw.to_owned());
        }
    }
    let env_url = env::var("STONEMESH_API_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty());
    if let Ok(raw) = env::var("STONEMESH_STARTUP_TIMEOUT") {
        let raw = raw.trim();
        if !raw.is_empty() {
            startup_timeout =
                Some(raw.parse::<f64>().map_err(|_| {
                    format!("STONEMESH_STARTUP_TIMEOUT must be a number, got {raw:?}")
                })?);
        }
    }
    if let Ok(raw) = env::var("STONEMESH_MCP_MAX_SIDE") {
        let raw = raw.trim();
        if !raw.is_empty() {
            max_side =
                Some(raw.parse::<u32>().map_err(|_| {
                    format!("STONEMESH_MCP_MAX_SIDE must be an integer, got {raw:?}")
                })?);
        }
    }
    if let Ok(raw) = env::var("STONEMESH_IDLE_TIMEOUT") {
        let raw = raw.trim();
        if !raw.is_empty() {
            idle_seconds =
                Some(raw.parse::<u64>().map_err(|_| {
                    format!("STONEMESH_IDLE_TIMEOUT must be an integer, got {raw:?}")
                })?);
        }
    }
    let next = |args: &mut std::vec::IntoIter<String>, key: &str| -> Result<String, String> {
        args.next().ok_or_else(|| format!("{key} requires a value"))
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                return Ok(Parsed {
                    config: Config {
                        port: DEFAULT_PORT,
                        port_fixed: false,
                        transport,
                        exe,
                        auto_launch,
                        show,
                        startup_timeout: Duration::from_secs_f64(DEFAULT_STARTUP_TIMEOUT),
                        max_side: DEFAULT_MAX_SIDE,
                        idle_timeout: Some(Duration::from_secs(DEFAULT_IDLE_SECONDS)),
                        debug: env_flag("STONEMESH_MCP_DEBUG"),
                    },
                    help: Some(help_text()),
                })
            }
            "--version" => {
                return Ok(Parsed {
                    config: Config {
                        port: DEFAULT_PORT,
                        port_fixed: false,
                        transport,
                        exe,
                        auto_launch,
                        show,
                        startup_timeout: Duration::from_secs_f64(DEFAULT_STARTUP_TIMEOUT),
                        max_side: DEFAULT_MAX_SIDE,
                        idle_timeout: Some(Duration::from_secs(DEFAULT_IDLE_SECONDS)),
                        debug: env_flag("STONEMESH_MCP_DEBUG"),
                    },
                    help: Some(format!("stonemesh-mcp {}\n", env!("CARGO_PKG_VERSION"))),
                })
            }
            "--exe" => exe = Some(PathBuf::from(next(&mut args, "--exe")?)),
            "--transport" => {
                transport = parse_transport(&next(&mut args, "--transport")?)?;
            }
            "--port" => {
                let value = next(&mut args, "--port")?;
                port = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port != 0)
                        .ok_or_else(|| format!("port must be from 1 to 65535, got {value:?}"))?,
                );
            }
            "--api-url" => api_url = Some(next(&mut args, "--api-url")?),
            "--no-launch" => auto_launch = false,
            "--show" => show = true,
            "--startup-timeout" => {
                let value = next(&mut args, "--startup-timeout")?;
                startup_timeout = Some(
                    value
                        .parse::<f64>()
                        .map_err(|_| format!("startup-timeout must be a number, got {value:?}"))?,
                );
            }
            "--max-side" => {
                let value = next(&mut args, "--max-side")?;
                max_side = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| format!("max-side must be an integer, got {value:?}"))?,
                );
            }
            "--idle-seconds" => {
                let value = next(&mut args, "--idle-seconds")?;
                idle_seconds = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| format!("idle-seconds must be an integer, got {value:?}"))?,
                );
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }
    if transport == TransportKind::Stdio {
        if port.is_some() || api_url.is_some() {
            return Err("--port and --api-url cannot be combined with --transport stdio".into());
        }
        if !auto_launch {
            return Err("--no-launch cannot be combined with --transport stdio".into());
        }
    }
    // STONEMESH_API_PORT has no effect in stdio mode, even if stale or invalid.
    let env_port = if transport == TransportKind::Http {
        match env_port_raw {
            Some(raw) => Some(
                raw.parse::<u16>()
                    .ok()
                    .filter(|port| *port != 0)
                    .ok_or_else(|| {
                        format!("STONEMESH_API_PORT must be from 1 to 65535, got {raw:?}")
                    })?,
            ),
            None => None,
        }
    } else {
        None
    };
    let chosen_url = api_url.or(env_url);
    let explicit_port = port.or(env_port);
    let port_fixed = chosen_url.is_some() || explicit_port.is_some();
    let chosen_port = if let Some(url) = &chosen_url {
        parse_local_api_url(url)?
    } else {
        explicit_port.unwrap_or(DEFAULT_PORT)
    };
    let startup = startup_timeout.unwrap_or(DEFAULT_STARTUP_TIMEOUT);
    if !startup.is_finite() || startup <= 0.0 {
        return Err("startup-timeout must be a positive number".into());
    }
    let max_side = max_side.unwrap_or(DEFAULT_MAX_SIDE);
    if !(16..=4096).contains(&max_side) {
        return Err("max-side must be from 16 to 4096".into());
    }
    let idle = idle_seconds.unwrap_or(DEFAULT_IDLE_SECONDS);
    if transport == TransportKind::Stdio && chosen_url.is_some() {
        return Err("STONEMESH_API_URL cannot be combined with stdio transport".into());
    }
    Ok(Parsed {
        config: Config {
            port: chosen_port,
            port_fixed,
            transport,
            exe,
            auto_launch,
            show,
            startup_timeout: Duration::from_secs_f64(startup),
            max_side,
            idle_timeout: (idle > 0).then(|| Duration::from_secs(idle)),
            debug: env_flag("STONEMESH_MCP_DEBUG"),
        },
        help: None,
    })
}

fn run() -> i32 {
    // Remove a leftover binary from an in-place upgrade once old instances exit.
    if let Ok(current) = env::current_exe() {
        if let Some(dir) = current.parent() {
            let _ = std::fs::remove_file(dir.join("StoneMeshMcp.old.exe"));
        }
    }
    let parsed = match parse_config(env::args_os().skip(1)) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("stonemesh-mcp: {error}");
            return 2;
        }
    };
    if let Some(help) = parsed.help {
        print!("{help}");
        return 0;
    }
    let mut viewer = Viewer::new(parsed.config);
    viewer.debug(&format!(
        "ready (transport {:?}, port {}, max side {}, idle {:?})",
        viewer.transport, viewer.port, viewer.max_side, viewer.idle_timeout
    ));
    serve(&mut viewer)
}

fn main() {
    std::process::exit(run());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_local_api_urls() {
        assert_eq!(
            parse_local_api_url("http://127.0.0.1:17865").unwrap(),
            17865
        );
        assert_eq!(parse_local_api_url("http://localhost:9000/").unwrap(), 9000);
        assert!(parse_local_api_url("https://127.0.0.1:17865").is_err());
        assert!(parse_local_api_url("http://example.com:17865").is_err());
        assert!(parse_local_api_url("http://127.0.0.1").is_err());
    }

    #[test]
    fn parses_cli_options() {
        let parsed = parse_config(args(&[
            "--port=19000",
            "--exe",
            "C:\\Tools\\StoneMeshViewer.exe",
            "--max-side",
            "1024",
            "--idle-seconds=0",
            "--show",
        ]))
        .unwrap();
        assert!(parsed.help.is_none());
        assert_eq!(parsed.config.port, 19000);
        assert!(parsed.config.port_fixed);
        assert_eq!(parsed.config.max_side, 1024);
        assert!(parsed.config.show);
        assert!(parsed.config.idle_timeout.is_none());
        assert!(parse_config(args(&["--unknown"])).is_err());
        assert!(parse_config(args(&["--port", "0"])).is_err());
        assert!(parse_config(args(&["--max-side", "8"])).is_err());
        assert!(parse_config(args(&["--help"])).unwrap().help.is_some());
        let stdio = parse_config(args(&["--transport", "stdio"])).unwrap();
        assert_eq!(stdio.config.transport, TransportKind::Stdio);
        assert!(parse_config(args(&["--transport", "stdio", "--port", "19000"])).is_err());
        assert!(parse_config(args(&["--transport", "stdio", "--no-launch"])).is_err());
        assert!(parse_config(args(&["--transport", "socket"])).is_err());
        std::env::set_var("STONEMESH_API_PORT", "not-a-port");
        assert!(parse_config(args(&[])).is_err());
        let stdio = parse_config(args(&["--transport", "stdio"])).unwrap();
        assert_eq!(stdio.config.transport, TransportKind::Stdio);
        assert_eq!(stdio.config.port, DEFAULT_PORT);
        assert!(!stdio.config.port_fixed);
        std::env::remove_var("STONEMESH_API_PORT");
    }

    #[test]
    fn validates_protocol_versions() {
        assert!(valid_protocol_version("2025-03-26"));
        assert!(!valid_protocol_version("2025-3-26"));
        assert!(!valid_protocol_version("banana"));
    }

    #[test]
    fn bundled_tools_are_valid() {
        let tools = tools_json();
        let Json::Arr(items) = tools else {
            panic!("tools.json must be an array");
        };
        assert_eq!(items.len(), 14);
    }
}
