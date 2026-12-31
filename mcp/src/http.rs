// Minimal loopback HTTP/1.1 client for the StoneMesh Viewer local API.
use crate::json::{self, Json};
use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    time::Duration,
};

const MAX_RESPONSE: usize = 128 << 20;

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum Failure {
    Unavailable(String),
    Api {
        status: u16,
        code: String,
        message: String,
    },
    Protocol(String),
    Timeout(String),
}

pub enum Probe {
    Ours(Json),
    Foreign,
    Closed,
}

fn connect(port: u16, timeout: Duration) -> std::io::Result<TcpStream> {
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let stream = TcpStream::connect_timeout(&address, timeout.min(Duration::from_secs(3)))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    Ok(stream)
}

fn exchange(port: u16, request: &[u8], timeout: Duration) -> std::io::Result<Vec<u8>> {
    let mut stream = connect(port, timeout)?;
    stream.write_all(request)?;
    stream.flush()?;
    let mut data = Vec::with_capacity(4096);
    let mut buffer = [0u8; 16 << 10];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if data.len() + read > MAX_RESPONSE {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "response is too large",
                    ));
                }
                data.extend_from_slice(&buffer[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(data)
}

fn find_header_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_response(data: Vec<u8>) -> Result<Response, Failure> {
    let Some(end) = find_header_end(&data) else {
        return Err(Failure::Protocol("invalid HTTP response".into()));
    };
    let head = std::str::from_utf8(&data[..end])
        .map_err(|_| Failure::Protocol("HTTP headers are not UTF-8".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| Failure::Protocol("missing HTTP status line".into()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| Failure::Protocol("invalid HTTP status line".into()))?;
    let mut content_type = String::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.trim().eq_ignore_ascii_case("content-type") {
            content_type = value.to_owned();
        } else if name.trim().eq_ignore_ascii_case("content-length") {
            content_length = value.parse::<usize>().ok();
        } else if name.trim().eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            return Err(Failure::Protocol(
                "chunked HTTP responses are not supported".into(),
            ));
        }
    }
    let mut body = data[end + 4..].to_vec();
    if let Some(length) = content_length {
        if body.len() < length {
            return Err(Failure::Protocol("truncated HTTP response".into()));
        }
        body.truncate(length);
    }
    Ok(Response {
        status,
        content_type,
        body,
    })
}

fn parse_api_error(response: &Response) -> Failure {
    let mut code = "http_error".to_owned();
    let mut message = String::from_utf8_lossy(&response.body[..response.body.len().min(300)])
        .trim()
        .to_owned();
    if let Ok(value) = json::parse(String::from_utf8_lossy(&response.body).as_ref()) {
        if let Some(error) = value.get("error") {
            if let Some(found) = error.get("code").and_then(Json::as_str) {
                code = found.to_owned();
            }
            if let Some(found) = error.get("message").and_then(Json::as_str) {
                message = found.to_owned();
            }
        }
    }
    Failure::Api {
        status: response.status,
        code,
        message,
    }
}

fn exchange_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Response, Failure> {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json, image/png\r\nConnection: close\r\n"
    );
    if let Some(body) = body {
        head.push_str("Content-Type: application/json; charset=utf-8\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut raw = head.into_bytes();
    if let Some(body) = body {
        raw.extend_from_slice(body);
    }
    let data =
        exchange(port, &raw, timeout).map_err(|error| Failure::Unavailable(error.to_string()))?;
    parse_response(data)
}

pub fn request_raw(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Response, Failure> {
    exchange_request(port, method, path, body, timeout)
}

pub fn request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Response, Failure> {
    let response = exchange_request(port, method, path, body, timeout)?;
    check_response(response)
}

pub fn check_response(response: Response) -> Result<Response, Failure> {
    if response.status >= 400 {
        Err(parse_api_error(&response))
    } else {
        Ok(response)
    }
}

pub fn own_health(response: &Response) -> Option<Json> {
    if response.status != 200 {
        return None;
    }
    let value = json::parse(String::from_utf8_lossy(&response.body).as_ref()).ok()?;
    let ours = value.get("ok") == Some(&Json::Bool(true))
        && value.get("app").and_then(Json::as_str) == Some("StoneMesh Viewer");
    ours.then_some(value)
}

pub fn health(port: u16, timeout: Duration) -> Probe {
    // Use a short connect timeout so startup polling never stalls for the
    // full health timeout while the viewer has not opened its port yet.
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream =
        match TcpStream::connect_timeout(&address, timeout.min(Duration::from_millis(150))) {
            Ok(stream) => stream,
            Err(_) => return Probe::Closed,
        };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = format!(
        "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() || stream.flush().is_err() {
        return Probe::Foreign;
    }
    let mut data = Vec::with_capacity(512);
    let mut buffer = [0u8; 2048];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                data.extend_from_slice(&buffer[..read]);
                if data.len() > 1 << 20 {
                    return Probe::Foreign;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Probe::Foreign,
        }
    }
    match parse_response(data) {
        Ok(response) => match own_health(&response) {
            Some(value) => Probe::Ours(value),
            None => Probe::Foreign,
        },
        _ => Probe::Foreign,
    }
}
