// Bounded newline-delimited JSON framing shared by the Viewer stdio server and
// the MCP client. Binary bodies are base64 so PNG responses stay line-safe.
use crate::json::{self, Json};
use std::io::{BufRead, Write};

pub const MAX_REQUEST_BODY: usize = 1 << 20;
// 4096x4096 RGBA is 64 MiB; 72 MiB leaves headroom for PNG/zlib framing
// without the 128 MiB multi-copy peak that did not match any API limit.
pub const MAX_RESPONSE_BODY: usize = 72 << 20;
pub const MAX_HEADERS: usize = 64;
pub const MAX_ID: u64 = 9_007_199_254_740_991;
const FRAME_OVERHEAD: usize = 256 * 1024;

const fn base64_len(len: usize) -> usize {
    (len + 2) / 3 * 4
}

pub const MAX_REQUEST_FRAME: usize = base64_len(MAX_REQUEST_BODY) + FRAME_OVERHEAD;
pub const MAX_RESPONSE_FRAME: usize = base64_len(MAX_RESPONSE_BODY) + FRAME_OVERHEAD;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireRequest {
    pub id: u64,
    pub method: String,
    pub path: String,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireResponse {
    pub id: u64,
    pub status: u16,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireFrame {
    Request(WireRequest),
    Cancel(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameError {
    pub id: u64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameLine {
    Line(Vec<u8>),
    TooLarge,
    Eof,
    Truncated,
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode_into(input: &[u8], out: &mut String) {
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
}

pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(base64_len(input.len()));
    base64_encode_into(input, &mut out);
    out
}

fn b64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err("base64 length is not a multiple of 4".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let chunks = bytes.len() / 4;
    for (index, chunk) in bytes.chunks_exact(4).enumerate() {
        let last = index + 1 == chunks;
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("base64 padding is in the wrong place".into());
        }
        let a = b64_value(chunk[0]).ok_or_else(|| "invalid base64 character".to_owned())?;
        let b = b64_value(chunk[1]).ok_or_else(|| "invalid base64 character".to_owned())?;
        let c_pad = chunk[2] == b'=';
        let d_pad = chunk[3] == b'=';
        if (c_pad && !d_pad) || ((c_pad || d_pad) && !last) {
            return Err("base64 padding is in the wrong place".into());
        }
        let c = if c_pad {
            0
        } else {
            b64_value(chunk[2]).ok_or_else(|| "invalid base64 character".to_owned())?
        };
        let d = if d_pad {
            0
        } else {
            b64_value(chunk[3]).ok_or_else(|| "invalid base64 character".to_owned())?
        };
        if (c_pad && b & 0x0f != 0) || (d_pad && !c_pad && c & 0x03 != 0) {
            return Err("non-canonical base64 padding bits".into());
        }
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | d as u32;
        out.push((n >> 16) as u8);
        if !c_pad {
            out.push((n >> 8) as u8);
        }
        if !d_pad {
            out.push(n as u8);
        }
    }
    Ok(out)
}

pub fn read_frame<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<FrameLine> {
    let mut out = Vec::new();
    let mut too_large = false;
    let mut any = false;
    loop {
        let buf = loop {
            match reader.fill_buf() {
                Ok(buf) => break buf,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        };
        if buf.is_empty() {
            return Ok(if any {
                FrameLine::Truncated
            } else {
                FrameLine::Eof
            });
        }
        let (take, newline) = match buf.iter().position(|&byte| byte == b'\n') {
            Some(position) => (position + 1, true),
            None => (buf.len(), false),
        };
        any = true;
        if !too_large {
            if out.len().saturating_add(take) > max {
                too_large = true;
                out.clear();
            } else {
                out.extend_from_slice(&buf[..take]);
            }
        }
        reader.consume(take);
        if newline {
            if too_large {
                return Ok(FrameLine::TooLarge);
            }
            if out.last() == Some(&b'\n') {
                out.pop();
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(FrameLine::Line(out));
        }
    }
}

pub fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> std::io::Result<()> {
    writer.write_all(frame)?;
    writer.flush()
}

fn parse_id(value: &Json) -> Option<u64> {
    let id = value.as_i64()?;
    if id <= 0 || id as u64 > MAX_ID {
        return None;
    }
    Some(id as u64)
}

fn parse_response_id(value: &Json) -> Option<u64> {
    let id = value.as_i64()?;
    if id < 0 || id as u64 > MAX_ID {
        return None;
    }
    Some(id as u64)
}

fn validate_request_id(id: u64) -> Result<(), String> {
    if id == 0 || id > MAX_ID {
        return Err(format!("request id must be from 1 to {MAX_ID}"));
    }
    Ok(())
}

fn validate_response_id(id: u64) -> Result<(), String> {
    if id > MAX_ID {
        return Err(format!("response id must be from 0 to {MAX_ID}"));
    }
    Ok(())
}

fn normalize_method(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err("method must be a non-empty HTTP token".into());
    }
    Ok(value.to_ascii_uppercase())
}

fn id_json(id: u64) -> Json {
    Json::Num(id as f64)
}

fn append_line(mut text: String, max: usize) -> Result<Vec<u8>, String> {
    let len = text.len().saturating_add(1);
    if len > max {
        return Err(format!("frame is too large ({len} bytes, limit {max})"));
    }
    text.push('\n');
    Ok(text.into_bytes())
}

pub fn encode_request(request: &WireRequest) -> Result<Vec<u8>, String> {
    validate_request_id(request.id)?;
    let method = normalize_method(&request.method)?;
    if !request.path.starts_with('/') {
        return Err("path must start with /".into());
    }
    let body = match &request.body {
        Some(body) if body.len() > MAX_REQUEST_BODY => {
            return Err(format!(
                "request body is too large ({} bytes, limit {MAX_REQUEST_BODY})",
                body.len()
            ));
        }
        Some(body) => Json::Str(base64_encode(body)),
        None => Json::Null,
    };
    let mut fields = vec![
        ("id".into(), id_json(request.id)),
        ("method".into(), Json::Str(method)),
        ("path".into(), Json::Str(request.path.clone())),
    ];
    if !matches!(body, Json::Null) {
        fields.push(("body_b64".into(), body));
    }
    let text = Json::Obj(fields).stringify();
    append_line(text, MAX_REQUEST_FRAME)
}

pub fn encode_cancel(id: u64) -> Result<Vec<u8>, String> {
    validate_request_id(id)?;
    let text = Json::Obj(vec![
        ("id".into(), id_json(id)),
        ("cancel".into(), Json::Bool(true)),
    ])
    .stringify();
    append_line(text, MAX_REQUEST_FRAME)
}

pub fn decode_client_frame(bytes: &[u8]) -> Result<WireFrame, FrameError> {
    let text = std::str::from_utf8(bytes).map_err(|_| FrameError {
        id: 0,
        message: "stdio frame is not UTF-8".into(),
    })?;
    let value = json::parse(text).map_err(|error| FrameError {
        id: 0,
        message: format!("invalid JSON frame: {error}"),
    })?;
    if !matches!(value, Json::Obj(_)) {
        return Err(FrameError {
            id: 0,
            message: "stdio frame must be a JSON object".into(),
        });
    }
    let parsed_id = value.get("id").and_then(parse_id);
    let fail = |message: String| FrameError {
        id: parsed_id.unwrap_or(0),
        message,
    };
    let id = parsed_id.ok_or_else(|| fail("id must be a positive integer".into()))?;
    if value.get("cancel") == Some(&Json::Bool(true)) {
        return Ok(WireFrame::Cancel(id));
    }
    let method = value
        .get("method")
        .and_then(Json::as_str)
        .ok_or_else(|| fail("method is required".into()))?;
    let method = normalize_method(method).map_err(&fail)?;
    let path = value
        .get("path")
        .and_then(Json::as_str)
        .filter(|path| path.starts_with('/'))
        .ok_or_else(|| fail("path must start with /".into()))?
        .to_owned();
    let body = match value.get("body_b64") {
        None | Some(Json::Null) => None,
        Some(Json::Str(encoded)) => {
            let body = base64_decode(encoded)
                .map_err(|error| fail(format!("invalid body_b64: {error}")))?;
            if body.len() > MAX_REQUEST_BODY {
                return Err(fail(format!(
                    "request body is too large ({} bytes, limit {MAX_REQUEST_BODY})",
                    body.len()
                )));
            }
            Some(body)
        }
        Some(_) => return Err(fail("body_b64 must be a string".into())),
    };
    Ok(WireFrame::Request(WireRequest {
        id,
        method,
        path,
        body,
    }))
}

pub fn encode_response(response: &WireResponse) -> Result<Vec<u8>, String> {
    validate_response_id(response.id)?;
    if !(100..=599).contains(&response.status) {
        return Err("status must be an integer from 100 to 599".into());
    }
    if response.body.len() > MAX_RESPONSE_BODY {
        return Err(format!(
            "response body is too large ({} bytes, limit {MAX_RESPONSE_BODY})",
            response.body.len()
        ));
    }
    if response.headers.len() > MAX_HEADERS {
        return Err(format!(
            "too many response headers ({} > {MAX_HEADERS})",
            response.headers.len()
        ));
    }
    if response.content_type.contains(['\r', '\n']) {
        return Err("content_type must not contain line breaks".into());
    }
    for (name, value) in &response.headers {
        if name.is_empty() || name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
            return Err("response headers must not contain line breaks".into());
        }
    }
    let mut text = String::with_capacity(base64_len(response.body.len()) + 1024);
    text.push_str("{\"id\":");
    text.push_str(&id_json(response.id).stringify());
    text.push_str(",\"status\":");
    text.push_str(&response.status.to_string());
    text.push_str(",\"content_type\":");
    text.push_str(&Json::Str(response.content_type.clone()).stringify());
    text.push_str(",\"headers\":[");
    for (index, (name, value)) in response.headers.iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        text.push('[');
        text.push_str(&Json::Str(name.clone()).stringify());
        text.push(',');
        text.push_str(&Json::Str(value.clone()).stringify());
        text.push(']');
    }
    text.push_str("],\"body_b64\":\"");
    base64_encode_into(&response.body, &mut text);
    text.push_str("\"}\n");
    if text.len() > MAX_RESPONSE_FRAME {
        return Err(format!(
            "frame is too large ({} bytes, limit {MAX_RESPONSE_FRAME})",
            text.len()
        ));
    }
    Ok(text.into_bytes())
}

pub fn decode_response_frame(bytes: &[u8]) -> Result<WireResponse, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "stdio frame is not UTF-8".to_owned())?;
    let value = json::parse(text).map_err(|error| format!("invalid JSON frame: {error}"))?;
    if !matches!(value, Json::Obj(_)) {
        return Err("stdio frame must be a JSON object".into());
    }
    let id = value
        .get("id")
        .and_then(parse_response_id)
        .ok_or_else(|| format!("id must be an integer from 0 to {MAX_ID}"))?;
    let status = value
        .get("status")
        .and_then(Json::as_i64)
        .filter(|status| (100..=599).contains(status))
        .ok_or_else(|| "status must be an integer from 100 to 599".to_owned())?
        as u16;
    let content_type = value
        .get("content_type")
        .and_then(Json::as_str)
        .filter(|value| !value.contains(['\r', '\n']))
        .ok_or_else(|| "content_type must be a string".to_owned())?
        .to_owned();
    let mut headers = Vec::new();
    if let Some(value) = value.get("headers") {
        let Json::Arr(items) = value else {
            return Err("headers must be an array".into());
        };
        if items.len() > MAX_HEADERS {
            return Err("too many response headers".into());
        }
        for item in items {
            let Json::Arr(pair) = item else {
                return Err("header entry must be a [name, value] pair".into());
            };
            if pair.len() != 2 {
                return Err("header entry must be a [name, value] pair".into());
            }
            let (Some(name), Some(header_value)) = (pair[0].as_str(), pair[1].as_str()) else {
                return Err("header name and value must be strings".into());
            };
            if name.is_empty() || name.contains(['\r', '\n']) || header_value.contains(['\r', '\n'])
            {
                return Err("invalid response header".into());
            }
            headers.push((name.to_owned(), header_value.to_owned()));
        }
    }
    let body_b64 = value
        .get("body_b64")
        .and_then(Json::as_str)
        .ok_or_else(|| "body_b64 must be a string".to_owned())?;
    let body = base64_decode(body_b64).map_err(|error| format!("invalid body_b64: {error}"))?;
    if body.len() > MAX_RESPONSE_BODY {
        return Err(format!(
            "response body is too large ({} bytes, limit {MAX_RESPONSE_BODY})",
            body.len()
        ));
    }
    Ok(WireResponse {
        id,
        status,
        content_type,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn base64_round_trips_arbitrary_binary() {
        for case in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"\x89PNG\r\n\x1a\n\x00\xff\xfe",
            &[0u8; 257],
        ] {
            let encoded = base64_encode(case);
            assert_eq!(base64_decode(&encoded).unwrap(), case);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("a===").is_err());
        assert!(base64_decode("ab=c").is_err());
        assert!(base64_decode("ab$=").is_err());
        assert_eq!(base64_decode("AA==").unwrap(), vec![0u8]);
        assert_eq!(base64_decode("AAA=").unwrap(), vec![0u8, 0]);
        assert_eq!(base64_decode("AAE=").unwrap(), vec![0u8, 1]);
        assert!(base64_decode("AB==").is_err());
        assert!(base64_decode("AAB=").is_err());
        assert!(base64_decode("AAC=").is_err());
    }

    #[test]
    fn request_and_binary_response_frames_round_trip() {
        let request = WireRequest {
            id: 41,
            method: "POST".into(),
            path: "/v1/open".into(),
            body: Some(br#"{"path":"C:\\models\\a.glb"}"#.to_vec()),
        };
        let encoded = encode_request(&request).unwrap();
        assert!(encoded.ends_with(b"\n"));
        assert_eq!(
            decode_client_frame(&encoded[..encoded.len() - 1]).unwrap(),
            WireFrame::Request(request)
        );
        let cancel = encode_cancel(41).unwrap();
        assert_eq!(
            decode_client_frame(&cancel[..cancel.len() - 1]).unwrap(),
            WireFrame::Cancel(41)
        );
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff".to_vec();
        let response = WireResponse {
            id: 41,
            status: 200,
            content_type: "image/png".into(),
            headers: vec![("Retry-After".into(), "1".into())],
            body: png.clone(),
        };
        let encoded = encode_response(&response).unwrap();
        let text = std::str::from_utf8(&encoded).unwrap();
        assert_eq!(text.matches('\n').count(), 1);
        assert_eq!(
            decode_response_frame(&encoded[..encoded.len() - 1]).unwrap(),
            response
        );
        assert_eq!(
            decode_response_frame(&encoded[..encoded.len() - 1])
                .unwrap()
                .body,
            png
        );
    }

    #[test]
    fn rejects_malformed_and_non_positive_ids_and_payloads() {
        for bad in [
            "not json",
            "[]",
            r#"{"method":"GET","path":"/v1/info"}"#,
            r#"{"id":0,"method":"GET","path":"/v1/info"}"#,
            r#"{"id":-1,"method":"GET","path":"/v1/info"}"#,
            r#"{"id":1.5,"method":"GET","path":"/v1/info"}"#,
            r#"{"id":"1","method":"GET","path":"/v1/info"}"#,
            r#"{"id":1,"method":"GET","path":"v1/info"}"#,
            r#"{"id":1,"method":"","path":"/v1/info"}"#,
            r#"{"id":1,"method":"GE T","path":"/v1/info"}"#,
            r#"{"id":1,"method":"POST","path":"/v1/open","body_b64":"%%%"}"#,
            r#"{"id":1,"method":"POST","path":"/v1/open","body_b64":5}"#,
            r#"{"id":1,"cancel":false}"#,
        ] {
            let error = decode_client_frame(bad.as_bytes()).expect_err(bad);
            assert!(error.id <= 1, "{bad}: {:?}", error);
        }
        for bad in [
            r#"{"id":1,"method":"GET","path":"v1/info"}"#,
            r#"{"id":1,"method":"","path":"/v1/info"}"#,
            r#"{"id":1,"method":"GE T","path":"/v1/info"}"#,
            r#"{"id":1,"method":"POST","path":"/v1/open","body_b64":"%%%"}"#,
            r#"{"id":1,"method":"POST","path":"/v1/open","body_b64":5}"#,
            r#"{"id":1,"cancel":false}"#,
        ] {
            assert_eq!(
                decode_client_frame(bad.as_bytes()).unwrap_err().id,
                1,
                "{bad}"
            );
        }
        assert_eq!(
            decode_client_frame(br#"{"id":1,"cancel":true}"#).unwrap(),
            WireFrame::Cancel(1)
        );
        assert_eq!(
            decode_client_frame(br#"{"id":1,"method":"post","path":"/v1/open"}"#).unwrap(),
            WireFrame::Request(WireRequest {
                id: 1,
                method: "POST".into(),
                path: "/v1/open".into(),
                body: None,
            })
        );
        assert_eq!(
            decode_response_frame(
                br#"{"id":0,"status":400,"content_type":"application/json","headers":[],"body_b64":""}"#
            )
            .unwrap()
            .id,
            0
        );
        for bad in [
            "not json",
            "[]",
            r#"{"id":-1,"status":200,"content_type":"image/png","headers":[],"body_b64":""}"#,
            r#"{"id":9007199254740992,"status":200,"content_type":"image/png","headers":[],"body_b64":""}"#,
            r#"{"id":1,"status":99,"content_type":"image/png","headers":[],"body_b64":""}"#,
            r#"{"id":1,"status":600,"content_type":"image/png","headers":[],"body_b64":""}"#,
            r#"{"id":1,"status":200,"headers":[],"body_b64":""}"#,
            r#"{"id":1,"status":200,"content_type":"image/png","headers":[["a"]],"body_b64":""}"#,
            r#"{"id":1,"status":200,"content_type":"image/png","headers":[],"body_b64":"*"}"#,
            r#"{"id":1,"status":200,"content_type":"image/png","headers":[],"body_b64":5}"#,
        ] {
            assert!(
                decode_response_frame(bad.as_bytes()).is_err(),
                "accepted {bad}"
            );
        }
        for id in [0u64, MAX_ID + 1] {
            let request = WireRequest {
                id,
                method: "GET".into(),
                path: "/v1/info".into(),
                body: None,
            };
            assert!(encode_request(&request).is_err(), "request id {id}");
            assert!(encode_cancel(id).is_err(), "cancel id {id}");
        }
        assert!(encode_cancel(MAX_ID).is_ok());
        let response = WireResponse {
            id: MAX_ID + 1,
            status: 200,
            content_type: "application/json".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert!(encode_response(&response).is_err());
        assert!(encode_response(&WireResponse {
            id: 0,
            status: 500,
            ..response
        })
        .is_ok());
        assert!(encode_response(&WireResponse {
            id: 1,
            status: 99,
            content_type: "application/json".into(),
            headers: Vec::new(),
            body: Vec::new(),
        })
        .is_err());
    }

    #[test]
    fn frame_reader_is_bounded_and_resynchronizes_after_oversize() {
        let mut input = Cursor::new(b"123456789\nok\r\n".to_vec());
        assert_eq!(read_frame(&mut input, 8).unwrap(), FrameLine::TooLarge);
        assert_eq!(
            read_frame(&mut input, 8).unwrap(),
            FrameLine::Line(b"ok".to_vec())
        );
        assert_eq!(read_frame(&mut input, 8).unwrap(), FrameLine::Eof);

        let mut truncated = Cursor::new(b"partial".to_vec());
        assert_eq!(
            read_frame(&mut truncated, 64).unwrap(),
            FrameLine::Truncated
        );

        let huge = format!("{}\nnext\n", "x".repeat(MAX_REQUEST_FRAME + 10));
        let mut reader = Cursor::new(huge.into_bytes());
        assert_eq!(
            read_frame(&mut reader, MAX_REQUEST_FRAME).unwrap(),
            FrameLine::TooLarge
        );
        assert_eq!(
            read_frame(&mut reader, 64).unwrap(),
            FrameLine::Line(b"next".to_vec())
        );
    }

    #[test]
    fn oversized_request_body_is_rejected_before_framing() {
        let request = WireRequest {
            id: 7,
            method: "POST".into(),
            path: "/v1/open".into(),
            body: Some(vec![b'x'; MAX_REQUEST_BODY + 1]),
        };
        assert!(encode_request(&request).is_err());
    }
}
