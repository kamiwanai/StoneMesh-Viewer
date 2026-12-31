#![allow(dead_code)]
// MeshPipeline report v1 (docs/QUALITY.md, "Контракт отчёта, проект v1")
// reader and owner-review journal writer. The report is read-only: a review
// verdict is appended only to a separate, explicitly chosen journal.
use crate::json::{self, Json};
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const REPORT_SCHEMA: i64 = 1;
pub const MAX_REPORT_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_REPORT_ROWS: usize = 4096;
pub const MAX_REPORT_LINE_BYTES: usize = 256 * 1024;
pub const MAX_FIELD_BYTES: usize = 32 * 1024;
pub const MAX_REASONS: usize = 64;
pub const MAX_VISUAL_VIEWS: usize = 8;
pub const MAX_VISUAL_TILES: usize = 64;
pub const MAX_VISUAL_DIM: u32 = 16_384;
// Keep journal opens on the path entry itself so a swapped symlink/reparse
// point cannot redirect the handle into a protected input.
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const ERROR_INVALID_NAME: i32 = 123;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time_low: u32,
    creation_time_high: u32,
    last_access_time_low: u32,
    last_access_time_high: u32,
    last_write_time_low: u32,
    last_write_time_high: u32,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetFileInformationByHandle(
        file: *mut c_void,
        information: *mut ByHandleFileInformation,
    ) -> i32;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub path: PathBuf,
    pub rows: Vec<ReportRow>,
}

impl Report {
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("report: {e}"))?;
        let meta = file.metadata().map_err(|e| format!("report: {e}"))?;
        if !meta.is_file() {
            return Err("report is not a file".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_REPORT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("report: {e}"))?;
        if bytes.len() as u64 > MAX_REPORT_BYTES {
            return Err(format!("report exceeds {MAX_REPORT_BYTES} bytes"));
        }
        let text = String::from_utf8(bytes).map_err(|_| "report is not UTF-8".to_owned())?;
        Self::parse(path, &text)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self, String> {
        let mut rows = Vec::new();
        for (index, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let line_no = index + 1;
            if line.len() > MAX_REPORT_LINE_BYTES {
                return Err(format!(
                    "line {line_no}: exceeds {MAX_REPORT_LINE_BYTES} bytes"
                ));
            }
            if rows.len() >= MAX_REPORT_ROWS {
                return Err(format!("report exceeds {MAX_REPORT_ROWS} rows"));
            }
            let value = json::parse(line).map_err(|e| format!("line {line_no}: {e}"))?;
            rows.push(parse_row(&value, line_no)?);
        }
        Ok(Self {
            path: path.to_path_buf(),
            rows,
        })
    }

    pub fn problem_count(&self) -> usize {
        self.rows.iter().filter(|row| row.is_problem()).count()
    }

    pub fn source_path(&self, row: &ReportRow) -> PathBuf {
        resolve_path(&self.path, &row.asset)
    }

    pub fn candidate_path(&self, row: &ReportRow) -> PathBuf {
        resolve_path(&self.path, &row.candidate)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReportRow {
    pub line: usize,
    pub schema: i64,
    pub asset: String,
    pub attempt: Option<i64>,
    pub profile: Option<String>,
    pub source_hash: Option<String>,
    pub settings_hash: Option<String>,
    pub engine_version: Option<String>,
    pub status: String,
    pub reasons: Vec<String>,
    pub candidate: String,
    pub camera: Option<ReportCamera>,
    pub viewport: Option<ReportViewport>,
    pub defect: Option<ReportTile>,
}

impl ReportRow {
    // QUALITY.md lists "review" as the manual-inspection status and reason codes
    // as the per-row causes. Either one makes the row a problem pair.
    pub fn is_problem(&self) -> bool {
        self.status.eq_ignore_ascii_case("review") || !self.reasons.is_empty()
    }

    pub fn reasons_text(&self) -> String {
        if self.reasons.is_empty() {
            "-".into()
        } else {
            self.reasons.join(", ")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReportCamera {
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportViewport {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReportTile {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Accepted,
    Rejected,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

pub fn resolve_path(report_path: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        report_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }
}

fn field_str(value: &Json, key: &str) -> Result<String, String> {
    let text = value
        .get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| format!("missing or invalid string field \"{key}\""))?;
    if text.is_empty() || text.len() > MAX_FIELD_BYTES {
        return Err(format!("invalid string field \"{key}\""));
    }
    Ok(text.to_owned())
}

fn optional_str(value: &Json, key: &str) -> Result<Option<String>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(text)) if text.len() <= MAX_FIELD_BYTES => Ok(Some(text.clone())),
        Some(_) => Err(format!("invalid string field \"{key}\"")),
    }
}

fn optional_int(value: &Json, key: &str) -> Result<Option<i64>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(_)) => value
            .get(key)
            .and_then(Json::as_i64)
            .map(Some)
            .ok_or_else(|| format!("invalid integer field \"{key}\"")),
        Some(_) => Err(format!("invalid integer field \"{key}\"")),
    }
}

fn optional_number_is_valid(value: &Json, key: &str) -> Result<(), String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(()),
        Some(Json::Num(number)) if number.is_finite() => Ok(()),
        Some(_) => Err(format!("invalid numeric field \"{key}\"")),
    }
}

