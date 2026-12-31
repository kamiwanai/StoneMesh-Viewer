// Direct child stdin/stdout transport for the local API. Uses the same
// ApiCall queue and View::api_handle dispatch as HTTP, without opening a port.
use super::stdio_protocol::{
    decode_client_frame, encode_response, read_frame, write_frame, FrameLine, WireFrame,
    WireRequest, WireResponse, MAX_REQUEST_BODY, MAX_REQUEST_FRAME,
};
use super::{
    busy_response, parse_query, percent_decode, transport, ApiCall, Request, Response, WAKE,
};
use std::{
    collections::HashMap,
    io::BufReader,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::PostMessageW,
};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);
// Rendezvous handoff: at most one frame in the writer and one waiter holding
// an encoded frame. With 2 pending requests the adversarial peak is bounded:
// writer frame <= MAX_RESPONSE_FRAME (~97 MiB) + 2 raw response bodies
// (<= 2 * 72 MiB) + one base64-in-JSON output string (~97 MiB) ~= 338 MiB.
const OUTPUT_QUEUE: usize = 0;
const STDIO_PENDING_CALLS: usize = 2;

pub struct StdioServer {
    rx: mpsc::Receiver<ApiCall>,
    stop: Arc<AtomicBool>,
    pending: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    writer: mpsc::SyncSender<Vec<u8>>,
}

fn wake(hwnd_bits: usize) -> bool {
    unsafe { PostMessageW(HWND(hwnd_bits as _), WAKE, WPARAM(0), LPARAM(0)).is_ok() }
}

