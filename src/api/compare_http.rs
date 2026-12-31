#![allow(dead_code)]
// Pure request/response contract for GET /v1/capabilities and POST /v1/compare.
// This module has no Windows/D3D dependency so its schema and validation can
// be exercised by a standalone Rust harness without building the viewer.
use crate::{
    compare::{
        AlphaComparison, BlendDiagnostics, ColorComparison, CompareLimits, CompareOptions,
        CompareStatus, DepthComparison, MaskDiff, PixelRect, TileReason, TileReport,
        ViewComparison, HARD_MAX_TILES,
    },
    graphics::Camera,
    json::{self, Json},
};
use std::io::Read;

pub const COMPARE_FORMAT_VERSION: u64 = 1;
pub const COMPARE_RENDER_VERSION: u64 = 1;
pub const API_VERSION: u64 = 1;
pub const SUPPORTED_PASSES: [&str; 4] = ["coverage", "depth", "base_color", "alpha"];
pub const UNSUPPORTED_PASSES: [&str; 3] = ["normals", "ids", "uv"];
pub const DEFAULT_COMPARE_SIZE: u32 = 512;
pub const MIN_COMPARE_SIZE: u32 = 16;
pub const MAX_COMPARE_SIZE: u32 = 1024;
pub const MAX_VIEWPORT_PIXELS: usize = (MAX_COMPARE_SIZE as usize) * (MAX_COMPARE_SIZE as usize);
pub const MAX_COMPARE_VIEWS: usize = 4;
pub const DEFAULT_TILE_SIZE: u32 = 32;
pub const MAX_TILE_SIZE: u32 = 1024;
pub const MAX_WORST_TILES: usize = 16;
pub const MAX_MODEL_BYTES: u64 = 256 << 20;
pub const DEFAULT_TIME_BUDGET_MS: u64 = 20_000;
pub const MIN_TIME_BUDGET_MS: u64 = 100;
pub const MAX_TIME_BUDGET_MS: u64 = 60_000;
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;
pub const MAX_PATH_UTF16_UNITS: usize = 32_767;
pub const HASH_CHUNK_BYTES: usize = 64 << 10;
pub const FNV64_OFFSET: u64 = 0xcbf29ce484222325;
pub const FNV64_PRIME: u64 = 0x100000001b3;

pub fn fnv1a64_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV64_PRIME);
    }
    hash
}

pub fn content_hash_string(hash: u64) -> String {
    format!("fnv1a64:{hash:016x}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HashReadError {
    Cancelled,
    Io(String),
    TooLarge { limit: u64 },
}

pub fn hash_reader_chunked<R: Read>(
    reader: &mut R,
    max_bytes: u64,
    mut cancelled: impl FnMut() -> bool,
) -> Result<(u64, u64), HashReadError> {
    let mut hash = FNV64_OFFSET;
    let mut total = 0u64;
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        if cancelled() || crate::model::checkpoint().is_err() {
            return Err(HashReadError::Cancelled);
        }
        let read = reader
            .read(&mut buf)
            .map_err(|error| HashReadError::Io(error.to_string()))?;
        if read == 0 {
            break;
        }
        total = total
            .checked_add(read as u64)
            .ok_or(HashReadError::TooLarge { limit: max_bytes })?;
        if total > max_bytes {
            return Err(HashReadError::TooLarge { limit: max_bytes });
        }
        hash = fnv1a64_update(hash, &buf[..read]);
    }
    if cancelled() || crate::model::checkpoint().is_err() {
        return Err(HashReadError::Cancelled);
    }
    Ok((total, hash))
}

pub fn identity_matches(expected: &InputIdentity, size_bytes: u64, content_hash: &str) -> bool {
    expected.size_bytes == size_bytes && expected.content_hash.as_deref() == Some(content_hash)
}

pub fn parse_json_body(body: &[u8]) -> Result<Json, RequestError> {
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(Json::Obj(vec![]));
    }
    let text = std::str::from_utf8(body)
        .map_err(|_| RequestError::new(400, "invalid_json", "request body is not UTF-8"))?;
    json::parse(text).map_err(|error| RequestError::new(400, "invalid_json", error))
}