fn parse_row(value: &Json, line: usize) -> Result<ReportRow, String> {
    if !matches!(value, Json::Obj(_)) {
        return Err(format!("line {line}: expected a JSON object"));
    }
    let schema = value
        .get("schema")
        .and_then(Json::as_i64)
        .ok_or_else(|| format!("line {line}: missing or invalid \"schema\""))?;
    if schema != REPORT_SCHEMA {
        return Err(format!(
            "line {line}: unsupported report schema {schema} (expected {REPORT_SCHEMA})"
        ));
    }
    let field = |key: &str| field_str(value, key).map_err(|e| format!("line {line}: {e}"));
    let optional = |key: &str| optional_str(value, key).map_err(|e| format!("line {line}: {e}"));
    let attempt = optional_int(value, "attempt").map_err(|e| format!("line {line}: {e}"))?;
    for key in [
        "input_tris",
        "target_tris",
        "actual_tris",
        "boundary_before",
        "boundary_after",
        "multi_before",
        "multi_after",
    ] {
        optional_number_is_valid(value, key).map_err(|e| format!("line {line}: {e}"))?;
    }
    for key in ["elapsed_ms", "peak_mib"] {
        optional_number_is_valid(value, key).map_err(|e| format!("line {line}: {e}"))?;
    }
    let asset = field("asset")?;
    let candidate = field("candidate")?;
    let status = field("status")?;
    let reasons = parse_reasons(value).map_err(|e| format!("line {line}: {e}"))?;
    let visual = parse_visual(value).map_err(|e| format!("line {line}: {e}"))?;
    Ok(ReportRow {
        line,
        schema,
        asset,
        attempt,
        profile: optional("profile")?,
        source_hash: optional("source_hash")?,
        settings_hash: optional("settings_hash")?,
        engine_version: optional("engine_version")?,
        status,
        reasons,
        candidate,
        camera: visual.camera,
        viewport: visual.viewport,
        defect: visual.defect,
    })
}

fn parse_reason_items(items: &[Json]) -> Result<Vec<String>, String> {
    if items.len() > MAX_REASONS {
        return Err(format!("\"reasons\" exceeds {MAX_REASONS} items"));
    }
    items
        .iter()
        .map(|item| match item {
            Json::Str(text) if !text.is_empty() && text.len() <= MAX_FIELD_BYTES => {
                Ok(text.clone())
            }
            _ => Err("invalid reason entry".into()),
        })
        .collect()
}

fn parse_reasons(value: &Json) -> Result<Vec<String>, String> {
    let Some(reasons) = value.get("reasons") else {
        return Err("missing \"reasons\"".into());
    };
    let Json::Arr(items) = reasons else {
        return Err("\"reasons\" must be an array".into());
    };
    parse_reason_items(items)
}

fn optional_bounded_string(value: &Json, key: &str) -> Result<Option<String>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Str(text)) if text.len() <= MAX_FIELD_BYTES => Ok(Some(text.clone())),
        Some(_) => Err(format!("invalid \"{key}\"")),
    }
}

fn strict_number(value: &Json, key: &str) -> Result<f64, String> {
    match value.get(key) {
        Some(Json::Num(number)) if number.is_finite() => Ok(*number),
        Some(_) => Err(format!("invalid \"{key}\"")),
        None => Err(format!("missing \"{key}\"")),
    }
}

fn optional_number(value: &Json, key: &str) -> Result<Option<f64>, String> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Num(number)) if number.is_finite() => Ok(Some(*number)),
        Some(_) => Err(format!("invalid \"{key}\"")),
    }
}

fn bounded_u32(value: &Json, key: &str, min: u32) -> Result<u32, String> {
    match value.get(key).and_then(Json::as_i64) {
        Some(number) if number >= min as i64 && number <= MAX_VISUAL_DIM as i64 => {
            Ok(number as u32)
        }
        _ => Err(format!("invalid \"{key}\"")),
    }
}

#[derive(Default)]
struct VisualData {
    camera: Option<ReportCamera>,
    viewport: Option<ReportViewport>,
    defect: Option<ReportTile>,
}

fn parse_visual(value: &Json) -> Result<VisualData, String> {
    let Some(visual) = value.get("visual") else {
        return Ok(VisualData::default());
    };
    let Json::Obj(_) = visual else {
        if matches!(visual, Json::Null) {
            return Ok(VisualData::default());
        }
        return Err("\"visual\" must be an object or null".into());
    };
    optional_bounded_string(visual, "renderer")
        .map_err(|_| "invalid \"visual.renderer\"".to_owned())?;
    let mut data = VisualData::default();
    match visual.get("views") {
        None | Some(Json::Null) => {}
        Some(Json::Arr(items)) => {
            if items.len() > MAX_VISUAL_VIEWS {
                return Err(format!("\"visual.views\" exceeds {MAX_VISUAL_VIEWS} items"));
            }
            for item in items {
                parse_visual_view(item, &mut data)?;
            }
        }
        Some(_) => return Err("\"visual.views\" must be an array".into()),
    }
    match visual.get("worst_tile") {
        None | Some(Json::Null) => {}
        Some(tile) => {
            let tile =
                parse_tile(tile).map_err(|e| format!("invalid \"visual.worst_tile\": {e}"))?;
            data.defect = Some(tile);
        }
    }
    Ok(data)
}

