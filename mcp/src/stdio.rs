// Framed stdio client for a child StoneMesh Viewer. Stdin/stdout carry only
// bounded JSON frames; child stderr is drained separately into a small tail.
use crate::{
    http::{Failure, Response},
    json,
    stdio_protocol::{
        decode_response_frame, encode_cancel, encode_request, read_frame, FrameLine, WireRequest,
        MAX_RESPONSE_FRAME,
    },
};
use std::{
    io::{BufReader, Read, Write},
    process::{ChildStderr, ChildStdin, ChildStdout},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const WRITE_QUEUE: usize = 16;
// The MCP client has a single in-flight call; bound stale response buffering too.
const EVENT_QUEUE: usize = 2;
const STDERR_TAIL: usize = 8 * 1024;

enum Event {
    Response(u64, Response),
    Fatal(String),
    Closed(String),
}

pub struct StdioClient {
    writer: mpsc::SyncSender<Vec<u8>>,
    events: mpsc::Receiver<Event>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl StdioClient {
    pub fn spawn(
        stdin: ChildStdin,
        stdout: ChildStdout,
        stderr: ChildStderr,
    ) -> std::io::Result<Self> {
        Self::new(Box::new(stdin), Box::new(stdout), Some(Box::new(stderr)))
    }

    fn new(
        input: Box<dyn Write + Send>,
        output: Box<dyn Read + Send>,
        error: Option<Box<dyn Read + Send>>,
    ) -> std::io::Result<Self> {
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let stderr_thread = if let Some(mut error) = error {
            let buffer = stderr.clone();
            Some(
                thread::Builder::new()
                    .name("stonemesh-stdio-stderr".into())
                    .spawn(move || {
                        let mut chunk = [0u8; 4096];
                        loop {
                            match error.read(&mut chunk) {
                                Ok(0) | Err(_) => break,
                                Ok(read) => {
                                    if let Ok(mut tail) = buffer.lock() {
                                        tail.extend_from_slice(&chunk[..read]);
                                        if tail.len() > STDERR_TAIL {
                                            let drop = tail.len() - STDERR_TAIL;
                                            tail.drain(..drop);
                                        }
                                    }
                                }
                            }
                        }
                    })?,
            )
        } else {
            None
        };
        let closed = Arc::new(AtomicBool::new(false));
        let (write_tx, write_rx) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE);
        let (event_tx, event_rx) = mpsc::sync_channel::<Event>(EVENT_QUEUE);

        {
            let closed = closed.clone();
            let event_tx = event_tx.clone();
            let mut input = input;
            thread::Builder::new()
                .name("stonemesh-stdio-writer".into())
                .spawn(move || {
                    while let Ok(frame) = write_rx.recv() {
                        if let Err(error) = input.write_all(&frame).and_then(|_| input.flush()) {
                            closed.store(true, Ordering::Relaxed);
                            let _ = event_tx
                                .try_send(Event::Closed(format!("stdio write failed: {error}")));
                            break;
                        }
                    }
                })?;
        }
        {
            let closed = closed.clone();
            thread::Builder::new()
                .name("stonemesh-stdio-reader".into())
                .spawn(move || {
                    let mut reader = BufReader::new(output);
                    loop {
                        match read_frame(&mut reader, MAX_RESPONSE_FRAME) {
                            Ok(FrameLine::Line(line)) => match decode_response_frame(&line) {
                                Ok(wire) => {
                                    let response = Response {
                                        status: wire.status,
                                        content_type: wire.content_type,
                                        body: wire.body,
                                    };
                                    if event_tx.send(Event::Response(wire.id, response)).is_err() {
                                        break;
                                    }
                                }
                                Err(error) => {
                                    closed.store(true, Ordering::Relaxed);
                                    let _ = event_tx.try_send(Event::Fatal(format!(
                                        "invalid stdio response frame: {error}"
                                    )));
                                    break;
                                }
                            },
                            Ok(FrameLine::TooLarge) => {
                                closed.store(true, Ordering::Relaxed);
                                let _ = event_tx.try_send(Event::Fatal(format!(
                                    "stdio response frame exceeds {MAX_RESPONSE_FRAME} bytes"
                                )));
                                break;
                            }
                            Ok(FrameLine::Eof) | Ok(FrameLine::Truncated) => {
                                closed.store(true, Ordering::Relaxed);
                                let _ = event_tx.try_send(Event::Closed(
                                    "viewer closed the stdio transport".into(),
                                ));
                                break;
                            }
                            Err(error) => {
                                closed.store(true, Ordering::Relaxed);
                                let _ = event_tx
                                    .try_send(Event::Closed(format!("stdio read failed: {error}")));
                                break;
                            }
                        }
                    }
                })?;
        }
        Ok(Self {
            writer: write_tx,
            events: event_rx,
            next_id: AtomicU64::new(1),
            closed,
            stderr,
            stderr_thread: Mutex::new(stderr_thread),
        })
    }

    pub fn stderr_tail(&self) -> String {
        let Ok(tail) = self.stderr.lock() else {
            return String::new();
        };
        String::from_utf8_lossy(&tail).trim().to_owned()
    }

    // Call only after the child has exited or its pipes were closed.
    pub fn finish_stderr(&self) -> String {
        if let Ok(mut handle) = self.stderr_thread.lock() {
            if let Some(handle) = handle.take() {
                let _ = handle.join();
            }
        }
        self.stderr_tail()
    }

    fn send_frame(&self, frame: Vec<u8>) -> Result<(), Failure> {
        match self.writer.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(_)) => Err(Failure::Unavailable(
                "stdio transport write queue is full".into(),
            )),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(Failure::Unavailable(
                "stdio transport writer is closed".into(),
            )),
        }
    }

    fn cancel(&self, id: u64) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(frame) = encode_cancel(id) {
            let _ = self.writer.try_send(frame);
        }
    }

    pub fn request_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<Response, Failure> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(Failure::Unavailable("stdio transport is closed".into()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = encode_request(&WireRequest {
            id,
            method: method.to_owned(),
            path: path.to_owned(),
            body: body.map(|body| body.to_vec()),
        })
        .map_err(Failure::Protocol)?;
        self.send_frame(frame)?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.cancel(id);
                return Err(Failure::Timeout(format!(
                    "no stdio response within {} ms",
                    timeout.as_millis()
                )));
            }
            match self.events.recv_timeout(remaining) {
                Ok(Event::Response(response_id, response)) => {
                    if response_id == id {
                        return Ok(response);
                    }
                    if response_id == 0 {
                        return Err(Failure::Protocol(format!(
                            "viewer rejected stdio request: {}",
                            response_error_text(&response)
                        )));
                    }
                    // Late response from an earlier timed-out request: discard.
                }
                Ok(Event::Fatal(message)) => return Err(Failure::Protocol(message)),
                Ok(Event::Closed(message)) => return Err(Failure::Unavailable(message)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.cancel(id);
                    return Err(Failure::Timeout(format!(
                        "no stdio response within {} ms",
                        timeout.as_millis()
                    )));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Failure::Unavailable("stdio transport is closed".into()))
                }
            }
        }
    }
}