pub fn validate_local_path(raw: &str, key: &str) -> Result<(), RequestError> {
    if raw.is_empty() {
        return Err(bad(format!("{key} must be a non-empty path")));
    }
    if raw.contains('\0') {
        return Err(RequestError::new(
            400,
            "invalid_path",
            format!("{key} contains a NUL character"),
        ));
    }
    if raw.chars().any(|ch| (ch as u32) < 0x20) {
        return Err(RequestError::new(
            400,
            "invalid_path",
            format!("{key} contains a control character"),
        ));
    }
    if raw.encode_utf16().count() > MAX_PATH_UTF16_UNITS {
        return Err(RequestError::new(
            400,
            "invalid_path",
            format!("{key} exceeds {MAX_PATH_UTF16_UNITS} UTF-16 code units"),
        ));
    }
    let bytes = raw.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !drive_absolute {
        return Err(RequestError::new(
            400,
            "invalid_path",
            format!(
                "{key} must be an absolute local drive path (drive letter followed by a separator); UNC, device, network, and relative paths are not accepted"
            ),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompareView {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

impl CompareView {
    pub fn default_view() -> Self {
        let camera = Camera::default();
        Self {
            yaw_deg: camera.yaw.to_degrees(),
            pitch_deg: camera.pitch.to_degrees(),
            zoom: camera.zoom,
            pan_x: camera.x,
            pan_y: camera.y,
        }
    }

    pub fn to_camera(self) -> Camera {
        Camera {
            yaw: self.yaw_deg.to_radians(),
            pitch: self.pitch_deg.to_radians(),
            zoom: self.zoom,
            x: self.pan_x,
            y: self.pan_y,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompareRequest {
    pub reference: String,
    pub candidate: String,
    pub framing: String,
    pub views: Vec<CompareView>,
    pub passes: Vec<String>,
    pub size: u32,
    pub return_images: bool,
    pub tile_size: u32,
    pub depth_tolerance: f32,
    pub color_tolerance: u8,
    pub time_budget_ms: u64,
}

impl CompareRequest {
    pub fn compare_options(&self) -> CompareOptions {
        CompareOptions {
            tile_size: self.tile_size,
            depth_tolerance: self.depth_tolerance,
            color_tolerance: self.color_tolerance,
        }
    }

    pub fn compare_limits(&self) -> CompareLimits {
        CompareLimits {
            max_viewport_side: MAX_COMPARE_SIZE,
            max_viewport_pixels: MAX_VIEWPORT_PIXELS,
            max_tiles: HARD_MAX_TILES,
            max_worst_tiles: MAX_WORST_TILES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl RequestError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(400, "bad_request", message)
    }

    pub fn limit(message: impl Into<String>) -> Self {
        Self::new(422, "limit_exceeded", message)
    }

    pub fn body(&self) -> CompareErrorBody {
        CompareErrorBody::new(self.code, self.message.clone())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareErrorBody {
    pub code: &'static str,
    pub message: String,
    pub reason: Option<String>,
    pub view_index: Option<usize>,
    pub qa_status: Option<&'static str>,
}

impl CompareErrorBody {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            reason: None,
            view_index: None,
            qa_status: None,
        }
    }

    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    pub fn with_view(mut self, index: usize) -> Self {
        self.view_index = Some(index);
        self
    }

    pub fn with_qa(mut self, qa_status: &'static str) -> Self {
        self.qa_status = Some(qa_status);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputIdentity {
    pub path: String,
    pub format: String,
    pub size_bytes: u64,
    pub content_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FrameSummary {
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub center: [f32; 3],
    pub span: f32,
    pub fit: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewResult {
    pub index: usize,
    pub status: CompareStatus,
    pub camera: CompareView,
    pub viewport: (u32, u32),
    pub elapsed_ms: f64,
    pub frame: Option<FrameSummary>,
    pub comparison: Option<ViewComparison>,
    pub error: Option<CompareErrorBody>,
}

fn bad(message: impl Into<String>) -> RequestError {
    RequestError::bad(message)
}

fn check_known_fields(value: &Json, allowed: &[&str], context: &str) -> Result<(), RequestError> {
    let Json::Obj(fields) = value else {
        return Err(bad(format!("{context} must be a JSON object")));
    };
    for (name, _) in fields {
        if !allowed.contains(&name.as_str()) {
            return Err(RequestError::new(
                400,
                "unsupported_field",
                format!("unsupported {context} field: {name}"),
            ));
        }
    }
    Ok(())
}

fn required_path(value: &Json, key: &str) -> Result<String, RequestError> {
    match value.get(key) {
        None | Some(Json::Null) => Err(bad(format!("{key} is required"))),
        Some(Json::Str(text)) => Ok(text.clone()),
        Some(_) => Err(bad(format!("{key} must be a string path"))),
    }
}

fn optional_number(value: &Json, key: &str, context: &str) -> Result<Option<f32>, RequestError> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(number)) => {
            if !number.is_finite() || *number < f32::MIN as f64 || *number > f32::MAX as f64 {
                return Err(bad(format!("{context}.{key} must be a finite number")));
            }
            Ok(Some(*number as f32))
        }
        Some(_) => Err(bad(format!("{context}.{key} must be a number"))),
    }
}

fn optional_integer(value: &Json, key: &str) -> Result<Option<i64>, RequestError> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(_)) => value
            .get(key)
            .and_then(Json::as_i64)
            .map(Some)
            .ok_or_else(|| bad(format!("{key} must be an integer"))),
        Some(_) => Err(bad(format!("{key} must be an integer"))),
    }
}

fn normalize_deg(mut value: f32) -> f32 {
    value %= 360.;
    if value > 180. {
        value -= 360.;
    } else if value <= -180. {
        value += 360.;
    }
    value
}

fn parse_view(value: &Json, index: usize) -> Result<CompareView, RequestError> {
    let context = format!("views[{index}]");
    check_known_fields(
        value,
        &["yaw_deg", "pitch_deg", "zoom", "pan_x", "pan_y"],
        &context,
    )?;
    let defaults = CompareView::default_view();
    let yaw_deg =
        normalize_deg(optional_number(value, "yaw_deg", &context)?.unwrap_or(defaults.yaw_deg));
    let pitch_deg = optional_number(value, "pitch_deg", &context)?.unwrap_or(defaults.pitch_deg);
    if !(-89.9..=89.9).contains(&pitch_deg) {
        return Err(bad(format!(
            "{context}.pitch_deg must be between -89.9 and 89.9"
        )));
    }
    let zoom = optional_number(value, "zoom", &context)?.unwrap_or(defaults.zoom);
    if !(0.03..=80.0).contains(&zoom) {
        return Err(bad(format!("{context}.zoom must be between 0.03 and 80")));
    }
    let pan_x = optional_number(value, "pan_x", &context)?.unwrap_or(defaults.pan_x);
    let pan_y = optional_number(value, "pan_y", &context)?.unwrap_or(defaults.pan_y);
    if !(-10.0..=10.0).contains(&pan_x) || !(-10.0..=10.0).contains(&pan_y) {
        return Err(bad(format!(
            "{context}.pan_x and pan_y must be between -10 and 10"
        )));
    }
    Ok(CompareView {
        yaw_deg,
        pitch_deg,
        zoom,
        pan_x,
        pan_y,
    })
}

fn parse_views(value: &Json) -> Result<Vec<CompareView>, RequestError> {
    match value.get("views") {
        None | Some(Json::Null) => Ok(vec![CompareView::default_view()]),
        Some(Json::Arr(items)) => {
            if items.is_empty() {
                return Err(bad("views must contain at least one camera view"));
            }
            if items.len() > MAX_COMPARE_VIEWS {
                return Err(RequestError::limit(format!(
                    "views is limited to {MAX_COMPARE_VIEWS} items per compare call"
                )));
            }
            items
                .iter()
                .enumerate()
                .map(|(index, item)| parse_view(item, index))
                .collect()
        }
        Some(_) => Err(bad("views must be an array of camera objects")),
    }
}

fn parse_passes(value: &Json) -> Result<Vec<String>, RequestError> {
    match value.get("passes") {
        None | Some(Json::Null) => Ok(SUPPORTED_PASSES
            .iter()
            .map(|name| (*name).to_owned())
            .collect()),
        Some(Json::Arr(items)) => {
            if items.is_empty() {
                return Err(bad("passes must be a non-empty array"));
            }
            let mut passes: Vec<String> = Vec::new();
            for item in items {
                let Some(raw) = item.as_str() else {
                    return Err(bad("passes entries must be strings"));
                };
                let name = raw.trim().to_ascii_lowercase();
                if !SUPPORTED_PASSES.contains(&name.as_str()) {
                    return Err(RequestError::new(
                        400,
                        "unsupported_pass",
                        format!(
                            "unsupported pass: {raw} (supported: {})",
                            SUPPORTED_PASSES.join(", ")
                        ),
                    ));
                }
                if !passes.iter().any(|existing| existing == &name) {
                    passes.push(name);
                }
            }
            Ok(passes)
        }
        Some(_) => Err(bad("passes must be an array of strings")),
    }
}

fn parse_size(value: &Json) -> Result<u32, RequestError> {
    let Some(size) = optional_integer(value, "size")? else {
        return Ok(DEFAULT_COMPARE_SIZE);
    };
    if !(MIN_COMPARE_SIZE as i64..=MAX_COMPARE_SIZE as i64).contains(&size) {
        return Err(RequestError::limit(format!(
            "size must be between {MIN_COMPARE_SIZE} and {MAX_COMPARE_SIZE}"
        )));
    }
    Ok(size as u32)
}

fn parse_tile_size(value: &Json, size: u32) -> Result<u32, RequestError> {
    let Some(tile_size) = optional_integer(value, "tile_size")? else {
        return Ok(DEFAULT_TILE_SIZE);
    };
    if tile_size < 1 {
        return Err(bad("tile_size must be a positive integer"));
    }
    if tile_size > MAX_TILE_SIZE as i64 {
        return Err(RequestError::limit(format!(
            "tile_size must be between 1 and {MAX_TILE_SIZE}"
        )));
    }
    let tile_size = tile_size as u32;
    let columns = size.div_ceil(tile_size) as usize;
    let rows = columns;
    let tiles = columns
        .checked_mul(rows)
        .ok_or_else(|| RequestError::limit("tile count overflow"))?;
    if tiles > HARD_MAX_TILES {
        return Err(RequestError::limit(format!(
            "tile count {tiles} exceeds max tiles {HARD_MAX_TILES}"
        )));
    }
    Ok(tile_size)
}

fn parse_depth_tolerance(value: &Json) -> Result<f32, RequestError> {
    match value.get("depth_tolerance") {
        None | Some(Json::Null) => Ok(0.0),
        Some(Json::Num(number)) => {
            if !number.is_finite() || *number < 0.0 || *number > 1_000_000.0 {
                return Err(bad(
                    "depth_tolerance must be a finite number greater than or equal to 0",
                ));
            }
            Ok(*number as f32)
        }
        Some(_) => Err(bad("depth_tolerance must be a number")),
    }
}

fn parse_color_tolerance(value: &Json) -> Result<u8, RequestError> {
    let Some(tolerance) = optional_integer(value, "color_tolerance")? else {
        return Ok(0);
    };
    if !(0..=255).contains(&tolerance) {
        return Err(bad("color_tolerance must be an integer from 0 to 255"));
    }
    Ok(tolerance as u8)
}

fn parse_time_budget(value: &Json) -> Result<u64, RequestError> {
    let Some(budget) = optional_integer(value, "time_budget_ms")? else {
        return Ok(DEFAULT_TIME_BUDGET_MS);
    };
    if budget < MIN_TIME_BUDGET_MS as i64 {
        return Err(bad(format!(
            "time_budget_ms must be at least {MIN_TIME_BUDGET_MS}"
        )));
    }
    if budget > MAX_TIME_BUDGET_MS as i64 {
        return Err(RequestError::limit(format!(
            "time_budget_ms is limited to {MAX_TIME_BUDGET_MS}"
        )));
    }
    Ok(budget as u64)
}

pub fn parse_compare_request(value: &Json) -> Result<CompareRequest, RequestError> {
    check_known_fields(
        value,
        &[
            "reference",
            "candidate",
            "framing",
            "views",
            "passes",
            "size",
            "return_images",
            "tile_size",
            "depth_tolerance",
            "color_tolerance",
            "time_budget_ms",
        ],
        "request",
    )?;
    let reference = required_path(value, "reference")?;
    let candidate = required_path(value, "candidate")?;
    validate_local_path(&reference, "reference")?;
    validate_local_path(&candidate, "candidate")?;
    let framing = match value.get("framing") {
        None | Some(Json::Null) => "reference".to_owned(),
        Some(Json::Str(raw)) => {
            let normalized = raw.trim().to_ascii_lowercase();
            if normalized != "reference" {
                return Err(RequestError::new(
                    400,
                    "unsupported_framing",
                    format!("unsupported framing: {raw} (only reference is supported)"),
                ));
            }
            "reference".to_owned()
        }
        Some(_) => return Err(bad("framing must be a string")),
    };
    let views = parse_views(value)?;
    let passes = parse_passes(value)?;
    let size = parse_size(value)?;
    let return_images = match value.get("return_images") {
        None | Some(Json::Null) => false,
        Some(Json::Bool(false)) => false,
        Some(Json::Bool(true)) => {
            return Err(RequestError::new(
                400,
                "unsupported_request",
                "return_images=true is not supported; compare returns metrics only",
            ))
        }
        Some(_) => return Err(bad("return_images must be true or false")),
    };
    let tile_size = parse_tile_size(value, size)?;
    let depth_tolerance = parse_depth_tolerance(value)?;
    let color_tolerance = parse_color_tolerance(value)?;
    let time_budget_ms = parse_time_budget(value)?;
    Ok(CompareRequest {
        reference,
        candidate,
        framing,
        views,
        passes,
        size,
        return_images,
        tile_size,
        depth_tolerance,
        color_tolerance,
        time_budget_ms,
    })
}

pub fn headless_required_error() -> CompareErrorBody {
    CompareErrorBody::new(
        "headless_required",
        "POST /v1/compare requires the viewer to be started with --headless; visible --api mode rejects compare to keep the UI responsive",
    )
    .with_reason("headless_required")
}

pub fn render_failed_error(message: impl Into<String>) -> CompareErrorBody {
    CompareErrorBody::new("render_failed", message)
        .with_reason("render_failed")
        .with_qa("QA_INCOMPLETE")
}

pub fn input_changed_error(
    message: impl Into<String>,
    view_index: Option<usize>,
) -> CompareErrorBody {
    let body = CompareErrorBody::new("input_changed", message).with_reason("input_changed");
    match view_index {
        Some(index) => body.with_view(index),
        None => body,
    }
}

pub fn capabilities_json(version: &str, compare_available: bool) -> Json {
    let strings = |items: &[&str]| {
        Json::Arr(
            items
                .iter()
                .map(|item| Json::Str((*item).to_owned()))
                .collect(),
        )
    };
    Json::Obj(vec![
        ("app".into(), Json::Str("StoneMesh Viewer".into())),
        ("version".into(), Json::Str(version.to_owned())),
        ("api_version".into(), Json::Num(API_VERSION as f64)),
        (
            "format_version".into(),
            Json::Num(COMPARE_FORMAT_VERSION as f64),
        ),
        (
            "render_version".into(),
            Json::Num(COMPARE_RENDER_VERSION as f64),
        ),
        ("coordinate_origin".into(), Json::Str("top_left".into())),
        ("framing".into(), strings(&["reference"])),
        ("passes".into(), strings(&SUPPORTED_PASSES)),
        ("supported_passes".into(), strings(&SUPPORTED_PASSES)),
        ("unsupported_passes".into(), strings(&UNSUPPORTED_PASSES)),
        ("compare_available".into(), Json::Bool(compare_available)),
        (
            "compare_required_mode".into(),
            Json::Str("--headless".into()),
        ),
        (
            "compare".into(),
            Json::Obj(vec![
                ("endpoint".into(), Json::Str("/v1/compare".into())),
                ("available".into(), Json::Bool(compare_available)),
                ("available_in_visible_mode".into(), Json::Bool(false)),
                ("required_mode".into(), Json::Str("--headless".into())),
                ("unavailable_code".into(), Json::Str("headless_required".into())),
                (
                    "unavailable_http_status".into(),
                    Json::Num(409.),
                ),
                ("one_active_compare".into(), Json::Bool(true)),
            ]),
        ),
        (
            "features".into(),
            Json::Obj(vec![
                ("return_images_default".into(), Json::Bool(false)),
                ("return_images_supported".into(), Json::Bool(false)),
                ("images_returned".into(), Json::Bool(false)),
                ("file_writes".into(), Json::Bool(false)),
                ("camera_mutation".into(), Json::Bool(false)),
                ("window_mutation".into(), Json::Bool(false)),
                ("one_scene_at_a_time".into(), Json::Bool(true)),
                ("source_anchored".into(), Json::Bool(true)),
                ("alpha_blend".into(), Json::Str("diagnostic_only".into())),
                ("compare_available".into(), Json::Bool(compare_available)),
                ("compare_requires_headless".into(), Json::Bool(true)),
            ]),
        ),
        (
            "tolerances".into(),
            Json::Obj(vec![
                ("depth_tolerance_default".into(), number(0.0)),
                ("color_tolerance_default".into(), number(0.0)),
                (
                    "note".into(),
                    Json::Str(
                        "Tolerances only classify pixel mismatch counts and tile reasons; they are not acceptance thresholds."
                            .into(),
                    ),
                ),
            ]),
        ),
        (
            "limits".into(),
            Json::Obj(vec![
                ("size_min".into(), Json::Num(MIN_COMPARE_SIZE as f64)),
                ("size_max".into(), Json::Num(MAX_COMPARE_SIZE as f64)),
                (
                    "size_default".into(),
                    Json::Num(DEFAULT_COMPARE_SIZE as f64),
                ),
                (
                    "viewport_max_pixels".into(),
                    Json::Num(MAX_VIEWPORT_PIXELS as f64),
                ),
                ("views_min".into(), Json::Num(1.)),
                ("views_max".into(), Json::Num(MAX_COMPARE_VIEWS as f64)),
                ("views_default".into(), Json::Num(1.)),
                (
                    "passes_max".into(),
                    Json::Num(SUPPORTED_PASSES.len() as f64),
                ),
                ("tile_size_min".into(), Json::Num(1.)),
                ("tile_size_max".into(), Json::Num(MAX_TILE_SIZE as f64)),
                (
                    "tile_size_default".into(),
                    Json::Num(DEFAULT_TILE_SIZE as f64),
                ),
                ("max_tiles".into(), Json::Num(HARD_MAX_TILES as f64)),
                ("worst_tiles_max".into(), Json::Num(MAX_WORST_TILES as f64)),
                ("depth_tolerance_default".into(), Json::Num(0.)),
                ("color_tolerance_default".into(), Json::Num(0.)),
                ("color_tolerance_max".into(), Json::Num(255.)),
                ("model_max_bytes".into(), Json::Num(MAX_MODEL_BYTES as f64)),
                (
                    "time_budget_ms_min".into(),
                    Json::Num(MIN_TIME_BUDGET_MS as f64),
                ),
                (
                    "time_budget_ms_default".into(),
                    Json::Num(DEFAULT_TIME_BUDGET_MS as f64),
                ),
                (
                    "time_budget_ms_max".into(),
                    Json::Num(MAX_TIME_BUDGET_MS as f64),
                ),
                ("max_body_bytes".into(), Json::Num((1 << 20) as f64)),
                (
                    "response_max_bytes".into(),
                    Json::Num(MAX_RESPONSE_BYTES as f64),
                ),
                (
                    "path_max_utf16_units".into(),
                    Json::Num(MAX_PATH_UTF16_UNITS as f64),
                ),
                (
                    "hash_chunk_bytes".into(),
                    Json::Num(HASH_CHUNK_BYTES as f64),
                ),
            ]),
        ),
        (
            "endpoints".into(),
            Json::Obj(vec![
                ("capabilities".into(), Json::Str("/v1/capabilities".into())),
                ("compare".into(), Json::Str("/v1/compare".into())),
            ]),
        ),
    ])
}

fn number(value: f64) -> Json {
    if value.is_finite() {
        Json::Num(value)
    } else {
        Json::Null
    }
}

fn rounded(value: f64) -> Json {
    number((value * 1000.0).round() / 1000.0)
}

fn vec3(value: [f32; 3]) -> Json {
    Json::Arr(value.iter().map(|v| number(*v as f64)).collect())
}

fn camera_json(view: &CompareView) -> Json {
    Json::Obj(vec![
        ("yaw_deg".into(), number(view.yaw_deg as f64)),
        ("pitch_deg".into(), number(view.pitch_deg as f64)),
        ("zoom".into(), number(view.zoom as f64)),
        ("pan_x".into(), number(view.pan_x as f64)),
        ("pan_y".into(), number(view.pan_y as f64)),
    ])
}

fn viewport_json(viewport: (u32, u32)) -> Json {
    Json::Obj(vec![
        ("width".into(), Json::Num(viewport.0 as f64)),
        ("height".into(), Json::Num(viewport.1 as f64)),
        ("units".into(), Json::Str("pixels".into())),
    ])
}

fn input_json(input: &InputIdentity) -> Json {
    Json::Obj(vec![
        ("path".into(), Json::Str(input.path.clone())),
        ("format".into(), Json::Str(input.format.clone())),
        ("size_bytes".into(), Json::Num(input.size_bytes as f64)),
        (
            "content_hash".into(),
            input
                .content_hash
                .as_ref()
                .map(|hash| Json::Str(hash.clone()))
                .unwrap_or(Json::Null),
        ),
    ])
}

fn error_json(error: &CompareErrorBody) -> Json {
    Json::Obj(vec![
        ("code".into(), Json::Str(error.code.to_owned())),
        ("message".into(), Json::Str(error.message.clone())),
        (
            "reason".into(),
            error
                .reason
                .as_ref()
                .map(|reason| Json::Str(reason.clone()))
                .unwrap_or(Json::Null),
        ),
        (
            "view_index".into(),
            error
                .view_index
                .map(|index| Json::Num(index as f64))
                .unwrap_or(Json::Null),
        ),
        (
            "qa_status".into(),
            error
                .qa_status
                .map(|qa| Json::Str(qa.to_owned()))
                .unwrap_or(Json::Null),
        ),
    ])
}

fn mask_json(mask: &MaskDiff) -> Json {
    Json::Obj(vec![
        (
            "reference_pixels".into(),
            Json::Num(mask.reference_pixels as f64),
        ),
        (
            "candidate_pixels".into(),
            Json::Num(mask.candidate_pixels as f64),
        ),
        (
            "intersection_pixels".into(),
            Json::Num(mask.intersection_pixels as f64),
        ),
        ("union_pixels".into(), Json::Num(mask.union_pixels as f64)),
        ("iou".into(), mask.iou.map(number).unwrap_or(Json::Null)),
        (
            "missing_pixels".into(),
            Json::Num(mask.missing_pixels as f64),
        ),
        ("extra_pixels".into(), Json::Num(mask.extra_pixels as f64)),
        (
            "exterior_missing_pixels".into(),
            Json::Num(mask.exterior_missing_pixels as f64),
        ),
        (
            "interior_hole_pixels".into(),
            Json::Num(mask.interior_hole_pixels as f64),
        ),
        (
            "exterior_extra_pixels".into(),
            Json::Num(mask.exterior_extra_pixels as f64),
        ),
        (
            "interior_extra_pixels".into(),
            Json::Num(mask.interior_extra_pixels as f64),
        ),
        (
            "exterior_loss_components".into(),
            Json::Num(mask.exterior_loss_components as f64),
        ),
        (
            "interior_hole_components".into(),
            Json::Num(mask.interior_hole_components as f64),
        ),
    ])
}

fn depth_json(depth: &DepthComparison) -> Json {
    Json::Obj(vec![
        (
            "overlap_pixels".into(),
            Json::Num(depth.overlap_pixels as f64),
        ),
        (
            "mismatch_pixels".into(),
            Json::Num(depth.mismatch_pixels as f64),
        ),
        ("max_abs_error".into(), number(depth.max_abs_error as f64)),
        ("sum_abs_error".into(), number(depth.sum_abs_error)),
        ("mean_abs_error".into(), number(depth.mean_abs_error)),
        ("tolerance".into(), number(depth.tolerance as f64)),
    ])
}

fn color_json(color: &ColorComparison) -> Json {
    Json::Obj(vec![
        (
            "overlap_pixels".into(),
            Json::Num(color.overlap_pixels as f64),
        ),
        (
            "changed_pixels".into(),
            Json::Num(color.changed_pixels as f64),
        ),
        (
            "max_channel_diff".into(),
            Json::Num(color.max_channel_diff as f64),
        ),
        (
            "sum_channel_diff".into(),
            Json::Num(color.sum_channel_diff as f64),
        ),
        ("mean_channel_diff".into(), number(color.mean_channel_diff)),
        ("tolerance".into(), Json::Num(color.tolerance as f64)),
    ])
}

fn blend_json(blend: &BlendDiagnostics) -> Json {
    Json::Obj(vec![
        (
            "reference_has_blend".into(),
            Json::Bool(blend.reference_has_blend),
        ),
        (
            "candidate_has_blend".into(),
            Json::Bool(blend.candidate_has_blend),
        ),
        (
            "reference_blend_pixels".into(),
            Json::Num(blend.reference_blend_pixels as f64),
        ),
        (
            "candidate_blend_pixels".into(),
            Json::Num(blend.candidate_blend_pixels as f64),
        ),
        (
            "blend_diff_pixels".into(),
            Json::Num(blend.blend_diff_pixels as f64),
        ),
        ("diagnostic_only".into(), Json::Bool(blend.diagnostic_only)),
        ("blend_dependent".into(), Json::Bool(blend.blend_dependent)),
        (
            "visibility_verified".into(),
            Json::Bool(blend.visibility_verified),
        ),
    ])
}

fn alpha_json(alpha: &AlphaComparison) -> Json {
    Json::Obj(vec![
        ("visible".into(), mask_json(&alpha.visible)),
        ("blend".into(), blend_json(&alpha.blend)),
    ])
}

fn metrics_json(comparison: &ViewComparison, requested_passes: &[String]) -> Json {
    let mut metrics = Vec::new();
    for pass in requested_passes {
        match pass.as_str() {
            "coverage" => metrics.push(("coverage".into(), mask_json(&comparison.coverage))),
            "depth" => metrics.push(("depth".into(), depth_json(&comparison.depth))),
            "base_color" => metrics.push(("base_color".into(), color_json(&comparison.base_color))),
            "alpha" => metrics.push(("alpha".into(), alpha_json(&comparison.alpha))),
            _ => {}
        }
    }
    Json::Obj(metrics)
}

fn rect_json(rect: PixelRect) -> Json {
    Json::Obj(vec![
        ("x".into(), Json::Num(rect.x as f64)),
        ("y".into(), Json::Num(rect.y as f64)),
        ("width".into(), Json::Num(rect.width as f64)),
        ("height".into(), Json::Num(rect.height as f64)),
        ("units".into(), Json::Str("pixels".into())),
    ])
}

fn tile_reason_code(reason: TileReason) -> &'static str {
    reason.code()
}

fn tile_json(tile: &TileReport) -> Json {
    Json::Obj(vec![
        ("rect".into(), rect_json(tile.rect)),
        ("column".into(), Json::Num(tile.column as f64)),
        ("row".into(), Json::Num(tile.row as f64)),
        (
            "reference_covered_pixels".into(),
            Json::Num(tile.reference_covered_pixels as f64),
        ),
        (
            "candidate_covered_pixels".into(),
            Json::Num(tile.candidate_covered_pixels as f64),
        ),
        (
            "geometry_missing_exterior_pixels".into(),
            Json::Num(tile.geometry_missing_exterior_pixels as f64),
        ),
        (
            "geometry_missing_interior_pixels".into(),
            Json::Num(tile.geometry_missing_interior_pixels as f64),
        ),
        (
            "geometry_extra_exterior_pixels".into(),
            Json::Num(tile.geometry_extra_exterior_pixels as f64),
        ),
        (
            "geometry_extra_interior_pixels".into(),
            Json::Num(tile.geometry_extra_interior_pixels as f64),
        ),
        (
            "depth_overlap_pixels".into(),
            Json::Num(tile.depth_overlap_pixels as f64),
        ),
        (
            "depth_mismatch_pixels".into(),
            Json::Num(tile.depth_mismatch_pixels as f64),
        ),
        (
            "depth_max_abs_error".into(),
            number(tile.depth_max_abs_error as f64),
        ),
        (
            "depth_sum_abs_error".into(),
            number(tile.depth_sum_abs_error),
        ),
        (
            "depth_mean_abs_error".into(),
            number(tile.depth_mean_abs_error),
        ),
        (
            "color_overlap_pixels".into(),
            Json::Num(tile.color_overlap_pixels as f64),
        ),
        (
            "color_changed_pixels".into(),
            Json::Num(tile.color_changed_pixels as f64),
        ),
        (
            "color_max_channel_diff".into(),
            Json::Num(tile.color_max_channel_diff as f64),
        ),
        (
            "color_sum_channel_diff".into(),
            Json::Num(tile.color_sum_channel_diff as f64),
        ),
        (
            "color_mean_channel_diff".into(),
            number(tile.color_mean_channel_diff),
        ),
        (
            "alpha_visible_mismatch_pixels".into(),
            Json::Num(tile.alpha_visible_mismatch_pixels as f64),
        ),
        (
            "blend_present_pixels".into(),
            Json::Num(tile.blend_present_pixels as f64),
        ),
        (
            "blend_diff_pixels".into(),
            Json::Num(tile.blend_diff_pixels as f64),
        ),
        (
            "affected_pixels".into(),
            Json::Num(tile.affected_pixels as f64),
        ),
        (
            "reasons".into(),
            Json::Arr(
                tile.reasons
                    .iter()
                    .map(|reason| Json::Str(tile_reason_code(*reason).to_owned()))
                    .collect(),
            ),
        ),
    ])
}

fn frame_json(frame: &FrameSummary) -> Json {
    Json::Obj(vec![
        ("framing".into(), Json::Str("reference".into())),
        ("source_anchored".into(), Json::Bool(true)),
        ("bounds_min".into(), vec3(frame.bounds_min)),
        ("bounds_max".into(), vec3(frame.bounds_max)),
        ("center".into(), vec3(frame.center)),
        ("span".into(), number(frame.span as f64)),
        ("fit".into(), number(frame.fit as f64)),
    ])
}

fn view_json(result: &ViewResult, requested_passes: &[String]) -> Json {
    let comparison = result.comparison.as_ref();
    let mut fields = vec![
        ("index".into(), Json::Num(result.index as f64)),
        ("status".into(), Json::Str(result.status.code().to_owned())),
        ("ok".into(), Json::Bool(result.status.is_complete())),
        ("camera".into(), camera_json(&result.camera)),
        ("viewport".into(), viewport_json(result.viewport)),
        ("coordinate_origin".into(), Json::Str("top_left".into())),
        ("elapsed_ms".into(), rounded(result.elapsed_ms)),
        (
            "frame".into(),
            result.frame.as_ref().map(frame_json).unwrap_or(Json::Null),
        ),
        (
            "error".into(),
            result.error.as_ref().map(error_json).unwrap_or(Json::Null),
        ),
    ];
    if let Some(comparison) = comparison {
        fields.extend([
            ("tile_size".into(), Json::Num(comparison.tile_size as f64)),
            (
                "tile_columns".into(),
                Json::Num(comparison.tile_columns as f64),
            ),
            ("tile_rows".into(), Json::Num(comparison.tile_rows as f64)),
            ("tile_count".into(), Json::Num(comparison.tile_count as f64)),
            (
                "tiles_with_differences".into(),
                Json::Num(comparison.tiles_with_differences as f64),
            ),
            (
                "pass_bytes_per_scene".into(),
                Json::Num(comparison.pass_bytes_per_scene as f64),
            ),
            ("metrics".into(), metrics_json(comparison, requested_passes)),
            (
                "worst_tiles".into(),
                Json::Arr(comparison.worst_tiles.iter().map(tile_json).collect()),
            ),
        ]);
    } else {
        fields.extend([
            ("tile_size".into(), Json::Null),
            ("tile_columns".into(), Json::Null),
            ("tile_rows".into(), Json::Null),
            ("tile_count".into(), Json::Null),
            ("tiles_with_differences".into(), Json::Null),
            ("pass_bytes_per_scene".into(), Json::Null),
            ("metrics".into(), Json::Null),
            ("worst_tiles".into(), Json::Arr(Vec::new())),
        ]);
    }
    Json::Obj(fields)
}

pub fn response_json(
    version: &str,
    request: Option<&CompareRequest>,
    reference: Option<&InputIdentity>,
    candidate: Option<&InputIdentity>,
    status: CompareStatus,
    error: Option<&CompareErrorBody>,
    views: &[ViewResult],
    elapsed_ms: f64,
    timed_out: bool,
    time_budget_ms: Option<u64>,
) -> Json {
    let requested_passes: &[String] = request
        .map(|request| request.passes.as_slice())
        .unwrap_or(&[]);
    let qa_status = if matches!(status, CompareStatus::Incomplete | CompareStatus::Cancelled) {
        Json::Str("QA_INCOMPLETE".into())
    } else {
        Json::Null
    };
    Json::Obj(vec![
        (
            "schema_version".into(),
            Json::Num(COMPARE_FORMAT_VERSION as f64),
        ),
        (
            "format_version".into(),
            Json::Num(COMPARE_FORMAT_VERSION as f64),
        ),
        (
            "render_version".into(),
            Json::Num(COMPARE_RENDER_VERSION as f64),
        ),
        ("app".into(), Json::Str("StoneMesh Viewer".into())),
        ("version".into(), Json::Str(version.to_owned())),
        ("api_version".into(), Json::Num(API_VERSION as f64)),
        ("status".into(), Json::Str(status.code().to_owned())),
        ("ok".into(), Json::Bool(status.is_complete())),
        ("qa_status".into(), qa_status),
        ("timed_out".into(), Json::Bool(timed_out)),
        ("error".into(), error.map(error_json).unwrap_or(Json::Null)),
        (
            "reference".into(),
            reference.map(input_json).unwrap_or(Json::Null),
        ),
        (
            "candidate".into(),
            candidate.map(input_json).unwrap_or(Json::Null),
        ),
        (
            "framing".into(),
            Json::Str(
                request
                    .map(|request| request.framing.clone())
                    .unwrap_or_else(|| "reference".to_owned()),
            ),
        ),
        (
            "passes".into(),
            Json::Arr(
                requested_passes
                    .iter()
                    .map(|pass| Json::Str(pass.clone()))
                    .collect(),
            ),
        ),
        (
            "supported_passes".into(),
            Json::Arr(
                SUPPORTED_PASSES
                    .iter()
                    .map(|pass| Json::Str((*pass).to_owned()))
                    .collect(),
            ),
        ),
        (
            "size".into(),
            request
                .map(|request| Json::Num(request.size as f64))
                .unwrap_or(Json::Null),
        ),
        (
            "return_images".into(),
            Json::Bool(request.is_some_and(|request| request.return_images)),
        ),
        ("images".into(), Json::Arr(Vec::new())),
        ("written_files".into(), Json::Arr(Vec::new())),
        ("elapsed_ms".into(), rounded(elapsed_ms)),
        (
            "time_budget_ms".into(),
            time_budget_ms
                .map(|budget| Json::Num(budget as f64))
                .unwrap_or(Json::Null),
        ),
        (
            "tolerances".into(),
            Json::Obj(vec![
                (
                    "depth_tolerance".into(),
                    number(request.map_or(0.0, |request| request.depth_tolerance as f64)),
                ),
                (
                    "color_tolerance".into(),
                    Json::Num(request.map_or(0.0, |request| request.color_tolerance as f64)),
                ),
                (
                    "tile_size".into(),
                    Json::Num(request.map_or(DEFAULT_TILE_SIZE as f64, |request| {
                        request.tile_size as f64
                    })),
                ),
                (
                    "note".into(),
                    Json::Str(
                        "Tolerances only classify pixel mismatch counts and tile reasons; they are not acceptance verdicts."
                            .into(),
                    ),
                ),
            ]),
        ),
        (
            "views".into(),
            Json::Arr(
                views
                    .iter()
                    .map(|view| view_json(view, requested_passes))
                    .collect(),
            ),
        ),
    ])
}

pub fn http_status_for(
    status: CompareStatus,
    error: Option<&CompareErrorBody>,
    timed_out: bool,
) -> u16 {
    if status == CompareStatus::Complete {
        return 200;
    }
    if status == CompareStatus::Incomplete {
        return 422;
    }
    if status == CompareStatus::Cancelled {
        return if timed_out { 504 } else { 409 };
    }
    match error.map(|error| error.code) {
        Some("path_not_found") => 404,
        Some(
            "bad_request"
            | "unsupported_path"
            | "unsupported_pass"
            | "unsupported_framing"
            | "unsupported_field"
            | "unsupported_request"
            | "invalid_input"
            | "invalid_path"
            | "invalid_json",
        ) => 400,
        Some("limit_exceeded" | "model_error" | "render_failed") => 422,
        Some("headless_required" | "input_changed") => 409,
        Some("response_too_large" | "internal_error") => 500,
        _ => 500,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{compare_view, CompareError, IncompleteReason};
    use crate::graphics::ComparePasses;
    use crate::json;

    fn arr(value: &Json) -> &[Json] {
        match value {
            Json::Arr(items) => items,
            _ => panic!("expected JSON array"),
        }
    }

    fn sample_request() -> Json {
        json::parse(
            r#"{
                "reference":"D:\\models\\original.glb",
                "candidate":"D:\\models\\reduced.glb",
                "framing":"reference",
                "views":[{"yaw_deg":-144,"pitch_deg":23,"zoom":1.27}],
                "passes":["coverage","depth","base_color"],
                "size":512,
                "return_images":false
            }"#,
        )
        .unwrap()
    }

    fn empty_passes(width: u32, height: u32) -> ComparePasses {
        let pixels = (width * height) as usize;
        ComparePasses {
            viewport: (width, height),
            coverage: vec![0; pixels],
            depth: vec![crate::graphics::DEPTH_EMPTY; pixels],
            base_color: vec![0; pixels * 4],
            alpha_visible: vec![0; pixels],
            alpha_blend_coverage: vec![0; pixels],
            has_blend: false,
        }
    }

    fn filled_passes(width: u32, height: u32) -> ComparePasses {
        let mut passes = empty_passes(width, height);
        let pixels = (width * height) as usize;
        passes.coverage.fill(255);
        passes.depth.fill(0.5);
        passes.base_color.chunks_exact_mut(4).for_each(|px| {
            px.copy_from_slice(&[10, 20, 30, 255]);
        });
        passes.alpha_visible.fill(255);
        assert_eq!(passes.coverage.len(), pixels);
        passes
    }

    #[test]
    fn capabilities_advertises_contract_and_limits() {
        let value = capabilities_json("0.5.0", true);
        assert_eq!(
            value.get("compare_available").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            value
                .get("compare")
                .and_then(|v| v.get("available"))
                .and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            value
                .get("compare")
                .and_then(|v| v.get("required_mode"))
                .and_then(Json::as_str),
            Some("--headless")
        );
        let visible = capabilities_json("0.5.0", false);
        assert_eq!(
            visible.get("compare_available").and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(
            visible
                .get("compare")
                .and_then(|v| v.get("unavailable_code"))
                .and_then(Json::as_str),
            Some("headless_required")
        );
        assert_eq!(value.get("version").and_then(Json::as_str), Some("0.5.0"));
        assert_eq!(value.get("api_version").and_then(Json::as_f64), Some(1.0));
        assert_eq!(
            value.get("format_version").and_then(Json::as_f64),
            Some(1.0)
        );
        assert_eq!(
            value.get("render_version").and_then(Json::as_f64),
            Some(1.0)
        );
        let passes = value.get("passes").unwrap();
        for name in SUPPORTED_PASSES {
            assert!(arr(passes).iter().any(|v| v.as_str() == Some(name)));
        }
        assert!(arr(value.get("unsupported_passes").unwrap())
            .iter()
            .any(|v| v.as_str() == Some("normals")));
        let features = value.get("features").unwrap();
        assert_eq!(
            features
                .get("return_images_default")
                .and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(
            features
                .get("return_images_supported")
                .and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(
            features.get("file_writes").and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(
            features.get("camera_mutation").and_then(Json::as_bool),
            Some(false)
        );
        let limits = value.get("limits").unwrap();
        assert_eq!(
            limits.get("size_default").and_then(Json::as_f64),
            Some(512.0)
        );
        assert_eq!(limits.get("size_max").and_then(Json::as_f64), Some(1024.0));
        assert_eq!(limits.get("views_max").and_then(Json::as_f64), Some(4.0));
        assert_eq!(
            limits.get("time_budget_ms_max").and_then(Json::as_f64),
            Some(60_000.0)
        );
        assert_eq!(
            limits.get("response_max_bytes").and_then(Json::as_f64),
            Some(MAX_RESPONSE_BYTES as f64)
        );
    }

    #[test]
    fn parses_reference_request_and_defaults() {
        let request = parse_compare_request(&sample_request()).unwrap();
        assert_eq!(request.reference, r"D:\models\original.glb");
        assert_eq!(request.candidate, r"D:\models\reduced.glb");
        assert_eq!(request.framing, "reference");
        assert_eq!(request.views.len(), 1);
        assert!((request.views[0].yaw_deg - (-144.0)).abs() < 0.001);
        assert!((request.views[0].pitch_deg - 23.0).abs() < 0.001);
        assert!((request.views[0].zoom - 1.27).abs() < 0.001);
        assert_eq!(request.passes, ["coverage", "depth", "base_color"]);
        assert_eq!(request.size, 512);
        assert!(!request.return_images);
        assert_eq!(request.tile_size, DEFAULT_TILE_SIZE);
        assert_eq!(request.depth_tolerance, 0.0);
        assert_eq!(request.color_tolerance, 0);
        assert_eq!(request.time_budget_ms, DEFAULT_TIME_BUDGET_MS);
        assert_eq!(request.compare_limits().max_viewport_side, MAX_COMPARE_SIZE);
        assert_eq!(request.compare_limits().max_worst_tiles, MAX_WORST_TILES);

        let defaults = parse_compare_request(
            &json::parse(r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb"}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(defaults.reference, r"C:\a.glb");
        assert_eq!(defaults.views.len(), 1);
        assert_eq!(defaults.passes, SUPPORTED_PASSES);
        assert_eq!(defaults.size, DEFAULT_COMPARE_SIZE);
        let camera = defaults.views[0].to_camera();
        assert_eq!(camera, Camera::default());
    }

    #[test]
    fn rejects_unsupported_and_unbounded_requests() {
        let cases = [
            (r#"[]"#, "bad_request", 400),
            (r#"{"candidate":"b.glb"}"#, "bad_request", 400),
            (r#"{"reference":"a.glb"}"#, "bad_request", 400),
            (
                r#"{"reference":"","candidate":"b.glb"}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","framing":"combined"}"#,
                "unsupported_framing",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":"front"}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{"yaw_deg":"x"}]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{"pitch_deg":100}]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{"zoom":0}]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{"pan_x":11}]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{"width":512}]}"#,
                "unsupported_field",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","views":[{},{},{},{},{}]}"#,
                "limit_exceeded",
                422,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","passes":[]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","passes":["coverage","normals"]}"#,
                "unsupported_pass",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","passes":["ids"]}"#,
                "unsupported_pass",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","passes":["uv"]}"#,
                "unsupported_pass",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","passes":[1]}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","size":15}"#,
                "limit_exceeded",
                422,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","size":1025}"#,
                "limit_exceeded",
                422,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","size":512.5}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","size":1024,"tile_size":4}"#,
                "limit_exceeded",
                422,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","tile_size":0}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","return_images":true}"#,
                "unsupported_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","return_images":"no"}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","save":"out.png"}"#,
                "unsupported_field",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","output_dir":"out"}"#,
                "unsupported_field",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","depth_tolerance":-1}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","color_tolerance":256}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","time_budget_ms":50}"#,
                "bad_request",
                400,
            ),
            (
                r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","time_budget_ms":60001}"#,
                "limit_exceeded",
                422,
            ),
        ];
        for (raw, code, status) in cases {
            let value = json::parse(raw).unwrap();
            let error = parse_compare_request(&value).unwrap_err();
            assert_eq!(error.code, code, "{raw}");
            assert_eq!(error.status, status, "{raw}");
            assert!(!error.message.is_empty(), "{raw}");
        }
    }

    #[test]
    fn complete_response_schema_is_explicit_and_metrics_only() {
        let request = parse_compare_request(&sample_request()).unwrap();
        let reference = InputIdentity {
            path: r"D:\models\original.glb".into(),
            format: "glb".into(),
            size_bytes: 100,
            content_hash: Some("fnv1a64:0000000000000001".into()),
        };
        let candidate = InputIdentity {
            path: r"D:\models\reduced.glb".into(),
            format: "glb".into(),
            size_bytes: 80,
            content_hash: Some("fnv1a64:0000000000000002".into()),
        };
        let passes = filled_passes(8, 8);
        let comparison = compare_view(
            &passes,
            &passes,
            &request.compare_options(),
            &request.compare_limits(),
        )
        .unwrap();
        let view = ViewResult {
            index: 0,
            status: CompareStatus::Complete,
            camera: request.views[0],
            viewport: (8, 8),
            elapsed_ms: 1.23456,
            frame: Some(FrameSummary {
                bounds_min: [-1.0, -1.0, -1.0],
                bounds_max: [1.0, 1.0, 1.0],
                center: [0.0, 0.0, 0.0],
                span: 2.0,
                fit: 1.0,
            }),
            comparison: Some(comparison),
            error: None,
        };
        let value = response_json(
            "0.5.0",
            Some(&request),
            Some(&reference),
            Some(&candidate),
            CompareStatus::Complete,
            None,
            &[view],
            12.3456,
            false,
            Some(request.time_budget_ms),
        );
        assert_eq!(value.get("status").and_then(Json::as_str), Some("complete"));
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(
            value.get("return_images").and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(arr(value.get("images").unwrap()).len(), 0);
        assert_eq!(arr(value.get("written_files").unwrap()).len(), 0);
        assert_eq!(value.get("elapsed_ms").and_then(Json::as_f64), Some(12.346));
        assert_eq!(
            value
                .get("reference")
                .and_then(|v| v.get("content_hash"))
                .and_then(Json::as_str),
            Some("fnv1a64:0000000000000001")
        );
        assert_eq!(arr(value.get("supported_passes").unwrap()).len(), 4);
        let view = &arr(value.get("views").unwrap())[0];
        assert_eq!(view.get("status").and_then(Json::as_str), Some("complete"));
        assert_eq!(view.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(
            view.get("coordinate_origin").and_then(Json::as_str),
            Some("top_left")
        );
        assert_eq!(
            view.get("viewport")
                .and_then(|v| v.get("width"))
                .and_then(Json::as_f64),
            Some(8.0)
        );
        let metrics = view.get("metrics").unwrap();
        assert!(metrics.get("coverage").is_some());
        assert!(metrics.get("depth").is_some());
        assert!(metrics.get("base_color").is_some());
        assert!(metrics.get("alpha").is_none());
        assert_eq!(
            metrics
                .get("coverage")
                .unwrap()
                .get("iou")
                .and_then(Json::as_f64),
            Some(1.0)
        );
        let frame = view.get("frame").unwrap();
        assert_eq!(
            frame.get("source_anchored").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(frame.get("span").and_then(Json::as_f64), Some(2.0));
        assert_eq!(
            view.get("coordinate_origin").and_then(Json::as_str),
            Some("top_left")
        );
        // Response must be serializable and bounded for this small sample.
        let text = value.stringify();
        assert!(text.len() <= MAX_RESPONSE_BYTES);
        assert_eq!(json::parse(&text).unwrap(), value);
        let capabilities = capabilities_json("0.5.0", true);
        assert_eq!(
            json::parse(&capabilities.stringify()).unwrap(),
            capabilities
        );
        assert_eq!(
            value
                .get("tolerances")
                .and_then(|v| v.get("depth_tolerance"))
                .and_then(Json::as_f64),
            Some(0.0)
        );
    }

    #[test]
    fn failures_are_never_false_success() {
        let error = CompareErrorBody::new("incomplete", "both coverage masks are empty")
            .with_reason(IncompleteReason::EmptyGeometry.code())
            .with_view(0)
            .with_qa("QA_INCOMPLETE");
        let value = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Incomplete,
            Some(&error),
            &[],
            1.0,
            false,
            None,
        );
        assert_eq!(
            value.get("status").and_then(Json::as_str),
            Some("incomplete")
        );
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            value.get("qa_status").and_then(Json::as_str),
            Some("QA_INCOMPLETE")
        );
        assert_eq!(arr(value.get("images").unwrap()).len(), 0);
        assert_eq!(arr(value.get("written_files").unwrap()).len(), 0);
        let err = value.get("error").unwrap();
        assert_eq!(err.get("code").and_then(Json::as_str), Some("incomplete"));
        assert_eq!(
            err.get("reason").and_then(Json::as_str),
            Some("empty_geometry")
        );
        assert_eq!(err.get("view_index").and_then(Json::as_f64), Some(0.0));
        assert_eq!(
            http_status_for(CompareStatus::Incomplete, Some(&error), false),
            422
        );

        let timeout = CompareErrorBody::new("timeout", "compare exceeded time budget")
            .with_reason("time_budget_exceeded")
            .with_qa("QA_INCOMPLETE");
        let cancelled = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Cancelled,
            Some(&timeout),
            &[],
            20000.0,
            true,
            Some(20_000),
        );
        assert_eq!(
            cancelled.get("status").and_then(Json::as_str),
            Some("cancelled")
        );
        assert_eq!(cancelled.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            cancelled.get("timed_out").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            http_status_for(CompareStatus::Cancelled, Some(&timeout), true),
            504
        );

        let invalid = RequestError::new(400, "unsupported_pass", "unsupported pass: normals");
        let failed = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Error,
            Some(&invalid.body()),
            &[],
            0.1,
            false,
            None,
        );
        assert_eq!(failed.get("status").and_then(Json::as_str), Some("error"));
        assert_eq!(failed.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            http_status_for(CompareStatus::Error, Some(&invalid.body()), false),
            400
        );
        assert_eq!(
            http_status_for(
                CompareStatus::Error,
                Some(&CompareErrorBody::new("path_not_found", "x")),
                false
            ),
            404
        );
        assert_eq!(
            http_status_for(
                CompareStatus::Error,
                Some(&CompareErrorBody::new("model_error", "x")),
                false
            ),
            422
        );
        assert_eq!(
            http_status_for(
                CompareStatus::Error,
                Some(&CompareErrorBody::new("render_failed", "x")),
                false
            ),
            422
        );
    }

    #[test]
    fn visible_refusal_and_malformed_json_use_full_compare_schema() {
        let refusal = headless_required_error();
        let value = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Error,
            Some(&refusal),
            &[],
            0.2,
            false,
            None,
        );
        assert_eq!(value.get("status").and_then(Json::as_str), Some("error"));
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            value.get("return_images").and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(arr(value.get("images").unwrap()).len(), 0);
        assert_eq!(arr(value.get("written_files").unwrap()).len(), 0);
        assert_eq!(arr(value.get("views").unwrap()).len(), 0);
        let error = value.get("error").unwrap();
        assert_eq!(
            error.get("code").and_then(Json::as_str),
            Some("headless_required")
        );
        assert_eq!(
            error.get("reason").and_then(Json::as_str),
            Some("headless_required")
        );
        assert_eq!(
            http_status_for(CompareStatus::Error, Some(&refusal), false),
            409
        );

        for bad in [&b"{not json"[..], &[0xff, 0xfe][..]] {
            let error = parse_json_body(bad).unwrap_err();
            assert_eq!(error.status, 400);
            assert_eq!(error.code, "invalid_json");
            let value = response_json(
                "0.5.0",
                None,
                None,
                None,
                CompareStatus::Error,
                Some(&error.body()),
                &[],
                0.1,
                false,
                None,
            );
            assert_eq!(value.get("status").and_then(Json::as_str), Some("error"));
            assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
            assert_eq!(value.get("api_version").and_then(Json::as_f64), Some(1.0));
            assert!(value.get("reference").is_some());
            assert!(value.get("views").is_some());
            let body_error = value.get("error").unwrap();
            assert_eq!(
                body_error.get("code").and_then(Json::as_str),
                Some("invalid_json")
            );
            assert_eq!(
                http_status_for(CompareStatus::Error, Some(&error.body()), false),
                400
            );
        }
        assert!(matches!(parse_json_body(b"   \r\n"), Ok(Json::Obj(fields)) if fields.is_empty()));
    }

    #[test]
    fn paths_are_local_absolute_bounded_and_not_trimmed() {
        for bad in [
            r"\\server\share\model.glb",
            r"\\?\C:\models\model.glb",
            r"\\.\pipe\model.glb",
            r"//server/share/model.glb",
            r"models\model.glb",
            r"C:model.glb",
            r" C:\models\model.glb",
            r"\models\model.glb",
            "C:\\models\\bad\0.glb",
            "C:\\models\\bad\n.glb",
        ] {
            let error = validate_local_path(bad, "reference").unwrap_err();
            assert_eq!(error.status, 400, "{bad:?}");
            assert_eq!(error.code, "invalid_path", "{bad:?}");
        }
        for good in [
            r"C:\models\model.glb",
            r"E:/models/Дом 1.glb",
            r"C:\models\my model .glb ",
        ] {
            assert!(validate_local_path(good, "reference").is_ok(), "{good:?}");
        }
        let preserved = r"C:\models\my model .glb ";
        let request = parse_compare_request(&Json::Obj(vec![
            ("reference".into(), Json::Str(preserved.into())),
            ("candidate".into(), Json::Str(r"C:\models\b.glb".into())),
        ]))
        .unwrap();
        assert_eq!(request.reference, preserved);

        let long = format!("C:\\models\\{}.glb", "Дом".repeat(1500));
        assert!(long.encode_utf16().count() > 260);
        assert!(long.encode_utf16().count() <= MAX_PATH_UTF16_UNITS);
        let request = parse_compare_request(&Json::Obj(vec![
            ("reference".into(), Json::Str(long.clone())),
            ("candidate".into(), Json::Str(r"C:\models\b.glb".into())),
        ]))
        .unwrap();
        assert_eq!(request.reference, long);
        let too_long = format!("C:\\{}", "a".repeat(MAX_PATH_UTF16_UNITS));
        assert!(validate_local_path(&too_long, "reference").is_err());
    }

    #[test]
    fn path_hash_cancellation_and_changed_identity_are_rejected() {
        let data = vec![b'a'; HASH_CHUNK_BYTES * 2 + 17];
        let (size, hash) =
            hash_reader_chunked(&mut std::io::Cursor::new(&data), MAX_MODEL_BYTES, || false)
                .unwrap();
        assert_eq!(size, data.len() as u64);
        let hash_text = content_hash_string(hash);
        assert_eq!(
            hash_text,
            format!("fnv1a64:{:016x}", fnv1a64_update(FNV64_OFFSET, &data))
        );
        let identity = InputIdentity {
            path: r"C:\models\a.glb".into(),
            format: "glb".into(),
            size_bytes: size,
            content_hash: Some(hash_text.clone()),
        };
        assert!(identity_matches(&identity, size, &hash_text));
        assert!(!identity_matches(&identity, size + 1, &hash_text));
        assert!(!identity_matches(
            &identity,
            size,
            "fnv1a64:0000000000000000"
        ));
        let changed = input_changed_error("input changed", Some(1));
        assert_eq!(changed.code, "input_changed");
        assert_eq!(changed.reason.as_deref(), Some("input_changed"));
        assert_eq!(changed.view_index, Some(1));
        let value = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Error,
            Some(&changed),
            &[],
            1.0,
            false,
            None,
        );
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            http_status_for(CompareStatus::Error, Some(&changed), false),
            409
        );

        // Cancellation before and between chunks (closure and checkpoint).
        let mut cancelled_checks = 0;
        let err = hash_reader_chunked(&mut std::io::Cursor::new(&data), MAX_MODEL_BYTES, || {
            cancelled_checks += 1;
            cancelled_checks > 1
        })
        .unwrap_err();
        assert_eq!(err, HashReadError::Cancelled);
        let err = hash_reader_chunked(&mut std::io::Cursor::new(&data), MAX_MODEL_BYTES, || true)
            .unwrap_err();
        assert_eq!(err, HashReadError::Cancelled);
        let token = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let err = crate::model::with_cancel(token, || {
            hash_reader_chunked(&mut std::io::Cursor::new(&data), MAX_MODEL_BYTES, || false)
        })
        .unwrap_err();
        assert_eq!(err, HashReadError::Cancelled);
        let err = hash_reader_chunked(&mut std::io::Cursor::new(&data), 16, || false).unwrap_err();
        assert!(matches!(err, HashReadError::TooLarge { limit: 16 }));
    }

    #[test]
    fn render_failed_is_structured_qa_incomplete() {
        let error = render_failed_error("D3D11 device removed");
        let value = response_json(
            "0.5.0",
            None,
            None,
            None,
            CompareStatus::Incomplete,
            Some(&error),
            &[],
            2.0,
            false,
            None,
        );
        assert_eq!(
            value.get("status").and_then(Json::as_str),
            Some("incomplete")
        );
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            value.get("qa_status").and_then(Json::as_str),
            Some("QA_INCOMPLETE")
        );
        let body = value.get("error").unwrap();
        assert_eq!(
            body.get("code").and_then(Json::as_str),
            Some("render_failed")
        );
        assert_eq!(
            body.get("reason").and_then(Json::as_str),
            Some("render_failed")
        );
        assert_eq!(
            body.get("qa_status").and_then(Json::as_str),
            Some("QA_INCOMPLETE")
        );
        assert_eq!(
            http_status_for(CompareStatus::Incomplete, Some(&error), false),
            422
        );
    }

    #[test]
    fn compare_limits_accept_declared_bounds_and_reject_above() {
        let request = parse_compare_request(
            &json::parse(r#"{"reference":"C:\\a.glb","candidate":"C:\\b.glb","size":1024}"#)
                .unwrap(),
        )
        .unwrap();
        let limits = request.compare_limits();
        let options = request.compare_options();
        assert!(crate::compare::validate_view_request((1024, 1024), &options, &limits).is_ok());
        assert!(matches!(
            crate::compare::validate_view_request(
                (MAX_COMPARE_SIZE + 1, MAX_COMPARE_SIZE),
                &options,
                &limits
            ),
            Err(CompareError::LimitExceeded(_))
        ));
        let empty = empty_passes(2, 2);
        assert!(matches!(
            compare_view(&empty, &empty, &options, &limits),
            Err(CompareError::Incomplete { .. })
        ));
    }
}