fn parse_direct_camera(value: &Json) -> Result<Option<ReportCamera>, String> {
    let present = ["yaw_deg", "pitch_deg", "zoom", "pan_x", "pan_y"]
        .iter()
        .any(|key| value.get(key).is_some());
    if !present {
        return Ok(None);
    }
    parse_camera(value)
        .map(Some)
        .map_err(|e| format!("invalid view camera: {e}"))
}

fn parse_visual_view(value: &Json, data: &mut VisualData) -> Result<(), String> {
    let Json::Obj(_) = value else {
        return Err("\"visual.views\" entries must be objects".into());
    };
    let camera = match value.get("camera") {
        None | Some(Json::Null) => parse_direct_camera(value)?,
        Some(camera) => {
            Some(parse_camera(camera).map_err(|e| format!("invalid view camera: {e}"))?)
        }
    };
    let viewport = match value.get("viewport") {
        None | Some(Json::Null) => None,
        Some(viewport) => {
            Some(parse_viewport(viewport).map_err(|e| format!("invalid view viewport: {e}"))?)
        }
    };
    let mut worst = None;
    match value.get("worst_tiles") {
        None | Some(Json::Null) => {}
        Some(Json::Arr(items)) => {
            if items.len() > MAX_VISUAL_TILES {
                return Err(format!(
                    "view \"worst_tiles\" exceeds {MAX_VISUAL_TILES} items"
                ));
            }
            for item in items {
                let tile = parse_tile(item).map_err(|e| format!("invalid view worst_tile: {e}"))?;
                if worst.is_none() {
                    worst = Some(tile);
                }
            }
        }
        Some(_) => return Err("invalid view \"worst_tiles\"".into()),
    }
    match value.get("worst_tile") {
        None | Some(Json::Null) => {}
        Some(tile) => {
            let tile = parse_tile(tile).map_err(|e| format!("invalid view worst_tile: {e}"))?;
            if worst.is_none() {
                worst = Some(tile);
            }
        }
    }
    if data.camera.is_none() && camera.is_some() {
        data.camera = camera;
    }
    if data.viewport.is_none() {
        data.viewport = viewport;
    }
    if data.defect.is_none() {
        data.defect = worst;
    }
    Ok(())
}

fn parse_camera(value: &Json) -> Result<ReportCamera, String> {
    if !matches!(value, Json::Obj(_)) {
        return Err("camera must be an object".into());
    }
    let yaw = strict_number(value, "yaw_deg")?;
    let pitch = strict_number(value, "pitch_deg")?;
    let zoom = strict_number(value, "zoom")?;
    let pan_x = optional_number(value, "pan_x")?.unwrap_or(0.0);
    let pan_y = optional_number(value, "pan_y")?.unwrap_or(0.0);
    if !(-89.9..=89.9).contains(&pitch)
        || !(0.03..=80.0).contains(&zoom)
        || !(-10.0..=10.0).contains(&pan_x)
        || !(-10.0..=10.0).contains(&pan_y)
    {
        return Err("camera values are out of range".into());
    }
    let to_f32 = |v: f64| -> Result<f32, String> {
        let v = v as f32;
        if v.is_finite() {
            Ok(v)
        } else {
            Err("camera value is not finite".into())
        }
    };
    Ok(ReportCamera {
        yaw_deg: to_f32(yaw)?,
        pitch_deg: to_f32(pitch)?,
        zoom: to_f32(zoom)?,
        pan_x: to_f32(pan_x)?,
        pan_y: to_f32(pan_y)?,
    })
}

fn parse_viewport(value: &Json) -> Result<ReportViewport, String> {
    let Json::Obj(_) = value else {
        return Err("viewport must be an object".into());
    };
    optional_bounded_string(value, "units")?;
    Ok(ReportViewport {
        width: bounded_u32(value, "width", 1)?,
        height: bounded_u32(value, "height", 1)?,
    })
}

fn parse_tile(value: &Json) -> Result<ReportTile, String> {
    let Json::Obj(_) = value else {
        return Err("tile must be an object".into());
    };
    let rect = match value.get("rect") {
        Some(rect @ Json::Obj(_)) => rect,
        Some(_) => return Err("tile \"rect\" must be an object".into()),
        None => value,
    };
    optional_bounded_string(rect, "units")?;
    optional_bounded_string(value, "units")?;
    match value.get("reasons") {
        None | Some(Json::Null) => {}
        Some(Json::Arr(items)) => {
            parse_reason_items(items)?;
        }
        Some(_) => return Err("invalid tile \"reasons\"".into()),
    }
    let tile = ReportTile {
        x: bounded_u32(rect, "x", 0)?,
        y: bounded_u32(rect, "y", 0)?,
        width: bounded_u32(rect, "width", 1)?,
        height: bounded_u32(rect, "height", 1)?,
    };
    if tile
        .x
        .checked_add(tile.width)
        .map_or(true, |v| v > MAX_VISUAL_DIM)
        || tile
            .y
            .checked_add(tile.height)
            .map_or(true, |v| v > MAX_VISUAL_DIM)
    {
        return Err("tile is outside the bounded viewport".into());
    }
    Ok(tile)
}