fn cancel_all(pending: &Mutex<HashMap<u64, Arc<AtomicBool>>>) {
    if let Ok(map) = pending.lock() {
        for cancel in map.values() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

fn wire_response(id: u64, response: Response) -> WireResponse {
    WireResponse {
        id,
        status: response.status,
        content_type: response.content_type.to_owned(),
        headers: response.headers,
        body: response.body,
    }
}

fn error_frame(id: u64, status: u16, code: &str, message: impl Into<String>) -> Vec<u8> {
    let wire = wire_response(id, Response::error(status, code, message));
    encode_response(&wire).unwrap_or_else(|_| Vec::new())
}

fn parse_target(target: &str) -> Result<(String, Vec<(String, String)>), String> {
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    if !raw_path.starts_with('/') {
        return Err("request path must start with /".into());
    }
    let path = percent_decode(raw_path, false)?;
    let query = parse_query(raw_query)?;
    Ok((path, query))
}

fn send_error(writer: &mpsc::SyncSender<Vec<u8>>, id: u64, status: u16, code: &str, message: &str) {
    let frame = error_frame(id, status, code, message);
    if !frame.is_empty() {
        let _ = writer.try_send(frame);
    }
}

fn remove_pending(pending: &Mutex<HashMap<u64, Arc<AtomicBool>>>, id: u64) {
    if let Ok(mut map) = pending.lock() {
        map.remove(&id);
    }
}

fn deliver_response(
    id: u64,
    response: Response,
    writer: &mpsc::SyncSender<Vec<u8>>,
    stop: &AtomicBool,
    pending: &Mutex<HashMap<u64, Arc<AtomicBool>>>,
    encode_lock: &Mutex<()>,
) {
    let Ok(_guard) = encode_lock.lock() else {
        remove_pending(pending, id);
        return;
    };
    if stop.load(Ordering::Relaxed) {
        remove_pending(pending, id);
        return;
    }
    let mut frame = match encode_response(&wire_response(id, response)) {
        Ok(frame) => frame,
        Err(_) => {
            let fallback = Response::error(
                500,
                "response_encode_failed",
                "viewer response could not be encoded for stdio",
            );
            match encode_response(&wire_response(id, fallback)) {
                Ok(frame) => frame,
                Err(_) => {
                    remove_pending(pending, id);
                    return;
                }
            }
        }
    };
    loop {
        if stop.load(Ordering::Relaxed) {
            remove_pending(pending, id);
            return;
        }
        match writer.try_send(frame) {
            Ok(()) => {
                remove_pending(pending, id);
                return;
            }
            Err(mpsc::TrySendError::Full(returned)) => {
                frame = returned;
                thread::sleep(Duration::from_millis(5));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                remove_pending(pending, id);
                return;
            }
        }
    }
}

impl StdioServer {
    pub fn start(hwnd: HWND) -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<ApiCall>(transport::PENDING_CALLS);
        let stop = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(Mutex::new(HashMap::<u64, Arc<AtomicBool>>::new()));
        let (writer, write_rx) = mpsc::sync_channel::<Vec<u8>>(OUTPUT_QUEUE);
        let encode_lock = Arc::new(Mutex::new(()));
        let hwnd_bits = hwnd.0 as usize;

        {
            let writer_stop = stop.clone();
            thread::Builder::new()
                .name("stonemesh-api-stdio-writer".into())
                .spawn(move || {
                    let stdout = std::io::stdout();
                    let mut out = stdout.lock();
                    while let Ok(frame) = write_rx.recv() {
                        if write_frame(&mut out, &frame).is_err() {
                            writer_stop.store(true, Ordering::Relaxed);
                            let _ = wake(hwnd_bits);
                            break;
                        }
                    }
                })
                .map_err(|error| format!("Could not start stdio writer: {error}"))?;
        }

        let reader_tx = tx.clone();
        let reader_writer = writer.clone();
        let reader_stop = stop.clone();
        let reader_pending = pending.clone();
        thread::Builder::new()
            .name("stonemesh-api-stdio".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut input = BufReader::new(stdin.lock());
                loop {
                    if reader_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let line = match read_frame(&mut input, MAX_REQUEST_FRAME) {
                        Ok(FrameLine::Line(line)) => line,
                        Ok(FrameLine::TooLarge) => {
                            send_error(
                                &reader_writer,
                                0,
                                413,
                                "request_too_large",
                                "stdio frame is too large",
                            );
                            continue;
                        }
                        Ok(FrameLine::Eof) | Ok(FrameLine::Truncated) | Err(_) => {
                            reader_stop.store(true, Ordering::Relaxed);
                            cancel_all(&reader_pending);
                            let _ = wake(hwnd_bits);
                            break;
                        }
                    };
                    let frame = match decode_client_frame(&line) {
                        Ok(frame) => frame,
                        Err(error) => {
                            send_error(
                                &reader_writer,
                                error.id,
                                400,
                                "bad_request",
                                &error.message,
                            );
                            continue;
                        }
                    };
                    let request = match frame {
                        WireFrame::Cancel(id) => {
                            if let Ok(map) = reader_pending.lock() {
                                if let Some(cancel) = map.get(&id) {
                                    cancel.store(true, Ordering::Relaxed);
                                }
                            }
                            continue;
                        }
                        WireFrame::Request(request) => request,
                    };
                    let WireRequest {
                        id,
                        method,
                        path,
                        body,
                    } = request;
                    let (path, query) = match parse_target(&path) {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            send_error(&reader_writer, id, 400, "bad_request", &error);
                            continue;
                        }
                    };
                    let body = match body {
                        Some(body) if body.len() <= MAX_REQUEST_BODY => body,
                        Some(_) => {
                            send_error(
                                &reader_writer,
                                id,
                                413,
                                "request_too_large",
                                "request body is too large",
                            );
                            continue;
                        }
                        None => Vec::new(),
                    };
                    let mut map = match reader_pending.lock() {
                        Ok(map) => map,
                        Err(_) => break,
                    };
                    if map.contains_key(&id) {
                        drop(map);
                        send_error(
                            &reader_writer,
                            id,
                            400,
                            "bad_request",
                            "request id is already in flight",
                        );
                        continue;
                    }
                    if map.len() >= STDIO_PENDING_CALLS {
                        drop(map);
                        let wire = wire_response(id, busy_response());
                        if let Ok(frame) = encode_response(&wire) {
                            let _ = reader_writer.try_send(frame);
                        }
                        continue;
                    }
                    let cancel = Arc::new(AtomicBool::new(false));
                    map.insert(id, cancel.clone());
                    drop(map);

                    let (reply_tx, reply_rx) = mpsc::sync_channel::<Response>(1);
                    let call = ApiCall {
                        request: Request {
                            method,
                            path,
                            query,
                            body,
                        },
                        reply: reply_tx,
                        cancel: cancel.clone(),
                    };
                    if transport::try_admit(&reader_tx, call).is_err() {
                        if let Ok(mut map) = reader_pending.lock() {
                            map.remove(&id);
                        }
                        let wire = wire_response(id, busy_response());
                        if let Ok(frame) = encode_response(&wire) {
                            let _ = reader_writer.try_send(frame);
                        }
                        continue;
                    }
                    if !wake(hwnd_bits) {
                        cancel.store(true, Ordering::Relaxed);
                        if let Ok(mut map) = reader_pending.lock() {
                            map.remove(&id);
                        }
                        send_error(
                            &reader_writer,
                            id,
                            500,
                            "viewer_wake_failed",
                            "could not wake the viewer message loop",
                        );
                        continue;
                    }
                    let waiter_pending = reader_pending.clone();
                    let waiter_writer = reader_writer.clone();
                    let waiter_cancel = cancel.clone();
                    let waiter_stop = reader_stop.clone();
                    let waiter_encode_lock = encode_lock.clone();
                    let spawned = thread::Builder::new()
                        .name(format!("stonemesh-api-stdio-reply-{id}"))
                        .spawn(move || {
                            let response = match reply_rx.recv_timeout(RESPONSE_TIMEOUT) {
                                Ok(response) => response,
                                Err(mpsc::RecvTimeoutError::Timeout) => {
                                    waiter_cancel.store(true, Ordering::Relaxed);
                                    Response::error(
                                        504,
                                        "viewer_timeout",
                                        "viewer did not answer the request",
                                    )
                                }
                                Err(mpsc::RecvTimeoutError::Disconnected) => Response::error(
                                    500,
                                    "viewer_stopped",
                                    "viewer stopped before answering the request",
                                ),
                            };
                            deliver_response(
                                id,
                                response,
                                &waiter_writer,
                                &waiter_stop,
                                &waiter_pending,
                                &waiter_encode_lock,
                            );
                        });
                    if spawned.is_err() {
                        cancel.store(true, Ordering::Relaxed);
                        if let Ok(mut map) = reader_pending.lock() {
                            map.remove(&id);
                        }
                        send_error(
                            &reader_writer,
                            id,
                            500,
                            "viewer_stopped",
                            "could not start stdio response worker",
                        );
                    }
                }
            })
            .map_err(|error| format!("Could not start stdio reader: {error}"))?;

        Ok(Self {
            rx,
            stop,
            pending,
            writer,
        })
    }

    pub fn try_recv(&self) -> Result<ApiCall, mpsc::TryRecvError> {
        self.rx.try_recv()
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for StdioServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        cancel_all(&self.pending);
        let _ = &self.writer;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::stdio_protocol::{decode_response_frame, WireResponse};

    fn json_response() -> Response {
        Response {
            status: 200,
            content_type: "application/json; charset=utf-8".into(),
            headers: Vec::new(),
            body: b"{\"ok\":true}".to_vec(),
        }
    }

    #[test]
    fn parses_target_query_and_encoding() {
        let (path, query) = parse_target("/v1/models?dir=C%3A%5Cmodels").unwrap();
        assert_eq!(path, "/v1/models");
        assert_eq!(query, vec![("dir".into(), "C:\\models".into())]);
        assert!(parse_target("v1/info").is_err());
        assert!(parse_target("/v1/%zz").is_err());
    }

    #[test]
    fn deliver_retains_pending_while_output_is_blocked_and_stops_cleanly() {
        let (tx, _rx) = mpsc::sync_channel::<Vec<u8>>(0);
        let stop = Arc::new(AtomicBool::new(false));
        let pending = Arc::new(Mutex::new(HashMap::from([(
            7u64,
            Arc::new(AtomicBool::new(false)),
        )])));
        let encode_lock = Arc::new(Mutex::new(()));
        let done = Arc::new(AtomicBool::new(false));
        let thread_pending = pending.clone();
        let thread_stop = stop.clone();
        let thread_lock = encode_lock.clone();
        let thread_done = done.clone();
        let handle = thread::spawn(move || {
            deliver_response(
                7,
                json_response(),
                &tx,
                &thread_stop,
                &thread_pending,
                &thread_lock,
            );
            thread_done.store(true, Ordering::Relaxed);
        });
        for _ in 0..20 {
            if pending.lock().unwrap().len() == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        thread::sleep(Duration::from_millis(30));
        assert!(pending.lock().unwrap().contains_key(&7));
        pending
            .lock()
            .unwrap()
            .get(&7)
            .unwrap()
            .store(true, Ordering::Relaxed);
        assert!(pending.lock().unwrap().contains_key(&7));
        assert!(!done.load(Ordering::Relaxed));
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
        assert!(pending.lock().unwrap().is_empty());
        assert!(done.load(Ordering::Relaxed));
    }

    #[test]
    fn deliver_encodes_binary_and_clears_pending_after_enqueue() {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(0);
        let stop = AtomicBool::new(false);
        let pending = Mutex::new(HashMap::from([(
            9u64,
            Arc::new(AtomicBool::new(false)),
        )]));
        let encode_lock = Mutex::new(());
        let png = b"\x89PNG\r\n\x1a\n\xff".to_vec();
        let receiver = thread::spawn(move || rx.recv().unwrap());
        deliver_response(
            9,
            Response {
                status: 200,
                content_type: "image/png".into(),
                headers: Vec::new(),
                body: png.clone(),
            },
            &tx,
            &stop,
            &pending,
            &encode_lock,
        );
        let frame = receiver.join().unwrap();
        let decoded: WireResponse =
            decode_response_frame(&frame[..frame.len() - 1]).unwrap();
        assert_eq!(decoded.id, 9);
        assert_eq!(decoded.status, 200);
        assert_eq!(decoded.body, png);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn deliver_sends_correlated_500_when_response_encoding_fails() {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(0);
        let stop = AtomicBool::new(false);
        let pending = Mutex::new(HashMap::from([(
            11u64,
            Arc::new(AtomicBool::new(false)),
        )]));
        let encode_lock = Mutex::new(());
        let receiver = thread::spawn(move || rx.recv().unwrap());
        deliver_response(
            11,
            Response {
                status: 200,
                content_type: "bad\r\ncontent-type".into(),
                headers: Vec::new(),
                body: b"payload".to_vec(),
            },
            &tx,
            &stop,
            &pending,
            &encode_lock,
        );
        let frame = receiver.join().unwrap();
        let decoded = decode_response_frame(&frame[..frame.len() - 1]).unwrap();
        assert_eq!(decoded.id, 11);
        assert_eq!(decoded.status, 500);
        assert!(String::from_utf8_lossy(&decoded.body).contains("response_encode_failed"));
        assert!(pending.lock().unwrap().is_empty());
    }
}