fn response_error_text(response: &Response) -> String {
    let text = String::from_utf8_lossy(&response.body);
    if let Ok(value) = json::parse(&text) {
        if let Some(error) = value.get("error") {
            let code = error.get("code").and_then(json::Json::as_str);
            let message = error.get("message").and_then(json::Json::as_str);
            if let (Some(code), Some(message)) = (code, message) {
                return format!("{message} ({code})");
            }
        }
    }
    text.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio_protocol::{decode_client_frame, encode_response, WireFrame, WireResponse};
    use std::io::{Cursor, ErrorKind};

    struct ChannelReader {
        rx: mpsc::Receiver<Vec<u8>>,
        data: Vec<u8>,
        pos: usize,
    }

    impl ChannelReader {
        fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
            Self {
                rx,
                data: Vec::new(),
                pos: 0,
            }
        }
    }

    impl Read for ChannelReader {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            while self.pos >= self.data.len() {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.data = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let count = (self.data.len() - self.pos).min(out.len());
            out[..count].copy_from_slice(&self.data[self.pos..self.pos + count]);
            self.pos += count;
            Ok(count)
        }
    }

    struct ChannelWriter {
        tx: mpsc::Sender<Vec<u8>>,
    }

    impl Write for ChannelWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.tx
                .send(buf.to_vec())
                .map_err(|_| std::io::Error::new(ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn client(
        responses: Vec<Vec<u8>>,
        keep_open: bool,
    ) -> (
        StdioClient,
        mpsc::Receiver<Vec<u8>>,
        Option<mpsc::Sender<Vec<u8>>>,
    ) {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        for response in responses {
            in_tx.send(response).unwrap();
        }
        let input_keep = if keep_open { Some(in_tx.clone()) } else { None };
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let client = StdioClient::new(
            Box::new(ChannelWriter { tx: out_tx }),
            Box::new(ChannelReader::new(in_rx)),
            None,
        )
        .unwrap();
        (client, out_rx, input_keep)
    }

    fn response_line(id: u64, content_type: &str, body: &[u8]) -> Vec<u8> {
        encode_response(&WireResponse {
            id,
            status: 200,
            content_type: content_type.into(),
            headers: Vec::new(),
            body: body.to_vec(),
        })
        .unwrap()
    }

    fn next_request_frame(rx: &mpsc::Receiver<Vec<u8>>) -> WireFrame {
        let mut line = Vec::new();
        loop {
            let chunk = rx
                .recv_timeout(Duration::from_secs(2))
                .expect("writer frame");
            line.extend_from_slice(&chunk);
            if line.contains(&b'\n') {
                break;
            }
        }
        decode_client_frame(&line[..line.len() - 1]).unwrap()
    }

    #[test]
    fn correlates_response_ids_and_discards_stale_frames() {
        let (client, out_rx, _keep) = client(
            vec![
                response_line(2, "application/json", b"stale"),
                response_line(1, "application/json", b"{\"ok\":true}"),
            ],
            true,
        );
        let response = client
            .request_raw("GET", "/v1/info", None, Duration::from_secs(2))
            .unwrap();
        assert_eq!(response.body, b"{\"ok\":true}");
        match next_request_frame(&out_rx) {
            WireFrame::Request(request) => {
                assert_eq!(request.id, 1);
                assert_eq!(request.method, "GET");
                assert_eq!(request.path, "/v1/info");
            }
            other => panic!("expected request, got {other:?}"),
        }
    }

    #[test]
    fn binary_png_response_round_trips_through_base64_frame() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\xff\xfe\x00binary".to_vec();
        let (client, _out, _keep) = client(vec![response_line(1, "image/png", &png)], false);
        let response = client
            .request_raw(
                "POST",
                "/v1/screenshot",
                Some(b"{}"),
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, "image/png");
        assert_eq!(response.body, png);
    }

    #[test]
    fn timeout_sends_cancel_and_reports_timeout() {
        let (client, out_rx, keep) = client(Vec::new(), true);
        let error = client
            .request_raw(
                "POST",
                "/v1/compare",
                Some(b"{}"),
                Duration::from_millis(30),
            )
            .expect_err("timeout");
        assert!(matches!(error, Failure::Timeout(_)), "{error:?}");
        match next_request_frame(&out_rx) {
            WireFrame::Request(request) => assert_eq!(request.id, 1),
            other => panic!("expected request, got {other:?}"),
        }
        match next_request_frame(&out_rx) {
            WireFrame::Cancel(id) => assert_eq!(id, 1),
            other => panic!("expected cancel, got {other:?}"),
        }
        drop(keep);
    }

    #[test]
    fn malformed_response_and_eof_are_reported() {
        let (bad, _out, _keep) = client(vec![b"not json\n".to_vec()], true);
        let error = bad
            .request_raw("GET", "/v1/health", None, Duration::from_secs(2))
            .expect_err("malformed");
        assert!(matches!(error, Failure::Protocol(_)), "{error:?}");

        let (closed, _out, _keep) = client(Vec::new(), false);
        let error = closed
            .request_raw("GET", "/v1/health", None, Duration::from_secs(2))
            .expect_err("eof");
        assert!(matches!(error, Failure::Unavailable(_)), "{error:?}");

        let mut cursor = Cursor::new(b"x".repeat(9));
        assert_eq!(read_frame(&mut cursor, 8).unwrap(), FrameLine::Truncated);
        let mut cursor = Cursor::new(b"123456789\nnext\n".to_vec());
        assert_eq!(read_frame(&mut cursor, 8).unwrap(), FrameLine::TooLarge);
        assert_eq!(
            read_frame(&mut cursor, 8).unwrap(),
            FrameLine::Line(b"next".to_vec())
        );
    }

    #[test]
    fn id_zero_server_error_is_decoded_and_reported() {
        let error = encode_response(&WireResponse {
            id: 0,
            status: 400,
            content_type: "application/json".into(),
            headers: Vec::new(),
            body: br#"{"error":{"code":"bad_request","message":"bad frame"}}"#.to_vec(),
        })
        .unwrap();
        let (client, _out, _keep) = client(
            vec![
                error,
                response_line(2, "application/json", b"{\"after\":true}"),
            ],
            true,
        );
        let failure = client
            .request_raw("GET", "/v1/health", None, Duration::from_secs(2))
            .unwrap_err();
        match failure {
            Failure::Protocol(message) => {
                assert!(message.contains("bad frame"), "{message}");
                assert!(message.contains("bad_request"), "{message}");
            }
            other => panic!("expected protocol error, got {other:?}"),
        }
        let response = client
            .request_raw("GET", "/v1/info", None, Duration::from_secs(2))
            .unwrap();
        assert_eq!(response.body, b"{\"after\":true}");
    }

    #[test]
    fn stderr_is_drained_separately_from_protocol_responses() {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        in_tx
            .send(response_line(1, "application/json", b"{\"ok\":true}"))
            .unwrap();
        drop(in_tx);
        let (out_tx, _out_rx) = mpsc::channel::<Vec<u8>>();
        let client = StdioClient::new(
            Box::new(ChannelWriter { tx: out_tx }),
            Box::new(ChannelReader::new(in_rx)),
            Some(Box::new(Cursor::new(b"viewer diagnostic\n".to_vec()))),
        )
        .unwrap();
        let response = client
            .request_raw("GET", "/v1/health", None, Duration::from_secs(2))
            .unwrap();
        assert_eq!(response.body, b"{\"ok\":true}");
        assert_eq!(client.finish_stderr(), "viewer diagnostic");
    }

    #[test]
    fn oversized_request_body_is_rejected_before_sending() {
        let (client, out_rx, _keep) = client(Vec::new(), true);
        let body = vec![b'x'; crate::stdio_protocol::MAX_REQUEST_BODY + 1];
        let error = client
            .request_raw("POST", "/v1/open", Some(&body), Duration::from_secs(1))
            .expect_err("too large");
        assert!(matches!(error, Failure::Protocol(_)), "{error:?}");
        assert!(out_rx.try_recv().is_err());
    }
}