pub fn journal_record(
    report_path: &Path,
    row: &ReportRow,
    verdict: Verdict,
    saved_unix: u64,
) -> Json {
    let optional_string = |value: &Option<String>| {
        value
            .as_ref()
            .map(|text| Json::Str(text.clone()))
            .unwrap_or(Json::Null)
    };
    Json::Obj(vec![
        ("schema".into(), Json::Num(1.0)),
        ("kind".into(), Json::Str("owner_review".into())),
        ("report_schema".into(), Json::Num(row.schema as f64)),
        (
            "report".into(),
            Json::Str(report_path.to_string_lossy().into_owned()),
        ),
        ("asset".into(), Json::Str(row.asset.clone())),
        (
            "attempt".into(),
            row.attempt
                .map(|v| Json::Num(v as f64))
                .unwrap_or(Json::Null),
        ),
        ("profile".into(), optional_string(&row.profile)),
        ("source_hash".into(), optional_string(&row.source_hash)),
        ("settings_hash".into(), optional_string(&row.settings_hash)),
        (
            "engine_version".into(),
            optional_string(&row.engine_version),
        ),
        ("candidate".into(), Json::Str(row.candidate.clone())),
        ("status".into(), Json::Str(row.status.clone())),
        (
            "reasons".into(),
            Json::Arr(row.reasons.iter().cloned().map(Json::Str).collect()),
        ),
        ("verdict".into(), Json::Str(verdict.as_str().into())),
        ("saved_unix".into(), Json::Num(saved_unix as f64)),
    ])
}

fn protected_paths(report: &Report) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(1 + report.rows.len() * 2);
    paths.push(report.path.clone());
    for row in &report.rows {
        paths.push(report.source_path(row));
        paths.push(report.candidate_path(row));
    }
    paths
}

fn has_device_prefix(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy().replace('/', "\\");
    text.starts_with("\\\\?\\") || text.starts_with("\\\\.\\")
}

fn has_ads(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy().replace('/', "\\");
    let bytes = text.as_bytes();
    let drive = bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    text.char_indices()
        .any(|(index, ch)| ch == ':' && !(drive && index == 1))
}

fn normalize_lexical(path: &Path) -> Result<String, String> {
    if path.as_os_str().is_empty() {
        return Err("path is empty".into());
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("path: {e}"))?
            .join(path)
    };
    let raw = absolute.as_os_str().to_string_lossy().replace('/', "\\");
    let text = if let Some(rest) = raw.strip_prefix("\\\\?\\UNC\\") {
        format!("\\\\{rest}")
    } else if let Some(rest) = raw.strip_prefix("\\\\?\\") {
        rest.to_owned()
    } else if let Some(rest) = raw.strip_prefix("\\\\.\\") {
        rest.to_owned()
    } else {
        raw
    };
    let mut parts: Vec<String> = Vec::new();
    for part in text.split('\\') {
        match part {
            "" | "." => {}
            ".." => {
                let drive = parts
                    .last()
                    .is_some_and(|last| last.len() == 2 && last.ends_with(':'));
                if !drive {
                    parts.pop();
                }
            }
            other => {
                let trimmed = other.trim_end_matches([' ', '.']);
                let name = if trimmed.is_empty() { other } else { trimmed };
                parts.push(name.to_lowercase());
            }
        }
    }
    if parts.is_empty() {
        return Err("path has no name".into());
    }
    Ok(parts.join("\\"))
}

fn reject_reparse_components(path: &Path) -> Result<(), String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("journal path: {e}"))?
            .join(path)
    };
    for ancestor in absolute.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) => {
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err("journal path must not use a symlink or reparse point".into());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("journal path: {error}")),
        }
    }
    Ok(())
}

fn is_reserved_device_base(name: &str) -> bool {
    let upper = name.to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "COM" | "LPT"
    ) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            if !rest.is_empty()
                && rest
                    .chars()
                    .all(|ch| matches!(ch, '1'..='9' | '¹' | '²' | '³'))
            {
                return true;
            }
        }
    }
    false
}

fn has_reserved_device_name(path: &Path) -> bool {
    let text = path.as_os_str().to_string_lossy().replace('/', "\\");
    text.split('\\').any(|part| {
        let trimmed = part.trim_end_matches([' ', '.']);
        let base = trimmed
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end_matches(' ');
        !base.is_empty() && is_reserved_device_base(base)
    })
}

fn reject_unsafe_journal_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("journal path is empty".into());
    }
    if has_device_prefix(path) {
        return Err("journal path must be a normal filesystem path".into());
    }
    if has_ads(path) {
        return Err("journal path must not use an alternate data stream".into());
    }
    if has_reserved_device_name(path) {
        return Err("journal path must not name a reserved device".into());
    }
    let raw = path.as_os_str().to_string_lossy().replace('/', "\\");
    if raw.len() >= 2 && raw.as_bytes()[1] == b':' && !path.has_root() {
        return Err("journal path must be absolute".into());
    }
    reject_reparse_components(path)
}

fn protected_path_unavailable(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(ERROR_INVALID_NAME)
}

// ADS/unsafe protected references are best-effort: invalid names are treated
// as unavailable for metadata/handle checks, while lexical equality (including
// the base path of an ADS reference) still rejects a dangerous journal target.
// Exotic protected aliases Windows refuses to open cannot be identity-verified.
fn validate_lexical(journal_key: &str, report: &Report) -> Result<(), String> {
    for path in protected_paths(report) {
        if path.as_os_str().is_empty() {
            return Err("report or input path is empty".into());
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err("report or input path uses a symlink or reparse point".into());
                }
            }
            Err(error) if protected_path_unavailable(&error) => {}
            Err(error) => return Err(format!("protected input: {error}")),
        }
        if normalize_lexical(&path)? == journal_key {
            return Err("journal must be a separate file from the report and all inputs".into());
        }
        if let Some(base) = ads_base_path(&path) {
            if normalize_lexical(&base)? == journal_key {
                return Err(
                    "journal must be a separate file from the report and all inputs".into(),
                );
            }
        }
    }
    Ok(())
}

fn ads_base_path(path: &Path) -> Option<PathBuf> {
    let raw = path.as_os_str().to_string_lossy().replace('/', "\\");
    let bytes = raw.as_bytes();
    let drive = bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    let index = raw
        .char_indices()
        .find(|(index, ch)| *ch == ':' && !(drive && *index == 1))
        .map(|(index, _)| index)?;
    Some(PathBuf::from(&raw[..index]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileId {
    volume: u32,
    index: u64,
}

fn handle_file_info(file: &File) -> Result<ByHandleFileInformation, String> {
    let mut information = ByHandleFileInformation::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    if ok == 0 {
        return Err(format!(
            "file information: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(information)
}

fn handle_identity(information: &ByHandleFileInformation) -> FileId {
    FileId {
        volume: information.volume_serial_number,
        index: ((information.file_index_high as u64) << 32) | information.file_index_low as u64,
    }
}

fn validate_handle_identity(journal_id: FileId, report: &Report) -> Result<(), String> {
    for path in protected_paths(report) {
        if path.as_os_str().is_empty() {
            return Err("report or input path is empty".into());
        }
        let link_meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if protected_path_unavailable(&error) => continue,
            Err(error) => return Err(format!("protected input: {error}")),
        };
        if link_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("report or input path uses a symlink or reparse point".into());
        }
        if !link_meta.is_file() {
            continue;
        }
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if protected_path_unavailable(&error) => continue,
            Err(error) => return Err(format!("protected input: {error}")),
        };
        let information = handle_file_info(&file)?;
        if information.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("report or input path uses a symlink or reparse point".into());
        }
        if information.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err("protected input is a directory".into());
        }
        if handle_identity(&information) == journal_id {
            return Err("journal must be a separate file from the report and all inputs".into());
        }
    }
    Ok(())
}

fn open_journal(journal: &Path, create_new: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .append(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    if create_new {
        options.create_new(true);
    }
    options.open(journal)
}

fn validate_open_journal(file: File, report: &Report) -> Result<File, String> {
    let information = handle_file_info(&file)?;
    if information.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("journal path must not be a symlink or reparse point".into());
    }
    if information.file_attributes & FILE_ATTRIBUTE_DIRECTORY != 0
        || !file
            .metadata()
            .map_err(|e| format!("journal: {e}"))?
            .is_file()
    {
        return Err("journal path is not a regular file".into());
    }
    let id = handle_identity(&information);
    validate_handle_identity(id, report)?;
    Ok(file)
}

pub fn check_journal_path(journal: &Path, report: &Report) -> Result<(), String> {
    reject_unsafe_journal_path(journal)?;
    let journal_key = normalize_lexical(journal)?;
    validate_lexical(&journal_key, report)?;
    match open_journal(journal, false) {
        Ok(file) => validate_open_journal(file, report).map(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("journal: {error}")),
    }
}

// Appends one owner decision line. The journal handle is opened and validated
// (volume+index against the report and every row's inputs) before any write.
pub fn append_verdict(
    journal: &Path,
    report: &Report,
    row: &ReportRow,
    verdict: Verdict,
) -> Result<(), String> {
    reject_unsafe_journal_path(journal)?;
    let journal_key = normalize_lexical(journal)?;
    validate_lexical(&journal_key, report)?;
    let opened = match open_journal(journal, false) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match open_journal(journal, true) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    open_journal(journal, false).map_err(|e| format!("journal: {e}"))?
                }
                Err(error) => return Err(format!("journal: {error}")),
            }
        }
        Err(error) => return Err(format!("journal: {error}")),
    };
    let mut file = validate_open_journal(opened, report)?;
    validate_lexical(&journal_key, report)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = journal_record(&report.path, row, verdict, now).stringify();
    writeln!(file, "{line}").map_err(|e| format!("journal: {e}"))?;
    file.flush().map_err(|e| format!("journal: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line_with(
        asset: &str,
        candidate: &str,
        status: &str,
        reasons: &str,
        visual: &str,
    ) -> String {
        format!(
            r#"{{"schema":1,"asset":"{asset}","attempt":2,"profile":"balanced","source_hash":"abc","settings_hash":"def","engine_version":"baseline-v1","input_tris":150000,"target_tris":10000,"actual_tris":9998,"boundary_before":0,"boundary_after":0,"multi_before":0,"multi_after":6,"visual":{visual},"status":"{status}","reasons":{reasons},"candidate":"{candidate}","elapsed_ms":240,"peak_mib":null}}"#
        )
    }

    fn sample_visual() -> &'static str {
        r#"{"renderer":"stone-mesh","views":[{"camera":{"yaw_deg":-144,"pitch_deg":23,"zoom":1.27,"pan_x":0.1,"pan_y":-0.2},"viewport":{"width":768,"height":432,"units":"pixels"},"worst_tiles":[{"rect":{"x":32,"y":64,"width":32,"height":32,"units":"pixels"},"reasons":["MISSING_GEOMETRY"]}]}],"worst_tile":{"rect":{"x":32,"y":64,"width":32,"height":32,"units":"pixels"}}}"#
    }

    fn sample_line(status: &str, reasons: &str, with_visual: bool) -> String {
        let visual = if with_visual {
            sample_visual()
        } else {
            r#"{"renderer":null,"views":[],"worst_tile":null}"#
        };
        line_with(
            "модель.glb",
            "candidates/модель.glb",
            status,
            reasons,
            visual,
        )
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".work/agents/tmp")
            .join(format!("sm08-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_v1_schema_and_stored_view_only_when_present() {
        let text = format!(
            "{}\n\n{}\n",
            sample_line("review", r#"["TOPOLOGY_RISK","QA_INCOMPLETE"]"#, true),
            sample_line("accepted", "[]", false)
        );
        let report = Report::parse(Path::new(r"E:\work\run\report.jsonl"), &text).unwrap();
        assert_eq!(report.rows.len(), 2);
        assert_eq!(report.problem_count(), 1);
        let first = &report.rows[0];
        assert!(first.is_problem());
        assert_eq!(first.asset, "модель.glb");
        assert_eq!(first.reasons, ["TOPOLOGY_RISK", "QA_INCOMPLETE"]);
        assert_eq!(
            first.camera,
            Some(ReportCamera {
                yaw_deg: -144.0,
                pitch_deg: 23.0,
                zoom: 1.27,
                pan_x: 0.1,
                pan_y: -0.2,
            })
        );
        assert_eq!(
            first.viewport,
            Some(ReportViewport {
                width: 768,
                height: 432
            })
        );
        assert_eq!(
            first.defect,
            Some(ReportTile {
                x: 32,
                y: 64,
                width: 32,
                height: 32
            })
        );
        assert_eq!(
            report.candidate_path(first),
            PathBuf::from(r"E:\work\run\candidates\модель.glb")
        );
        let second = &report.rows[1];
        assert!(!second.is_problem());
        assert!(second.camera.is_none() && second.defect.is_none());
    }

    #[test]
    fn rejects_malformed_and_bounds_report() {
        let path = Path::new("report.jsonl");
        assert!(Report::parse(path, "not json").is_err());
        assert!(Report::parse(
            path,
            r#"{"schema":2,"asset":"a.glb","status":"review","reasons":[],"candidate":"a.glb"}"#
        )
        .is_err());
        assert!(Report::parse(
            path,
            r#"{"schema":1,"asset":"a.glb","status":"review","reasons":"bad","candidate":"a.glb"}"#
        )
        .is_err());
        assert!(Report::parse(
            path,
            r#"{"schema":1,"asset":"","status":"review","reasons":[],"candidate":"a.glb"}"#
        )
        .is_err());
        assert!(Report::parse(
            path,
            r#"{"schema":1,"asset":"a.glb","status":"review","reasons":[],"candidate":null}"#
        )
        .is_err());
        assert!(Report::parse(
            path,
            &format!(
                "{}\n{}",
                sample_line("review", "[]", true),
                "x".repeat(MAX_REPORT_LINE_BYTES + 1)
            )
        )
        .is_err());
        let row = sample_line("review", "[]", false);
        let too_many = std::iter::repeat(row.as_str())
            .take(MAX_REPORT_ROWS + 1)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(Report::parse(path, &too_many).is_err());

        let bad_visuals = [
            r#"{"renderer":7,"views":[],"worst_tile":null}"#,
            r#"{"renderer":null,"views":{},"worst_tile":null}"#,
            r#"{"renderer":null,"views":[1],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":{"yaw_deg":0,"pitch_deg":0,"zoom":0},"viewport":null,"worst_tiles":[]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":{"yaw_deg":0,"pitch_deg":120,"zoom":1},"viewport":null,"worst_tiles":[]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":{"yaw_deg":0,"pitch_deg":0,"zoom":1,"pan_x":"x"},"viewport":null,"worst_tiles":[]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":{"yaw_deg":0,"pitch_deg":0},"viewport":null,"worst_tiles":[]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":{"width":0,"height":10},"worst_tiles":[]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":{"width":768,"height":432},"worst_tiles":[{"rect":{"x":-1,"y":0,"width":32,"height":32}}]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":{"width":768,"height":432},"worst_tiles":[{"rect":{"x":0,"y":0,"width":0,"height":32}}]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":null,"worst_tiles":[{"rect":"bad"}]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":null,"worst_tiles":"bad"}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[{"camera":null,"viewport":null,"worst_tiles":[{"x":0,"y":0,"width":1,"height":1},{"rect":"bad"}]}],"worst_tile":null}"#,
            r#"{"renderer":null,"views":[],"worst_tile":{"x":0,"y":0,"width":0,"height":1}}"#,
            r#"{"renderer":null,"views":[],"worst_tile":{"rect":null}}"#,
            r#"{"renderer":null,"views":[],"worst_tile":{"rect":{"x":0,"y":0,"width":32,"height":32},"reasons":"bad"}}"#,
            r#"{"renderer":null,"views":[{"yaw_deg":0}],"worst_tile":null}"#,
        ];
        for visual in bad_visuals {
            let row = line_with("a.glb", "b.glb", "review", "[]", visual);
            assert!(
                Report::parse(path, &row).is_err(),
                "visual must fail: {visual}"
            );
        }
        let allowed = line_with(
            "a.glb",
            "b.glb",
            "review",
            "[]",
            r#"{"renderer":null,"views":[{"camera":null,"viewport":null,"worst_tiles":null}],"worst_tile":null}"#,
        );
        let allowed = Report::parse(path, &allowed).unwrap();
        assert!(allowed.rows[0].camera.is_none() && allowed.rows[0].defect.is_none());

        let long_renderer = format!(
            r#"{{"renderer":"{}","views":[],"worst_tile":null}}"#,
            "x".repeat(MAX_FIELD_BYTES + 1)
        );
        assert!(Report::parse(
            path,
            &line_with("a.glb", "b.glb", "review", "[]", &long_renderer)
        )
        .is_err());
        let too_many_views = format!(
            r#"{{"renderer":null,"views":[{}],"worst_tile":null}}"#,
            std::iter::repeat(r#"{"camera":null,"viewport":null,"worst_tiles":null}"#)
                .take(MAX_VISUAL_VIEWS + 1)
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(Report::parse(
            path,
            &line_with("a.glb", "b.glb", "review", "[]", &too_many_views)
        )
        .is_err());
        let too_many_tiles = format!(
            r#"{{"renderer":null,"views":[{{"camera":null,"viewport":null,"worst_tiles":[{}]}}],"worst_tile":null}}"#,
            std::iter::repeat(r#"{"rect":{"x":0,"y":0,"width":1,"height":1}}"#)
                .take(MAX_VISUAL_TILES + 1)
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(Report::parse(
            path,
            &line_with("a.glb", "b.glb", "review", "[]", &too_many_tiles)
        )
        .is_err());
    }

    #[test]
    fn rejects_reserved_device_extensions_and_isolates_unverifiable_protected_names() {
        let dir = test_dir("reserved");
        let report_path = dir.join("report.jsonl");
        let source = dir.join("source.glb");
        fs::write(&source, b"source").unwrap();
        let text = line_with(
            r#"bad\u0001\"x\".glb"#,
            "candidate.glb",
            "review",
            r#"["GEOMETRY"]"#,
            r#"{"renderer":null,"views":[],"worst_tile":null}"#,
        );
        fs::write(&report_path, &text).unwrap();
        let report = Report::load(&report_path).unwrap();
        let row = &report.rows[0];
        let journal = dir.join("journal.jsonl");
        assert!(check_journal_path(&journal, &report).is_ok());
        assert!(append_verdict(&journal, &report, row, Verdict::Accepted).is_ok());
        assert_eq!(fs::read_to_string(&report_path).unwrap(), text);
        assert_eq!(fs::read_to_string(&journal).unwrap().lines().count(), 1);

        let ads_report_path = dir.join("ads-report.jsonl");
        let ads_text = line_with(
            "source.glb:stream",
            "missing-candidate.glb",
            "review",
            "[]",
            r#"{"renderer":null,"views":[],"worst_tile":null}"#,
        );
        fs::write(&ads_report_path, &ads_text).unwrap();
        let ads_report = Report::load(&ads_report_path).unwrap();
        let separate = dir.join("ads-separate.jsonl");
        assert!(append_verdict(
            &separate,
            &ads_report,
            &ads_report.rows[0],
            Verdict::Accepted
        )
        .is_ok());
        assert!(
            append_verdict(&source, &ads_report, &ads_report.rows[0], Verdict::Accepted).is_err()
        );
        assert_eq!(fs::read(&source).unwrap(), b"source");

        for name in [
            "NUL.txt",
            "CON.jsonl",
            "PRN.log",
            "AUX.x",
            "COM1.txt",
            "LPT9.log",
            "COM¹.txt",
            "LPT².log",
            "CONIN$.jsonl",
            "CONOUT$.jsonl",
            "com.txt",
            "lpt1",
        ] {
            let candidate = dir.join(name);
            assert!(
                check_journal_path(&candidate, &report).is_err(),
                "reserved name accepted by check: {name}"
            );
            assert!(
                append_verdict(&candidate, &report, row, Verdict::Accepted).is_err(),
                "reserved name accepted by append: {name}"
            );
        }
        let valid = dir.join("valid.jsonl");
        assert!(append_verdict(&valid, &report, row, Verdict::Rejected).is_ok());
        assert_eq!(fs::read_to_string(&valid).unwrap().lines().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_reads_at_most_limit_plus_one_bytes() {
        let dir = test_dir("limit");
        let report_path = dir.join("oversized.jsonl");
        let mut bytes = vec![b' '; MAX_REPORT_BYTES as usize + 1];
        bytes[0] = b'{';
        fs::write(&report_path, bytes).unwrap();
        assert!(Report::load(&report_path).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_owner_journal_without_touching_report_or_inputs() {
        let dir = test_dir("journal");
        let report_path = dir.join("report.jsonl");
        let source = dir.join("модель.glb");
        let candidate = dir.join("candidates/модель.glb");
        let other_source = dir.join("other.glb");
        let other_candidate = dir.join("candidates/other.glb");
        let journal = dir.join("review-journal.jsonl");
        let text = format!(
            "{}\n{}",
            line_with(
                "модель.glb",
                "candidates/модель.glb",
                "review",
                r#"["GEOMETRY"]"#,
                sample_visual()
            ),
            line_with(
                "other.glb",
                "candidates/other.glb",
                "review",
                r#"["TOPOLOGY_RISK"]"#,
                r#"{"renderer":null,"views":[],"worst_tile":null}"#
            )
        );
        fs::write(&report_path, &text).unwrap();
        fs::write(&source, b"source").unwrap();
        fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        fs::write(&candidate, b"candidate").unwrap();
        fs::write(&other_source, b"other-source").unwrap();
        fs::write(&other_candidate, b"other-candidate").unwrap();
        let report = Report::load(&report_path).unwrap();
        let row = &report.rows[0];
        assert!(append_verdict(&journal, &report, row, Verdict::Accepted).is_ok());
        assert!(append_verdict(&journal, &report, row, Verdict::Rejected).is_ok());
        assert_eq!(fs::read_to_string(&report_path).unwrap(), text);
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&candidate).unwrap(), b"candidate");
        assert_eq!(fs::read(&other_source).unwrap(), b"other-source");
        assert_eq!(fs::read(&other_candidate).unwrap(), b"other-candidate");
        let saved = fs::read_to_string(&journal).unwrap();
        let lines: Vec<_> = saved.lines().collect();
        assert_eq!(lines.len(), 2);
        let first = json::parse(lines[0]).unwrap();
        assert_eq!(first.get("schema").and_then(Json::as_i64), Some(1));
        assert_eq!(
            first.get("kind").and_then(Json::as_str),
            Some("owner_review")
        );
        assert_eq!(
            first.get("verdict").and_then(Json::as_str),
            Some("accepted")
        );
        assert_eq!(
            first.get("asset").and_then(Json::as_str),
            Some("модель.glb")
        );
        assert_eq!(first.get("report_schema").and_then(Json::as_i64), Some(1));
        let second = json::parse(lines[1]).unwrap();
        assert_eq!(
            second.get("verdict").and_then(Json::as_str),
            Some("rejected")
        );

        assert!(append_verdict(&report_path, &report, row, Verdict::Accepted).is_err());
        assert!(append_verdict(&source, &report, row, Verdict::Accepted).is_err());
        assert!(append_verdict(&candidate, &report, row, Verdict::Accepted).is_err());
        assert!(append_verdict(&other_source, &report, row, Verdict::Accepted).is_err());
        assert!(append_verdict(&other_candidate, &report, row, Verdict::Accepted).is_err());
        assert!(append_verdict(&dir, &report, row, Verdict::Accepted).is_err());

        let hard_report = dir.join("hard-report.jsonl");
        fs::hard_link(&report_path, &hard_report).unwrap();
        assert!(check_journal_path(&hard_report, &report).is_err());
        assert!(append_verdict(&hard_report, &report, row, Verdict::Accepted).is_err());
        assert_eq!(fs::read_to_string(&report_path).unwrap(), text);
        assert_eq!(fs::read_to_string(&hard_report).unwrap(), text);

        let hard_source = dir.join("hard-source.glb");
        fs::hard_link(&source, &hard_source).unwrap();
        assert!(append_verdict(&hard_source, &report, row, Verdict::Accepted).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&hard_source).unwrap(), b"source");

        let hard_other = dir.join("hard-other.glb");
        fs::hard_link(&other_candidate, &hard_other).unwrap();
        assert!(append_verdict(&hard_other, &report, row, Verdict::Accepted).is_err());
        assert_eq!(fs::read(&other_candidate).unwrap(), b"other-candidate");
        assert_eq!(fs::read(&hard_other).unwrap(), b"other-candidate");

        let ads = dir.join("new-journal.jsonl:stream");
        assert!(append_verdict(&ads, &report, row, Verdict::Accepted).is_err());
        assert!(!dir.join("new-journal.jsonl").exists());

        let missing_report_path = dir.join("missing-report.jsonl");
        let missing_text = line_with(
            "missing-journal.jsonl",
            "missing-candidate.glb",
            "review",
            "[]",
            r#"{"renderer":null,"views":[],"worst_tile":null}"#,
        );
        fs::write(&missing_report_path, &missing_text).unwrap();
        let missing_report = Report::load(&missing_report_path).unwrap();
        let missing_journal = dir.join("missing-journal.jsonl");
        assert!(append_verdict(
            &missing_journal,
            &missing_report,
            &missing_report.rows[0],
            Verdict::Accepted
        )
        .is_err());
        assert!(!missing_journal.exists());
        assert_eq!(
            fs::read_to_string(&missing_report_path).unwrap(),
            missing_text
        );

        let symlink_journal = dir.join("symlink-journal.jsonl");
        if std::os::windows::fs::symlink_file(&report_path, &symlink_journal).is_ok() {
            assert!(append_verdict(&symlink_journal, &report, row, Verdict::Accepted).is_err());
            assert_eq!(fs::read_to_string(&report_path).unwrap(), text);
        }
        assert_eq!(fs::read_to_string(&report_path).unwrap(), text);
        assert_eq!(fs::read(&source).unwrap(), b"source");
        assert_eq!(fs::read(&candidate).unwrap(), b"candidate");
        assert_eq!(fs::read(&other_source).unwrap(), b"other-source");
        assert_eq!(fs::read(&other_candidate).unwrap(), b"other-candidate");
        let _ = fs::remove_dir_all(&dir);
    }
}
