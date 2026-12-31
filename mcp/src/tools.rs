use crate::{
    json::Json,
    sheet::{self, Tile},
    Viewer, API_TIMEOUT,
};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Debug)]
pub struct ToolError(pub String);

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn err<T>(message: impl Into<String>) -> Result<T, ToolError> {
    Err(ToolError(message.into()))
}

const TOOL_TIMEOUT: i64 = 20_000;
const MAX_TOOL_TIMEOUT: i64 = 120_000;
const DEFAULT_RESOLUTION: &str = "low";
const DEFAULT_VIEWS: [&str; 6] = ["default", "front", "right", "back", "left", "top"];

const COMPARE_FIELDS: [&str; 11] = [
    "reference",
    "candidate",
    "framing",
    "views",
    "passes",
    "size",
    "tile_size",
    "depth_tolerance",
    "color_tolerance",
    "timeout_ms",
    "return_images",
];
const COMPARE_VIEW_FIELDS: [&str; 5] = ["yaw_deg", "pitch_deg", "zoom", "pan_x", "pan_y"];
const COMPARE_API_VERSION: i64 = 1;
const COMPARE_FORMAT_VERSION: i64 = 1;
const COMPARE_RENDER_VERSION: i64 = 1;
const COMPARE_HTTP_GRACE_MS: u64 = 10_000;
// Mirrors the /v1/compare request contract; capabilities cannot advertise
// per-view camera ranges.
const COMPARE_PITCH_MIN_DEG: f64 = -89.9;
const COMPARE_PITCH_MAX_DEG: f64 = 89.9;
const COMPARE_ZOOM_MIN: f64 = 0.03;
const COMPARE_ZOOM_MAX: f64 = 80.0;
const COMPARE_PAN_MAX: f64 = 10.0;
const COMPARE_DEPTH_TOLERANCE_MAX: f64 = 1_000_000.0;

pub fn has_tool(name: &str) -> bool {
    matches!(
        name,
        "viewer_status"
            | "get_model_info"
            | "list_models"
            | "open_model"
            | "step_model"
            | "set_camera"
            | "set_view"
            | "take_screenshot"
            | "render_views"
            | "scan_folder"
            | "contact_sheet"
            | "check_references"
            | "compare_models"
            | "close_viewer"
    )
}

pub fn call(viewer: &mut Viewer, name: &str, args: &Json) -> Result<Json, ToolError> {
    let result = match name {
        "viewer_status" | "get_model_info" => tool_viewer_status(viewer, args)?,
        "list_models" => tool_list_models(viewer, args)?,
        "open_model" => tool_open_model(viewer, args)?,
        "step_model" => tool_step_model(viewer, args)?,
        "set_camera" => tool_set_camera(viewer, args)?,
        "set_view" => tool_set_view(viewer, args)?,
        "take_screenshot" => tool_take_screenshot(viewer, args)?,
        "render_views" => tool_render_views(viewer, args)?,
        "scan_folder" => tool_scan_folder(viewer, args)?,
        "contact_sheet" => tool_contact_sheet(viewer, args)?,
        "check_references" => tool_check_references(viewer, args)?,
        "compare_models" => tool_compare_models(viewer, args)?,
        "close_viewer" => tool_close_viewer(viewer, args)?,
        _ => return err(format!("Unknown tool: {name}")),
    };
    Ok(result)
}

// --------------------------------------------------------------- JSON values
fn field<'a>(args: &'a Json, key: &str) -> Option<&'a Json> {
    match args.get(key) {
        None | Some(Json::Null) => None,
        value => value,
    }
}

fn expect_args(args: &Json) -> Result<&Json, ToolError> {
    if matches!(args, Json::Obj(_)) {
        Ok(args)
    } else {
        err("tool arguments must be a JSON object")
    }
}

fn get_int(
    args: &Json,
    key: &str,
    default: Option<i64>,
    minimum: Option<i64>,
    maximum: Option<i64>,
) -> Result<Option<i64>, ToolError> {
    let Some(value) = field(args, key) else {
        return Ok(default);
    };
    let Some(number) = value.as_i64() else {
        return err(format!("{key} must be an integer"));
    };
    if let Some(minimum) = minimum {
        if number < minimum {
            return err(format!("{key} must be at least {minimum}"));
        }
    }
    if let Some(maximum) = maximum {
        if number > maximum {
            return err(format!("{key} must be at most {maximum}"));
        }
    }
    Ok(Some(number))
}

fn get_bool(args: &Json, key: &str) -> Result<Option<bool>, ToolError> {
    let Some(value) = field(args, key) else {
        return Ok(None);
    };
    match value.as_bool() {
        Some(value) => Ok(Some(value)),
        None => err(format!("{key} must be true or false")),
    }
}

fn get_optional_str<'a>(args: &'a Json, key: &str) -> Result<Option<&'a str>, ToolError> {
    let Some(value) = field(args, key) else {
        return Ok(None);
    };
    match value.as_str() {
        Some(value) => Ok(Some(value)),
        None => err(format!("{key} must be a string")),
    }
}

fn get_required_str<'a>(args: &'a Json, key: &str) -> Result<&'a str, ToolError> {
    match get_optional_str(args, key)? {
        Some(value) if !value.trim().is_empty() => Ok(value),
        Some(_) => err(format!("{key} must not be empty")),
        None => err(format!("{key} is required")),
    }
}

fn get_number(args: &Json, key: &str) -> Result<Option<f64>, ToolError> {
    let Some(value) = field(args, key) else {
        return Ok(None);
    };
    match value.as_f64() {
        Some(number) if number.is_finite() => Ok(Some(number)),
        _ => err(format!("{key} must be a finite number")),
    }
}

fn timeout_arg(args: &Json) -> Result<u64, ToolError> {
    Ok(get_int(
        args,
        "timeout_ms",
        Some(TOOL_TIMEOUT),
        Some(100),
        Some(MAX_TOOL_TIMEOUT),
    )?
    .unwrap_or(TOOL_TIMEOUT) as u64)
}

fn normalize_preset(value: &str) -> Result<&'static str, ToolError> {
    let key = value.trim().to_ascii_lowercase().replace('-', "_");
    match key.as_str() {
        "default" | "iso" | "three_quarter" | "threequarter" => Ok("default"),
        "front" => Ok("front"),
        "back" => Ok("back"),
        "left" => Ok("left"),
        "right" => Ok("right"),
        "top" => Ok("top"),
        "bottom" => Ok("bottom"),
        _ => err(format!(
            "unknown preset {value:?}; use one of: default, front, back, left, right, top, bottom"
        )),
    }
}

fn camera_patch(args: &Json) -> Result<Vec<(String, Json)>, ToolError> {
    let mut patch = Vec::new();
    if let Some(value) = field(args, "preset") {
        let Some(name) = value.as_str() else {
            return err("preset must be one of: default, front, back, left, right, top, bottom");
        };
        patch.push(("preset".into(), Json::Str(normalize_preset(name)?.into())));
    }
    for key in ["yaw_deg", "pitch_deg", "zoom", "pan_x", "pan_y"] {
        if let Some(value) = get_number(args, key)? {
            if key == "zoom" && value <= 0.0 {
                return err("zoom must be greater than 0");
            }
            patch.push((key.into(), Json::Num(value)));
        }
    }
    if let Some(reset) = get_bool(args, "reset_camera")? {
        patch.push(("reset_camera".into(), Json::Bool(reset)));
    }
    Ok(patch)
}

// ------------------------------------------------------------------ screenshots
fn resolution_side(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "thumb" => Some(256),
        "low" => Some(512),
        "medium" => Some(768),
        "high" => Some(1024),
        _ => None,
    }
}

fn shot_size(args: &Json, max_side: u32) -> Result<(u32, u32, String), ToolError> {
    shot_size_with_default(args, max_side, DEFAULT_RESOLUTION)
}

fn shot_size_with_default(
    args: &Json,
    max_side: u32,
    default_resolution: &str,
) -> Result<(u32, u32, String), ToolError> {
    let mut resolution_key = default_resolution.to_owned();
    if let Some(value) = field(args, "resolution") {
        let Some(text) = value.as_str() else {
            return err("resolution must be one of: thumb, low, medium, high");
        };
        let key = text.trim().to_ascii_lowercase();
        if resolution_side(&key).is_none() {
            return err("resolution must be one of: thumb, low, medium, high");
        }
        resolution_key = key;
    }
    let width = get_int(args, "width", None, Some(16), Some(4096))?;
    let height = get_int(args, "height", None, Some(16), Some(4096))?;
    let (width, height, label) = if width.is_some() || height.is_some() {
        let width = width.or(height).unwrap_or(16) as u32;
        let height = height.or(Some(width as i64)).unwrap_or(16) as u32;
        (width, height, "custom".to_owned())
    } else {
        let side = resolution_side(&resolution_key).unwrap_or(512);
        (side, side, resolution_key)
    };
    if width > max_side || height > max_side {
        return err(format!(
            "requested {width}x{height} exceeds the MCP limit of {max_side}px per side. \
             Use resolution thumb/low/medium/high or smaller width/height; raise \
             STONEMESH_MCP_MAX_SIDE (up to 4096) only if a large image is truly needed."
        ));
    }
    if width as u64 * height as u64 > 16_777_216 {
        return err("screenshot is limited to 16777216 pixels");
    }
    Ok((width, height, label))
}

fn model_error(info: &Json) -> ToolError {
    ToolError(format!(
        "Current model failed to load: {}. State: {}",
        info.get("error")
            .and_then(Json::as_str)
            .unwrap_or("unknown error"),
        info.stringify()
    ))
}

fn require_loaded_model(info: &Json) -> Result<(), ToolError> {
    let state = info.get("state").and_then(Json::as_str).unwrap_or("");
    let has_model = info
        .get("model")
        .map(|model| !matches!(model, Json::Null))
        .unwrap_or(false);
    if state == "ready" && has_model {
        return Ok(());
    }
    if state == "error" {
        return Err(model_error(info));
    }
    err(format!(
        "No model is loaded in StoneMesh Viewer. Call open_model(path) first. \
         Current state: {}",
        info.stringify()
    ))
}

fn wait_after_change(viewer: &Viewer, info: Json, timeout_ms: u64) -> Result<Json, ToolError> {
    let info = if info.get("state").and_then(Json::as_str) == Some("loading") {
        viewer.wait_for_loaded(timeout_ms)?
    } else {
        info
    };
    if info.get("state").and_then(Json::as_str) == Some("error") {
        return Err(model_error(&info));
    }
    Ok(info)
}

// ---------------------------------------------------------------------- paths
fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            return PathBuf::from(home);
        }
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn absolute_path(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        std::path::absolute(&path).unwrap_or_else(|_| {
            env::current_dir()
                .map(|cwd| cwd.join(&path))
                .unwrap_or(path)
        })
    }
}

fn resolve_existing(raw: &str, what: &str) -> Result<PathBuf, ToolError> {
    let path = absolute_path(expand_tilde(raw));
    if !path.exists() {
        return err(format!("{what} not found: {}", path.display()));
    }
    Ok(path)
}

fn resolve_output(raw: &str) -> PathBuf {
    absolute_path(expand_tilde(raw))
}

fn write_output(path: &Path, data: &[u8]) -> Result<String, ToolError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|error| {
            ToolError(format!("could not create {}: {error}", parent.display()))
        })?;
    }
    fs::write(path, data)
        .map_err(|error| ToolError(format!("could not write {}: {error}", path.display())))?;
    Ok(path.to_string_lossy().into_owned())
}

fn supported_model(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("obj" | "fbx" | "glb" | "gltf")
    )
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn sanitize_invalid(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (ch as u32) < 0x20
            {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

fn safe_filename_part(text: &str) -> String {
    let cleaned: String = sanitize_invalid(text)
        .trim_matches(|ch| ch == ' ' || ch == '.' || ch == '_')
        .chars()
        .take(80)
        .collect();
    if cleaned.is_empty() {
        "view".into()
    } else {
        cleaned
    }
}

fn sanitize_prefix(prefix: &str) -> String {
    sanitize_invalid(prefix)
        .trim_matches(|ch| ch == ' ' || ch == '.')
        .chars()
        .take(60)
        .collect()
}

// ---------------------------------------------------------------- content JSON
fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn text_item(text: &str) -> Json {
    Json::Obj(vec![
        ("type".into(), Json::Str("text".into())),
        ("text".into(), Json::Str(text.into())),
    ])
}

fn image_item(png: &[u8]) -> Json {
    Json::Obj(vec![
        ("type".into(), Json::Str("image".into())),
        ("data".into(), Json::Str(base64_encode(png))),
        ("mimeType".into(), Json::Str("image/png".into())),
    ])
}

pub fn text_result(value: &Json, is_error: bool) -> Json {
    let text = match value {
        Json::Str(text) => text.clone(),
        other => other.stringify_pretty(),
    };
    Json::Obj(vec![
        ("content".into(), Json::Arr(vec![text_item(&text)])),
        ("isError".into(), Json::Bool(is_error)),
    ])
}

fn content_result(text: &str, images: &[Option<Vec<u8>>]) -> Json {
    let mut content = vec![text_item(text)];
    for image in images {
        if let Some(png) = image {
            content.push(image_item(png));
        }
    }
    Json::Obj(vec![
        ("content".into(), Json::Arr(content)),
        ("isError".into(), Json::Bool(false)),
    ])
}

// ----------------------------------------------------------------------- tools
fn tool_viewer_status(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    viewer.ensure_started()?;
    let info = viewer.get_info()?;
    Ok(text_result(&info, false))
}

fn tool_list_models(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let folder_raw = get_optional_str(args, "folder")?
        .map(str::trim)
        .filter(|value| !value.is_empty());
    viewer.ensure_started()?;
    let result = if let Some(raw) = folder_raw {
        let folder = resolve_existing(raw, "folder")?;
        if !folder.is_dir() {
            return err(format!("folder is not a directory: {}", folder.display()));
        }
        let query = format!(
            "/v1/models?dir={}",
            percent_encode(&folder.to_string_lossy())
        );
        viewer.api_json("GET", &query, None)?
    } else {
        match viewer.api_json("GET", "/v1/models", None) {
            Ok(value) => value,
            Err(error) if error.0.contains("no folder is open") => {
                return err(
                    "No folder is open in the viewer. Pass folder=<absolute directory path> \
                     or call open_model(path) first.",
                )
            }
            Err(error) => return Err(error),
        }
    };
    Ok(text_result(&result, false))
}

fn tool_open_model(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let raw = get_required_str(args, "path")?;
    let timeout_ms = timeout_arg(args)?;
    let path = resolve_existing(raw, "path")?;
    if !path.is_dir() && !supported_model(&path) {
        return err(format!(
            "unsupported file type: {}. Supported models: OBJ, FBX, GLB, glTF.",
            path.display()
        ));
    }
    viewer.ensure_started()?;
    let body = Json::Obj(vec![(
        "path".into(),
        Json::Str(path.to_string_lossy().into_owned()),
    )]);
    let info = viewer.api_json("POST", "/v1/open", Some(&body))?;
    let info = wait_after_change(viewer, info, timeout_ms)?;
    Ok(text_result(&info, false))
}

fn tool_step_model(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let delta = get_int(args, "delta", Some(1), Some(-100_000), Some(100_000))?.unwrap_or(1);
    let timeout_ms = timeout_arg(args)?;
    viewer.ensure_started()?;
    let body = Json::Obj(vec![("delta".into(), Json::Num(delta as f64))]);
    let info = viewer.api_json("POST", "/v1/step", Some(&body))?;
    let info = wait_after_change(viewer, info, timeout_ms)?;
    Ok(text_result(&info, false))
}

fn tool_set_camera(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let patch = camera_patch(args)?;
    viewer.ensure_started()?;
    let info = viewer.api_json("POST", "/v1/camera", Some(&Json::Obj(patch)))?;
    Ok(text_result(&info, false))
}

fn tool_set_view(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let mut body = Vec::new();
    if let Some(textures) = get_bool(args, "textures")? {
        body.push(("textures".into(), Json::Bool(textures)));
    }
    if let Some(edges) = get_bool(args, "edges")? {
        body.push(("edges".into(), Json::Bool(edges)));
    }
    viewer.ensure_started()?;
    let info = viewer.api_json("POST", "/v1/view", Some(&Json::Obj(body)))?;
    Ok(text_result(&info, false))
}

fn tool_take_screenshot(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let (width, height, resolution) = shot_size(args, viewer.max_side)?;
    let camera = camera_patch(args)?;
    let textures = get_bool(args, "textures")?;
    let edges = get_bool(args, "edges")?;
    let output_path = get_optional_str(args, "output_path")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(resolve_output);
    let return_image = get_bool(args, "return_image")?.unwrap_or(true);
    if !return_image && output_path.is_none() {
        return err("return_image=false requires output_path so the PNG is saved somewhere");
    }
    let timeout_ms = timeout_arg(args)?;

    viewer.ensure_started()?;
    let info = viewer.wait_for_loaded(timeout_ms)?;
    require_loaded_model(&info)?;

    let mut fields = vec![
        ("width".into(), Json::Num(width as f64)),
        ("height".into(), Json::Num(height as f64)),
    ];
    fields.extend(camera);
    if let Some(textures) = textures {
        fields.push(("textures".into(), Json::Bool(textures)));
    }
    if let Some(edges) = edges {
        fields.push(("edges".into(), Json::Bool(edges)));
    }
    let png = viewer.api_png(&Json::Obj(fields))?;
    let saved = match &output_path {
        Some(path) => Json::Str(write_output(path, &png)?),
        None => Json::Null,
    };
    let info_after = viewer.get_info()?;
    let view_flags = info_after.get("view");
    let effective_textures = textures.or_else(|| {
        view_flags
            .and_then(|view| view.get("textures"))
            .and_then(Json::as_bool)
    });
    let effective_edges = edges.or_else(|| {
        view_flags
            .and_then(|view| view.get("edges"))
            .and_then(Json::as_bool)
    });
    let meta = Json::Obj(vec![
        ("saved".into(), saved),
        ("resolution".into(), Json::Str(resolution)),
        ("width".into(), Json::Num(width as f64)),
        ("height".into(), Json::Num(height as f64)),
        ("bytes".into(), Json::Num(png.len() as f64)),
        (
            "pixels".into(),
            Json::Num((width as u64 * height as u64) as f64),
        ),
        (
            "shot".into(),
            Json::Obj(vec![
                (
                    "textures".into(),
                    effective_textures.map(Json::Bool).unwrap_or(Json::Null),
                ),
                (
                    "edges".into(),
                    effective_edges.map(Json::Bool).unwrap_or(Json::Null),
                ),
            ]),
        ),
        (
            "camera".into(),
            info_after.get("camera").cloned().unwrap_or(Json::Null),
        ),
        ("included_in_context".into(), Json::Bool(return_image)),
        ("info".into(), info_after),
    ]);
    Ok(content_result(
        &meta.stringify_pretty(),
        &[return_image.then_some(png)],
    ))
}

struct ViewItem {
    name: String,
    spec: Json,
}

fn parse_views(args: &Json) -> Result<Vec<ViewItem>, ToolError> {
    let raw = match field(args, "views") {
        Some(value) => value.clone(),
        None => Json::Arr(
            DEFAULT_VIEWS
                .iter()
                .map(|preset| Json::Str((*preset).into()))
                .collect(),
        ),
    };
    let items = match raw {
        Json::Arr(items) => items,
        Json::Str(preset) => vec![Json::Str(preset)],
        _ => return err("views must be a non-empty array of presets or view objects"),
    };
    if items.is_empty() {
        return err("views must be a non-empty array of presets or view objects");
    }
    if items.len() > 12 {
        return err("views is limited to 12 items per render_views call");
    }
    let mut views = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        match item {
            Json::Str(value) => {
                let preset = normalize_preset(value)?;
                let name = value.trim().to_ascii_lowercase().replace('-', "_");
                views.push(ViewItem {
                    name,
                    spec: Json::Obj(vec![("preset".into(), Json::Str(preset.into()))]),
                });
            }
            Json::Obj(fields) => {
                if let Some(preset) = field(item, "preset") {
                    let Some(name) = preset.as_str() else {
                        return err(format!(
                            "unknown preset; use one of: {}",
                            crate::tools::PRESET_LIST
                        ));
                    };
                    normalize_preset(name)?;
                }
                let explicit_name = match field(item, "name") {
                    None => None,
                    Some(value) => match value.as_str() {
                        Some(name) if !name.trim().is_empty() => Some(name.trim().to_owned()),
                        _ => return err("view name must be a non-empty string"),
                    },
                };
                get_bool(item, "textures")?;
                get_bool(item, "edges")?;
                get_int(item, "width", None, Some(16), Some(4096))?;
                get_int(item, "height", None, Some(16), Some(4096))?;
                if let Some(resolution) = field(item, "resolution") {
                    let Some(text) = resolution.as_str() else {
                        return err("view resolution must be one of: thumb, low, medium, high");
                    };
                    if resolution_side(text).is_none() {
                        return err("view resolution must be one of: thumb, low, medium, high");
                    }
                }
                let preset_name = field(item, "preset")
                    .and_then(Json::as_str)
                    .map(normalize_preset)
                    .transpose()?
                    .map(str::to_owned);
                let name = explicit_name
                    .or(preset_name)
                    .unwrap_or_else(|| format!("view_{}", index + 1));
                let spec_fields = fields
                    .iter()
                    .filter(|(key, _)| key != "name")
                    .cloned()
                    .collect();
                views.push(ViewItem {
                    name,
                    spec: Json::Obj(spec_fields),
                });
            }
            _ => return err("each view must be a preset string or an object"),
        }
    }
    Ok(views)
}

const PRESET_LIST: &str =
    "default, front, back, left, right, top, bottom (aliases: iso, three_quarter)";

fn tool_render_views(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let views = parse_views(args)?;
    let (base_width, base_height, base_resolution) = shot_size(args, viewer.max_side)?;
    let top_textures = get_bool(args, "textures")?;
    let top_edges = get_bool(args, "edges")?;
    let output_dir = get_optional_str(args, "output_dir")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(resolve_output);
    let prefix_raw = get_optional_str(args, "prefix")?.unwrap_or("view_");
    let prefix = sanitize_prefix(prefix_raw);
    let return_images = get_bool(args, "return_images")?.unwrap_or(true);
    if !return_images && output_dir.is_none() {
        return err(
            "return_images=false requires output_dir so the screenshots are saved somewhere",
        );
    }
    let timeout_ms = timeout_arg(args)?;

    viewer.ensure_started()?;
    let info = viewer.wait_for_loaded(timeout_ms)?;
    require_loaded_model(&info)?;

    let mut results: Vec<Json> = Vec::new();
    let mut images: Vec<Option<Vec<u8>>> = Vec::new();
    let mut used_names: Vec<String> = Vec::new();
    let mut final_info = info;

    for (index, view) in views.iter().enumerate() {
        let outcome: Result<(Json, Option<Vec<u8>>), ToolError> = (|| {
            let spec = &view.spec;
            let has_own_size = ["width", "height", "resolution"]
                .iter()
                .any(|key| field(spec, key).is_some());
            let (width, height, resolution) = if has_own_size {
                shot_size(spec, viewer.max_side)?
            } else {
                (base_width, base_height, base_resolution.clone())
            };
            let textures = match get_bool(spec, "textures")? {
                Some(value) => Some(value),
                None => top_textures,
            };
            let edges = match get_bool(spec, "edges")? {
                Some(value) => Some(value),
                None => top_edges,
            };
            let camera = camera_patch(spec)?;
            let mut fields = vec![
                ("width".into(), Json::Num(width as f64)),
                ("height".into(), Json::Num(height as f64)),
            ];
            fields.extend(camera);
            if let Some(textures) = textures {
                fields.push(("textures".into(), Json::Bool(textures)));
            }
            if let Some(edges) = edges {
                fields.push(("edges".into(), Json::Bool(edges)));
            }
            let png = viewer.api_png(&Json::Obj(fields))?;
            let mut saved = Json::Null;
            if let Some(dir) = &output_dir {
                let raw_stem = format!("{}{}", prefix, safe_filename_part(&view.name));
                let base_stem = safe_filename_part(&raw_stem);
                let mut candidate = base_stem.clone();
                let mut suffix = 2;
                while used_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&candidate))
                {
                    candidate = format!("{base_stem}_{suffix}");
                    suffix += 1;
                }
                used_names.push(candidate.to_ascii_lowercase());
                let path = dir.join(format!("{candidate}.png"));
                saved = Json::Str(write_output(&path, &png)?);
            }
            let updated = viewer.get_info()?;
            let view_flags = updated.get("view");
            let effective_textures = textures.or_else(|| {
                view_flags
                    .and_then(|flags| flags.get("textures"))
                    .and_then(Json::as_bool)
            });
            let effective_edges = edges.or_else(|| {
                view_flags
                    .and_then(|flags| flags.get("edges"))
                    .and_then(Json::as_bool)
            });
            let meta = Json::Obj(vec![
                ("name".into(), Json::Str(view.name.clone())),
                ("saved".into(), saved),
                ("resolution".into(), Json::Str(resolution)),
                ("width".into(), Json::Num(width as f64)),
                ("height".into(), Json::Num(height as f64)),
                ("bytes".into(), Json::Num(png.len() as f64)),
                (
                    "pixels".into(),
                    Json::Num((width as u64 * height as u64) as f64),
                ),
                (
                    "shot".into(),
                    Json::Obj(vec![
                        (
                            "textures".into(),
                            effective_textures.map(Json::Bool).unwrap_or(Json::Null),
                        ),
                        (
                            "edges".into(),
                            effective_edges.map(Json::Bool).unwrap_or(Json::Null),
                        ),
                    ]),
                ),
                (
                    "camera".into(),
                    updated.get("camera").cloned().unwrap_or(Json::Null),
                ),
            ]);
            final_info = updated;
            Ok((meta, return_images.then_some(png)))
        })();
        match outcome {
            Ok((meta, image)) => {
                results.push(meta);
                images.push(image);
            }
            Err(error) => {
                return Err(ToolError(format!(
                    "render_views failed at view {} ({:?}) after {} rendered view(s): {}",
                    index + 1,
                    view.name,
                    results.len(),
                    error.0
                )))
            }
        }
    }

    let meta = Json::Obj(vec![
        ("count".into(), Json::Num(results.len() as f64)),
        ("views".into(), Json::Arr(results)),
        ("images_included".into(), Json::Bool(return_images)),
        ("info".into(), final_info),
    ]);
    Ok(content_result(&meta.stringify_pretty(), &images))
}

fn collect_folder_files(
    viewer: &Viewer,
    folder: &Path,
    recursive: bool,
) -> Result<Vec<PathBuf>, ToolError> {
    fn walk(
        viewer: &Viewer,
        dir: &Path,
        recursive: bool,
        depth: usize,
        visited: &mut HashSet<String>,
        files: &mut Vec<PathBuf>,
    ) -> Result<(), ToolError> {
        if depth > 32 {
            return Ok(());
        }
        let key = fs::canonicalize(dir)
            .unwrap_or_else(|_| dir.to_path_buf())
            .to_string_lossy()
            .to_lowercase();
        if !visited.insert(key) {
            return Ok(());
        }
        let query = format!(
            "/v1/models?dir={}",
            percent_encode(&dir.to_string_lossy())
        );
        let listing = viewer.api_json("GET", &query, None)?;
        if let Some(Json::Arr(items)) = listing.get("files") {
            for item in items {
                if let Some(path) = item.get("path").and_then(Json::as_str) {
                    files.push(PathBuf::from(path));
                }
            }
        }
        if recursive {
            let dirs: Vec<PathBuf> = match listing.get("directories") {
                Some(Json::Arr(items)) => items
                    .iter()
                    .filter_map(|item| {
                        item.get("path")
                            .and_then(Json::as_str)
                            .map(PathBuf::from)
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for sub in dirs {
                walk(viewer, &sub, true, depth + 1, visited, files)?;
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    walk(viewer, folder, recursive, 0, &mut visited, &mut files)?;
    Ok(files)
}

fn open_for_batch(viewer: &Viewer, path: &Path, timeout_ms: u64) -> Result<Json, String> {
    let body = Json::Obj(vec![(
        "path".into(),
        Json::Str(path.to_string_lossy().into_owned()),
    )]);
    let info = viewer
        .api_json("POST", "/v1/open", Some(&body))
        .map_err(|error| error.0)?;
    let info = if info.get("state").and_then(Json::as_str) == Some("loading") {
        viewer
            .wait_for_loaded(timeout_ms)
            .map_err(|error| error.0)?
    } else {
        info
    };
    match info.get("state").and_then(Json::as_str) {
        Some("ready") => Ok(info),
        Some("error") => Err(format!(
            "model failed to load: {}",
            info.get("error")
                .and_then(Json::as_str)
                .unwrap_or("unknown error")
        )),
        Some(other) => Err(format!("unexpected viewer state: {other}")),
        None => Err("viewer returned no state".into()),
    }
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn scan_entry(path: &Path, info: &Json) -> Json {
    let file = info.get("file");
    let model = info.get("model");
    let name = file
        .and_then(|file| file.get("name"))
        .and_then(Json::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| file_name_of(path));
    let format = file
        .and_then(|file| file.get("format"))
        .and_then(Json::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| {
            path.extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase()
        });
    let size_bytes = file
        .and_then(|file| file.get("size_bytes"))
        .cloned()
        .or_else(|| {
            fs::metadata(path)
                .ok()
                .map(|meta| Json::Num(meta.len() as f64))
        })
        .unwrap_or(Json::Num(0.0));
    let content_hash = model
        .and_then(|model| model.get("content_hash"))
        .cloned()
        .unwrap_or(Json::Null);
    Json::Obj(vec![
        ("ok".into(), Json::Bool(true)),
        ("name".into(), Json::Str(name)),
        (
            "path".into(),
            Json::Str(path.to_string_lossy().into_owned()),
        ),
        ("format".into(), Json::Str(format)),
        ("size_bytes".into(), size_bytes),
        ("content_hash".into(), content_hash),
        (
            "model".into(),
            model.cloned().unwrap_or(Json::Null),
        ),
    ])
}

fn failure_entry(path: &Path, error: &str) -> Json {
    Json::Obj(vec![
        ("ok".into(), Json::Bool(false)),
        ("name".into(), Json::Str(file_name_of(path))),
        (
            "path".into(),
            Json::Str(path.to_string_lossy().into_owned()),
        ),
        ("error".into(), Json::Str(error.into())),
    ])
}

fn tool_scan_folder(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let raw = get_required_str(args, "folder")?;
    let folder = resolve_existing(raw, "folder")?;
    if !folder.is_dir() {
        return err(format!("folder is not a directory: {}", folder.display()));
    }
    let recursive = get_bool(args, "recursive")?.unwrap_or(false);
    let timeout_ms = timeout_arg(args)?;
    viewer.ensure_started()?;
    let files = collect_folder_files(viewer, &folder, recursive)?;
    let mut models = Vec::new();
    let mut failures = Vec::new();
    let mut hashes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in &files {
        match open_for_batch(viewer, path, timeout_ms) {
            Ok(info) => {
                let entry = scan_entry(path, &info);
                if let Some(hash) = entry.get("content_hash").and_then(Json::as_str) {
                    hashes
                        .entry(hash.to_owned())
                        .or_default()
                        .push(path.to_string_lossy().into_owned());
                }
                models.push(entry);
            }
            Err(error) => failures.push(failure_entry(path, &error)),
        }
    }
    let duplicate_groups: Vec<Json> = hashes
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|(hash, files)| {
            Json::Obj(vec![
                ("hash".into(), Json::Str(hash)),
                (
                    "files".into(),
                    Json::Arr(files.into_iter().map(Json::Str).collect()),
                ),
            ])
        })
        .collect();
    let result = Json::Obj(vec![
        (
            "directory".into(),
            Json::Str(folder.to_string_lossy().into_owned()),
        ),
        ("recursive".into(), Json::Bool(recursive)),
        ("total".into(), Json::Num(files.len() as f64)),
        ("scanned".into(), Json::Num(models.len() as f64)),
        ("failed_count".into(), Json::Num(failures.len() as f64)),
        ("failures".into(), Json::Arr(failures)),
        ("models".into(), Json::Arr(models)),
        ("duplicate_groups".into(), Json::Arr(duplicate_groups)),
    ]);
    Ok(text_result(&result, false))
}

fn tool_contact_sheet(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let raw = get_required_str(args, "folder")?;
    let folder = resolve_existing(raw, "folder")?;
    if !folder.is_dir() {
        return err(format!("folder is not a directory: {}", folder.display()));
    }
    let recursive = get_bool(args, "recursive")?.unwrap_or(false);
    let (width, height, resolution) = shot_size_with_default(args, viewer.max_side, "thumb")?;
    let columns = get_int(args, "columns", Some(4), Some(1), Some(12))?.unwrap_or(4) as u32;
    let preset = match get_optional_str(args, "preset")? {
        Some(value) => normalize_preset(value)?,
        None => "default",
    };
    let textures = get_bool(args, "textures")?.unwrap_or(true);
    let edges = get_bool(args, "edges")?.unwrap_or(false);
    let output_path = get_optional_str(args, "output_path")?
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(resolve_output);
    let return_image = get_bool(args, "return_image")?.unwrap_or(true);
    if !return_image && output_path.is_none() {
        return err("return_image=false requires output_path so the sheet is saved somewhere");
    }
    let max_models = get_int(args, "max_models", Some(64), Some(1), Some(256))?.unwrap_or(64) as usize;
    let timeout_ms = timeout_arg(args)?;

    viewer.ensure_started()?;
    let files = collect_folder_files(viewer, &folder, recursive)?;
    if files.is_empty() {
        return err(format!(
            "folder has no supported models: {}",
            folder.display()
        ));
    }
    let total_files = files.len();
    let files: Vec<PathBuf> = files.into_iter().take(max_models).collect();
    let skipped = total_files - files.len();
    let mut tiles = Vec::with_capacity(files.len());
    let mut entries = Vec::with_capacity(files.len());
    let mut failures = Vec::new();

    for path in &files {
        let name = file_name_of(path);
        let outcome: Result<(Vec<u8>, Json), (String, Option<Json>)> = (|| {
            let info = open_for_batch(viewer, path, timeout_ms).map_err(|error| (error, None))?;
            let entry = scan_entry(path, &info);
            let body = Json::Obj(vec![
                ("width".into(), Json::Num(width as f64)),
                ("height".into(), Json::Num(height as f64)),
                ("preset".into(), Json::Str(preset.into())),
                ("textures".into(), Json::Bool(textures)),
                ("edges".into(), Json::Bool(edges)),
            ]);
            let png = viewer
                .api_png(&body)
                .map_err(|error| (format!("screenshot failed: {}", error.0), Some(entry.clone())))?;
            Ok((png, entry))
        })();
        match outcome {
            Ok((png, entry)) => {
                let model = entry.get("model");
                let number = |key: &str| {
                    model
                        .and_then(|model| model.get(key))
                        .and_then(Json::as_i64)
                        .unwrap_or(0)
                };
                tiles.push(Tile {
                    title: name,
                    subtitle: format!(
                        "{} faces | {} parts | {} verts",
                        number("faces"),
                        number("parts"),
                        number("vertices")
                    ),
                    png: Some(png),
                    error: None,
                });
                entries.push(entry);
            }
            Err((error, _)) => {
                tiles.push(Tile {
                    title: name,
                    subtitle: "failed to load or render".into(),
                    png: None,
                    error: Some(error.clone()),
                });
                failures.push(failure_entry(path, &error));
            }
        }
    }

    let options = sheet::Options {
        columns,
        tile_w: width,
        tile_h: height,
        label_h: 46,
        gap: 12,
        padding: 12,
    };
    let (sheet_w, sheet_h) = options.grid_size(tiles.len());
    let png = sheet::compose(&tiles, &options).map_err(ToolError)?;
    let saved = match &output_path {
        Some(path) => Json::Str(write_output(path, &png)?),
        None => Json::Null,
    };
    let meta = Json::Obj(vec![
        (
            "folder".into(),
            Json::Str(folder.to_string_lossy().into_owned()),
        ),
        ("recursive".into(), Json::Bool(recursive)),
        (
            "shot".into(),
            Json::Obj(vec![
                ("preset".into(), Json::Str(preset.into())),
                ("textures".into(), Json::Bool(textures)),
                ("edges".into(), Json::Bool(edges)),
            ]),
        ),
        (
            "tile".into(),
            Json::Obj(vec![
                ("resolution".into(), Json::Str(resolution)),
                ("width".into(), Json::Num(width as f64)),
                ("height".into(), Json::Num(height as f64)),
            ]),
        ),
        ("columns".into(), Json::Num(columns as f64)),
        ("count".into(), Json::Num(tiles.len() as f64)),
        ("skipped".into(), Json::Num(skipped as f64)),
        (
            "sheet".into(),
            Json::Obj(vec![
                ("width".into(), Json::Num(sheet_w as f64)),
                ("height".into(), Json::Num(sheet_h as f64)),
                ("bytes".into(), Json::Num(png.len() as f64)),
            ]),
        ),
        ("saved".into(), saved),
        ("included_in_context".into(), Json::Bool(return_image)),
        ("models".into(), Json::Arr(entries)),
        ("failed_count".into(), Json::Num(failures.len() as f64)),
        ("failures".into(), Json::Arr(failures)),
    ]);
    Ok(content_result(
        &meta.stringify_pretty(),
        &[return_image.then_some(png)],
    ))
}

fn tool_check_references(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let raw = get_required_str(args, "path")?;
    let path = resolve_existing(raw, "path")?;
    if !path.is_file() {
        return err(format!("path is not a file: {}", path.display()));
    }
    if !supported_model(&path) {
        return err(format!(
            "unsupported file type: {}. Supported models: OBJ, FBX, GLB, glTF.",
            path.display()
        ));
    }
    viewer.ensure_started()?;
    let body = Json::Obj(vec![(
        "path".into(),
        Json::Str(path.to_string_lossy().into_owned()),
    )]);
    let result = viewer.api_json("POST", "/v1/check_references", Some(&body))?;
    Ok(text_result(&result, false))
}

// ---------------------------------------------------------------- compare_models
#[derive(Debug)]
struct CompareCaps {
    supported_passes: Vec<String>,
    unsupported_passes: Vec<String>,
    size_min: i64,
    size_max: i64,
    size_default: i64,
    views_min: i64,
    views_max: i64,
    passes_max: i64,
    tile_size_min: i64,
    tile_size_max: i64,
    tile_size_default: i64,
    max_tiles: i64,
    color_tolerance_default: i64,
    color_tolerance_max: i64,
    depth_tolerance_default: f64,
    time_budget_ms_min: i64,
    time_budget_ms_max: i64,
    time_budget_ms_default: i64,
}

#[derive(Debug)]
struct CompareInput {
    reference: String,
    candidate: String,
    framing: String,
    views: Option<Vec<Json>>,
    passes: Option<Vec<String>>,
    size: Option<i64>,
    tile_size: Option<i64>,
    depth_tolerance: Option<f64>,
    color_tolerance: Option<i64>,
    timeout_ms: Option<i64>,
}

fn api_error_code(body: &Json) -> Option<&str> {
    body.get("error")
        .and_then(|error| error.get("code"))
        .and_then(Json::as_str)
}

fn is_busy_response(status: u16, body: &Json) -> bool {
    status == 503 || api_error_code(body) == Some("busy")
}

fn busy_error(body: &Json) -> ToolError {
    let message = body
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Json::as_str)
        .unwrap_or("viewer API is busy");
    ToolError(format!(
        "StoneMesh Viewer API is busy: {message}. Retry shortly."
    ))
}

fn api_error_response(status: u16, body: &Json, what: &str) -> ToolError {
    if let Some(error) = body.get("error") {
        let code = error
            .get("code")
            .and_then(Json::as_str)
            .unwrap_or("http_error");
        let message = error
            .get("message")
            .and_then(Json::as_str)
            .unwrap_or("no message");
        return ToolError(format!(
            "StoneMesh Viewer API {what} error: {message} (HTTP {status}, {code})"
        ));
    }
    ToolError(format!(
        "StoneMesh Viewer API returned a malformed {what} response (HTTP {status})"
    ))
}

fn cap_int(value: &Json, key: &str) -> Result<i64, ToolError> {
    value.get(key).and_then(Json::as_i64).ok_or_else(|| {
        ToolError(format!(
            "malformed or unsupported compare capabilities: missing integer limits.{key}"
        ))
    })
}

fn cap_num(value: &Json, key: &str) -> Result<f64, ToolError> {
    value
        .get(key)
        .and_then(Json::as_f64)
        .filter(|number| number.is_finite())
        .ok_or_else(|| {
            ToolError(format!(
                "malformed or unsupported compare capabilities: missing finite number limits.{key}"
            ))
        })
}

fn cap_string_list(value: &Json, context: &str) -> Result<Vec<String>, ToolError> {
    let Json::Arr(items) = value else {
        return err(format!(
            "malformed or unsupported compare capabilities: {context} must be an array"
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return err(format!(
                "malformed or unsupported compare capabilities: {context} entries must be strings"
            ));
        };
        let name = text.trim().to_ascii_lowercase();
        if name.is_empty() {
            return err(format!(
                "malformed or unsupported compare capabilities: {context} contains an empty name"
            ));
        }
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

fn check_cap_range(
    name: &str,
    minimum: i64,
    default: i64,
    maximum: i64,
    lower_bound: i64,
) -> Result<(), ToolError> {
    if minimum < lower_bound || maximum < minimum || !(minimum..=maximum).contains(&default) {
        return err(format!(
            "malformed compare capabilities: limits.{name} range is inconsistent"
        ));
    }
    Ok(())
}

fn parse_compare_capabilities(caps: &Json) -> Result<CompareCaps, ToolError> {
    if !matches!(caps, Json::Obj(_)) {
        return err("compare capabilities must be a JSON object");
    }
    if caps.get("app").and_then(Json::as_str) != Some("StoneMesh Viewer") {
        return err("unsupported compare capabilities: response is not from StoneMesh Viewer");
    }
    for (key, expected) in [
        ("api_version", COMPARE_API_VERSION),
        ("format_version", COMPARE_FORMAT_VERSION),
        ("render_version", COMPARE_RENDER_VERSION),
    ] {
        let Some(value) = caps.get(key).and_then(Json::as_i64) else {
            return err(format!(
                "malformed compare capabilities: missing integer {key}"
            ));
        };
        if value != expected {
            return err(format!(
                "unsupported compare capabilities: viewer reports {key}={value}; this MCP \
                 supports {key}={expected}. Update StoneMesh Viewer and StoneMeshMcp together."
            ));
        }
    }
    let compare_available = caps
        .get("compare_available")
        .and_then(Json::as_bool)
        .ok_or_else(|| {
            ToolError("malformed compare capabilities: missing boolean compare_available".into())
        })?;
    let compare_obj = caps.get("compare");
    if let Some(value) = compare_obj {
        if !matches!(value, Json::Obj(_)) {
            return err("malformed compare capabilities: compare must be an object");
        }
    }
    let compare_flag = compare_obj
        .and_then(|value| value.get("available"))
        .and_then(Json::as_bool);
    if !compare_available || compare_flag == Some(false) {
        let code = compare_obj
            .and_then(|value| value.get("unavailable_code"))
            .and_then(Json::as_str);
        let required = compare_obj
            .and_then(|value| value.get("required_mode"))
            .and_then(Json::as_str);
        if code == Some("headless_required") || required == Some("--headless") {
            return err(
                "compare_models requires StoneMesh Viewer in --headless mode. The attached \
                 visible viewer was left unchanged; start a headless viewer or let StoneMeshMcp \
                 auto-launch one, then retry.",
            );
        }
        return err(format!(
            "compare_models is not supported by this viewer: compare_available=false{}",
            code.map(|code| format!(" ({code})")).unwrap_or_default()
        ));
    }
    let framing = caps
        .get("framing")
        .ok_or_else(|| ToolError("malformed compare capabilities: missing framing".into()))?;
    let framing = cap_string_list(framing, "framing")?;
    if !framing.iter().any(|item| item == "reference") {
        return err("unsupported compare capabilities: framing 'reference' is not supported");
    }
    let supported_value = caps
        .get("supported_passes")
        .or_else(|| caps.get("passes"))
        .ok_or_else(|| {
            ToolError("malformed compare capabilities: missing supported_passes".into())
        })?;
    let supported_passes = cap_string_list(supported_value, "supported_passes")?;
    if supported_passes.is_empty() {
        return err("malformed compare capabilities: supported_passes is empty");
    }
    let unsupported_passes = match caps.get("unsupported_passes") {
        Some(value) if !matches!(value, Json::Null) => {
            cap_string_list(value, "unsupported_passes")?
        }
        _ => Vec::new(),
    };
    let limits = caps
        .get("limits")
        .filter(|value| matches!(value, Json::Obj(_)))
        .ok_or_else(|| ToolError("malformed compare capabilities: missing limits object".into()))?;
    let size_min = cap_int(limits, "size_min")?;
    let size_max = cap_int(limits, "size_max")?;
    let size_default = cap_int(limits, "size_default")?;
    check_cap_range("size", size_min, size_default, size_max, 1)?;
    let views_min = cap_int(limits, "views_min")?;
    let views_max = cap_int(limits, "views_max")?;
    if views_min < 1 || views_max < views_min {
        return err("malformed compare capabilities: limits.views range is inconsistent");
    }
    let passes_max = cap_int(limits, "passes_max")?;
    if passes_max < 1 {
        return err("malformed compare capabilities: limits.passes_max must be positive");
    }
    let tile_size_min = cap_int(limits, "tile_size_min")?;
    let tile_size_max = cap_int(limits, "tile_size_max")?;
    let tile_size_default = cap_int(limits, "tile_size_default")?;
    check_cap_range(
        "tile_size",
        tile_size_min,
        tile_size_default,
        tile_size_max,
        1,
    )?;
    let max_tiles = cap_int(limits, "max_tiles")?;
    if max_tiles < 1 {
        return err("malformed compare capabilities: limits.max_tiles must be positive");
    }
    let color_tolerance_default = cap_int(limits, "color_tolerance_default")?;
    let color_tolerance_max = cap_int(limits, "color_tolerance_max")?;
    check_cap_range(
        "color_tolerance",
        0,
        color_tolerance_default,
        color_tolerance_max,
        0,
    )?;
    let depth_tolerance_default = cap_num(limits, "depth_tolerance_default")?;
    if !(0.0..=COMPARE_DEPTH_TOLERANCE_MAX).contains(&depth_tolerance_default) {
        return err(
            "malformed compare capabilities: limits.depth_tolerance_default is out of range",
        );
    }
    let time_budget_ms_min = cap_int(limits, "time_budget_ms_min")?;
    let time_budget_ms_max = cap_int(limits, "time_budget_ms_max")?;
    let time_budget_ms_default = cap_int(limits, "time_budget_ms_default")?;
    check_cap_range(
        "time_budget_ms",
        time_budget_ms_min,
        time_budget_ms_default,
        time_budget_ms_max,
        1,
    )?;
    Ok(CompareCaps {
        supported_passes,
        unsupported_passes,
        size_min,
        size_max,
        size_default,
        views_min,
        views_max,
        passes_max,
        tile_size_min,
        tile_size_max,
        tile_size_default,
        max_tiles,
        color_tolerance_default,
        color_tolerance_max,
        depth_tolerance_default,
        time_budget_ms_min,
        time_budget_ms_max,
        time_budget_ms_default,
    })
}

fn parse_compare_views(args: &Json) -> Result<Option<Vec<Json>>, ToolError> {
    let Some(value) = field(args, "views") else {
        return Ok(None);
    };
    let Json::Arr(items) = value else {
        return err("views must be an array of camera objects");
    };
    if items.is_empty() {
        return err("views must contain at least one camera view");
    }
    let mut views = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Json::Obj(fields) = item else {
            return err(format!(
                "views[{index}] must be an object with yaw_deg, pitch_deg, zoom, pan_x, pan_y"
            ));
        };
        for (key, _) in fields {
            if !COMPARE_VIEW_FIELDS.contains(&key.as_str()) {
                return err(format!("unsupported views[{index}] field: {key}"));
            }
        }
        let mut normalized = Vec::new();
        for key in COMPARE_VIEW_FIELDS {
            let Some(value) = field(item, key) else {
                continue;
            };
            let Some(number) = value.as_f64().filter(|number| number.is_finite()) else {
                return err(format!("views[{index}].{key} must be a finite number"));
            };
            match key {
                "pitch_deg" if !(COMPARE_PITCH_MIN_DEG..=COMPARE_PITCH_MAX_DEG).contains(&number) => {
                    return err(format!(
                        "views[{index}].pitch_deg must be between {COMPARE_PITCH_MIN_DEG} and {COMPARE_PITCH_MAX_DEG}"
                    ))
                }
                "zoom" if !(COMPARE_ZOOM_MIN..=COMPARE_ZOOM_MAX).contains(&number) => {
                    return err(format!(
                        "views[{index}].zoom must be between {COMPARE_ZOOM_MIN} and {COMPARE_ZOOM_MAX}"
                    ))
                }
                "pan_x" | "pan_y" if !(-COMPARE_PAN_MAX..=COMPARE_PAN_MAX).contains(&number) => {
                    return err(format!(
                        "views[{index}].{key} must be between -{COMPARE_PAN_MAX} and {COMPARE_PAN_MAX}"
                    ))
                }
                _ => {}
            }
            normalized.push((key.to_owned(), Json::Num(number)));
        }
        views.push(Json::Obj(normalized));
    }
    Ok(Some(views))
}

fn parse_compare_passes(args: &Json) -> Result<Option<Vec<String>>, ToolError> {
    let Some(value) = field(args, "passes") else {
        return Ok(None);
    };
    let Json::Arr(items) = value else {
        return err("passes must be an array of pass names");
    };
    if items.is_empty() {
        return err("passes must be a non-empty array");
    }
    let mut passes = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return err("passes entries must be strings");
        };
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            return err("passes entries must be non-empty pass names");
        }
        passes.push(name);
    }
    Ok(Some(passes))
}

fn parse_compare_input(args: &Json) -> Result<CompareInput, ToolError> {
    expect_args(args)?;
    let Json::Obj(fields) = args else {
        unreachable!();
    };
    for (name, _) in fields {
        if !COMPARE_FIELDS.contains(&name.as_str()) {
            return err(format!("unsupported compare_models field: {name}"));
        }
    }
    let reference = get_required_str(args, "reference")?.to_owned();
    let candidate = get_required_str(args, "candidate")?.to_owned();
    let framing = match get_optional_str(args, "framing")? {
        Some(raw) => {
            let normalized = raw.trim().to_ascii_lowercase();
            if normalized != "reference" {
                return err(format!(
                    "unsupported framing: {raw} (only reference is supported)"
                ));
            }
            normalized
        }
        None => "reference".to_owned(),
    };
    let return_images = get_bool(args, "return_images")?.unwrap_or(false);
    if return_images {
        return err(
            "return_images=true is not supported: compare_models returns metrics only \
             (no PNG/images) and never writes files",
        );
    }
    let views = parse_compare_views(args)?;
    let passes = parse_compare_passes(args)?;
    let size = get_int(args, "size", None, None, None)?;
    let tile_size = get_int(args, "tile_size", None, None, None)?;
    let depth_tolerance = match get_number(args, "depth_tolerance")? {
        Some(value) if !(0.0..=COMPARE_DEPTH_TOLERANCE_MAX).contains(&value) => {
            return err(format!(
                "depth_tolerance must be between 0 and {COMPARE_DEPTH_TOLERANCE_MAX}"
            ))
        }
        Some(value) => Some(value),
        None => None,
    };
    let color_tolerance = get_int(args, "color_tolerance", None, None, None)?;
    let timeout_ms = get_int(args, "timeout_ms", None, None, None)?;
    Ok(CompareInput {
        reference,
        candidate,
        framing,
        views,
        passes,
        size,
        tile_size,
        depth_tolerance,
        color_tolerance,
        timeout_ms,
    })
}

fn build_compare_request(
    input: &CompareInput,
    reference: &str,
    candidate: &str,
    caps: &CompareCaps,
) -> Result<(Json, u64), ToolError> {
    let size = match input.size {
        Some(value) => {
            if !(caps.size_min..=caps.size_max).contains(&value) {
                return err(format!(
                    "size must be between {} and {} (viewer capabilities)",
                    caps.size_min, caps.size_max
                ));
            }
            value
        }
        None => caps.size_default,
    };
    let passes = match &input.passes {
        Some(passes) => {
            if passes.len() as i64 > caps.passes_max {
                return err(format!(
                    "passes is limited to {} items by viewer capabilities",
                    caps.passes_max
                ));
            }
            let mut selected: Vec<String> = Vec::new();
            for pass in passes {
                if !caps.supported_passes.iter().any(|item| item == pass) {
                    let mut message = format!(
                        "unsupported pass: {pass} (supported: {})",
                        caps.supported_passes.join(", ")
                    );
                    if !caps.unsupported_passes.is_empty() {
                        message.push_str(&format!(
                            "; unsupported passes: {}",
                            caps.unsupported_passes.join(", ")
                        ));
                    }
                    return err(message);
                }
                if !selected.iter().any(|existing| existing == pass) {
                    selected.push(pass.clone());
                }
            }
            selected
        }
        None => caps.supported_passes.clone(),
    };
    if passes.is_empty() {
        return err("no comparison passes are supported by the viewer");
    }
    let views = match &input.views {
        Some(views) => {
            let count = views.len() as i64;
            if !(caps.views_min..=caps.views_max).contains(&count) {
                return err(format!(
                    "views must contain between {} and {} camera views (viewer capabilities)",
                    caps.views_min, caps.views_max
                ));
            }
            Some(Json::Arr(views.clone()))
        }
        None => None,
    };
    let tile_size = match input.tile_size {
        Some(value) => {
            if !(caps.tile_size_min..=caps.tile_size_max).contains(&value) {
                return err(format!(
                    "tile_size must be between {} and {} (viewer capabilities)",
                    caps.tile_size_min, caps.tile_size_max
                ));
            }
            value
        }
        None => caps.tile_size_default,
    };
    let columns = (size - 1) / tile_size + 1;
    let tiles = columns
        .checked_mul(columns)
        .ok_or_else(|| ToolError("tile count overflow".into()))?;
    if tiles > caps.max_tiles {
        return err(format!(
            "tile count {tiles} exceeds viewer capabilities max_tiles {}",
            caps.max_tiles
        ));
    }
    let color_tolerance = match input.color_tolerance {
        Some(value) => {
            if !(0..=caps.color_tolerance_max).contains(&value) {
                return err(format!(
                    "color_tolerance must be between 0 and {} (viewer capabilities)",
                    caps.color_tolerance_max
                ));
            }
            value
        }
        None => caps.color_tolerance_default,
    };
    let depth_tolerance = match input.depth_tolerance {
        Some(value) => {
            if !(0.0..=COMPARE_DEPTH_TOLERANCE_MAX).contains(&value) {
                return err(format!(
                    "depth_tolerance must be between 0 and {COMPARE_DEPTH_TOLERANCE_MAX}"
                ));
            }
            value
        }
        None => caps.depth_tolerance_default,
    };
    let time_budget_ms = match input.timeout_ms {
        Some(value) => {
            if !(caps.time_budget_ms_min..=caps.time_budget_ms_max).contains(&value) {
                return err(format!(
                    "timeout_ms must be between {} and {} ms (viewer capabilities time_budget_ms)",
                    caps.time_budget_ms_min, caps.time_budget_ms_max
                ));
            }
            value
        }
        None => caps.time_budget_ms_default,
    };
    let mut fields = vec![
        ("reference".into(), Json::Str(reference.to_owned())),
        ("candidate".into(), Json::Str(candidate.to_owned())),
        ("framing".into(), Json::Str(input.framing.clone())),
        (
            "passes".into(),
            Json::Arr(passes.into_iter().map(Json::Str).collect()),
        ),
        ("size".into(), Json::Num(size as f64)),
        ("tile_size".into(), Json::Num(tile_size as f64)),
        ("depth_tolerance".into(), Json::Num(depth_tolerance)),
        ("color_tolerance".into(), Json::Num(color_tolerance as f64)),
        ("time_budget_ms".into(), Json::Num(time_budget_ms as f64)),
        ("return_images".into(), Json::Bool(false)),
    ];
    if let Some(views) = views {
        fields.push(("views".into(), views));
    }
    Ok((Json::Obj(fields), time_budget_ms as u64))
}

fn compare_capabilities(viewer: &mut Viewer) -> Result<CompareCaps, ToolError> {
    match viewer.api_json_status("GET", "/v1/capabilities", None, API_TIMEOUT) {
        Ok((200, body)) => parse_compare_capabilities(&body),
        Ok((status, body)) => {
            if is_busy_response(status, &body) {
                return Err(busy_error(&body));
            }
            if status == 404 && api_error_code(&body) == Some("not_found") {
                return err(
                    "This StoneMesh Viewer build does not support GET /v1/capabilities; \
                     compare_models requires a viewer build with headless compare support. \
                     Update StoneMesh Viewer and StoneMeshMcp together.",
                );
            }
            Err(api_error_response(status, &body, "capabilities"))
        }
        Err(error) => Err(error),
    }
}

fn check_compare_response_version(body: &Json, key: &str, expected: i64) -> Result<(), ToolError> {
    let Some(value) = body.get(key) else {
        return Ok(());
    };
    let Some(version) = value.as_i64() else {
        return err(format!(
            "malformed compare response: {key} must be an integer"
        ));
    };
    if version != expected {
        return err(format!(
            "unsupported compare response: {key}={version}; this MCP supports {key}={expected}"
        ));
    }
    Ok(())
}

fn check_compare_identity(
    body: &Json,
    key: &str,
    expected: &str,
    required: bool,
) -> Result<(), ToolError> {
    match body.get(key) {
        None | Some(Json::Null) => {
            if required {
                return err(format!(
                    "compare response is inconsistent: complete response is missing the {key} identity"
                ));
            }
            Ok(())
        }
        Some(Json::Obj(_)) => {
            let path = body
                .get(key)
                .and_then(|value| value.get("path"))
                .and_then(Json::as_str);
            if path != Some(expected) {
                return err(format!(
                    "compare response {key} path does not match the requested input: \
                     expected {expected}, got {}",
                    path.unwrap_or("<missing>")
                ));
            }
            Ok(())
        }
        Some(_) => err(format!(
            "malformed compare response: {key} identity must be an object or null"
        )),
    }
}

fn compare_response_result(
    status: u16,
    body: &Json,
    reference: &str,
    candidate: &str,
) -> Result<Json, ToolError> {
    if is_busy_response(status, body) {
        return Err(busy_error(body));
    }
    let Some(response_status) = body.get("status").and_then(Json::as_str) else {
        return Err(api_error_response(status, body, "compare"));
    };
    let app = body.get("app").and_then(Json::as_str);
    if app != Some("StoneMesh Viewer") {
        return err("malformed compare response: response is not from StoneMesh Viewer");
    }
    check_compare_response_version(body, "schema_version", COMPARE_FORMAT_VERSION)?;
    check_compare_response_version(body, "format_version", COMPARE_FORMAT_VERSION)?;
    check_compare_response_version(body, "render_version", COMPARE_RENDER_VERSION)?;
    check_compare_response_version(body, "api_version", COMPARE_API_VERSION)?;
    let ok = body
        .get("ok")
        .and_then(Json::as_bool)
        .ok_or_else(|| ToolError("malformed compare response: missing boolean ok".into()))?;
    match response_status {
        "complete" => {
            if !ok {
                return err("compare response is inconsistent: status complete but ok is false");
            }
            if status != 200 {
                return err(format!(
                    "compare response is inconsistent: status complete with HTTP {status}"
                ));
            }
        }
        "incomplete" | "cancelled" | "error" => {
            if ok {
                return err(format!(
                    "compare response is inconsistent: status {response_status} but ok is true; \
                     refusing false success"
                ));
            }
        }
        other => return err(format!("unsupported compare response status: {other}")),
    }
    if let Some(qa_status) = body.get("qa_status") {
        match response_status {
            "complete" => {
                if !matches!(qa_status, Json::Null) {
                    return err(
                        "compare response is inconsistent: complete response must not report QA_INCOMPLETE",
                    );
                }
            }
            "incomplete" | "cancelled" => {
                if qa_status.as_str() != Some("QA_INCOMPLETE") {
                    return err(format!(
                        "compare response is inconsistent: status {response_status} requires qa_status QA_INCOMPLETE"
                    ));
                }
            }
            _ => {}
        }
    }
    if let Some(return_images) = body.get("return_images") {
        match return_images.as_bool() {
            Some(false) => {}
            Some(true) => {
                return err(
                    "compare response reported return_images=true; compare_models is metrics-only and does not accept PNG/images",
                )
            }
            None => return err("malformed compare response: return_images must be a boolean"),
        }
    }
    if let Some(images) = body.get("images") {
        match images {
            Json::Arr(items) if items.is_empty() => {}
            Json::Arr(_) => {
                return err(
                    "compare response contains images; compare_models is metrics-only and does not accept PNG/images",
                )
            }
            _ => return err("malformed compare response: images must be an array"),
        }
    }
    if let Some(written) = body.get("written_files") {
        match written {
            Json::Arr(items) if items.is_empty() => {}
            Json::Arr(_) => {
                return err(
                    "compare response reports written files; compare_models does not write files by default",
                )
            }
            _ => return err("malformed compare response: written_files must be an array"),
        }
    }
    check_compare_identity(body, "reference", reference, response_status == "complete")?;
    check_compare_identity(body, "candidate", candidate, response_status == "complete")?;
    match body.get("views") {
        Some(Json::Arr(views)) => {
            if response_status == "complete" {
                if views.is_empty() {
                    return err(
                        "compare response is inconsistent: status complete but views is empty",
                    );
                }
                for (index, view) in views.iter().enumerate() {
                    if view.get("status").and_then(Json::as_str) != Some("complete")
                        || view.get("ok").and_then(Json::as_bool) != Some(true)
                    {
                        return err(format!(
                            "compare response is inconsistent: complete response has non-complete view {index}"
                        ));
                    }
                }
            }
        }
        None | Some(Json::Null) => {
            if response_status == "complete" {
                return err("compare response is inconsistent: status complete without views");
            }
        }
        Some(_) => return err("malformed compare response: views must be an array"),
    }
    Ok(text_result(body, response_status != "complete"))
}

fn tool_compare_models(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    let input = parse_compare_input(args)?;
    let reference_path = resolve_existing(&input.reference, "reference")?;
    if !reference_path.is_file() {
        return err(format!(
            "reference is not a file: {}",
            reference_path.display()
        ));
    }
    if !supported_model(&reference_path) {
        return err(format!(
            "unsupported file type: {}. Supported models: OBJ, FBX, GLB, glTF.",
            reference_path.display()
        ));
    }
    let candidate_path = resolve_existing(&input.candidate, "candidate")?;
    if !candidate_path.is_file() {
        return err(format!(
            "candidate is not a file: {}",
            candidate_path.display()
        ));
    }
    if !supported_model(&candidate_path) {
        return err(format!(
            "unsupported file type: {}. Supported models: OBJ, FBX, GLB, glTF.",
            candidate_path.display()
        ));
    }
    viewer.ensure_started()?;
    let caps = compare_capabilities(viewer)?;
    let reference = reference_path.to_string_lossy().into_owned();
    let candidate = candidate_path.to_string_lossy().into_owned();
    let (body, time_budget_ms) = build_compare_request(&input, &reference, &candidate, &caps)?;
    let timeout = Duration::from_millis(time_budget_ms.saturating_add(COMPARE_HTTP_GRACE_MS));
    let (status, response) = viewer.api_json_status("POST", "/v1/compare", Some(&body), timeout)?;
    compare_response_result(status, &response, &reference, &candidate)
}

fn tool_close_viewer(viewer: &mut Viewer, args: &Json) -> Result<Json, ToolError> {
    expect_args(args)?;
    let result = viewer.close_viewer()?;
    Ok(text_result(&result, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn json_of(text: &str) -> Json {
        json::parse(text).unwrap()
    }

    #[test]
    fn base64_encodes_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn screenshot_size_uses_low_res_defaults_and_guards() {
        let args = json_of("{}");
        assert_eq!(shot_size(&args, 2048).unwrap(), (512, 512, "low".into()));
        let args = json_of(r#"{"resolution":"thumb"}"#);
        assert_eq!(shot_size(&args, 2048).unwrap(), (256, 256, "thumb".into()));
        let args = json_of(r#"{"resolution":"medium","width":640}"#);
        assert_eq!(shot_size(&args, 2048).unwrap(), (640, 640, "custom".into()));
        let args = json_of(r#"{"width":1024}"#);
        assert_eq!(
            shot_size(&args, 2048).unwrap(),
            (1024, 1024, "custom".into())
        );
        let args = json_of(r#"{"width":2560,"height":1440}"#);
        assert!(shot_size(&args, 2048).is_err());
        let args = json_of(r#"{"resolution":"ultra"}"#);
        assert!(shot_size(&args, 2048).is_err());
    }

    #[test]
    fn camera_patch_validates_and_normalizes() {
        let args =
            json_of(r#"{"preset":"three-quarter","yaw_deg":90,"zoom":1.5,"reset_camera":true}"#);
        let patch = camera_patch(&args).unwrap();
        assert_eq!(patch.len(), 4);
        assert_eq!(patch[0].1, Json::Str("default".into()));
        let args = json_of(r#"{"zoom":0}"#);
        assert!(camera_patch(&args).is_err());
        let args = json_of(r#"{"yaw_deg":"top"}"#);
        assert!(camera_patch(&args).is_err());
        let args = json_of(r#"{"preset":"nope"}"#);
        assert!(camera_patch(&args).is_err());
    }

    #[test]
    fn filenames_are_sanitized_and_unique_parts_stay_readable() {
        assert_eq!(safe_filename_part("front"), "front");
        assert_eq!(safe_filename_part("../evil:name"), "evil_name");
        assert_eq!(safe_filename_part("   "), "view");
        assert_eq!(sanitize_prefix("view_"), "view_");
        assert_eq!(sanitize_prefix(" a/b "), "a_b");
    }

    #[test]
    fn contact_sheet_tile_size_defaults_to_thumb() {
        let args = json_of("{}");
        assert_eq!(
            shot_size_with_default(&args, 2048, "thumb").unwrap(),
            (256, 256, "thumb".into())
        );
        let args = json_of(r#"{"width":128}"#);
        assert_eq!(
            shot_size_with_default(&args, 2048, "thumb").unwrap(),
            (128, 128, "custom".into())
        );
    }

    #[test]
    fn scan_entries_and_failures_have_stable_shape() {
        let info = json_of(
            r#"{"file":{"name":"A.obj","format":"obj","size_bytes":12},"model":{"triangles":2,"content_hash":"fnv1a64:01"}}"#,
        );
        let entry = scan_entry(Path::new("C:\\models\\A.obj"), &info);
        assert_eq!(entry.get("ok").and_then(Json::as_bool), Some(true));
        assert_eq!(entry.get("name").and_then(Json::as_str), Some("A.obj"));
        assert_eq!(entry.get("format").and_then(Json::as_str), Some("obj"));
        assert_eq!(
            entry.get("content_hash").and_then(Json::as_str),
            Some("fnv1a64:01")
        );
        assert!(entry.get("model").is_some());
        let failed = failure_entry(Path::new("C:\\models\\Broken.fbx"), "bad header");
        assert_eq!(failed.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(
            failed.get("name").and_then(Json::as_str),
            Some("Broken.fbx")
        );
        assert_eq!(failed.get("error").and_then(Json::as_str), Some("bad header"));
    }

    #[test]
    fn view_arguments_accept_strings_and_objects() {
        let args = json_of(
            r#"{"views":["front",{"name":"hero","preset":"default","zoom":1.2},{"name":"side","yaw_deg":90,"resolution":"thumb"}]}"#,
        );
        let views = parse_views(&args).unwrap();
        assert_eq!(views.len(), 3);
        assert_eq!(views[0].name, "front");
        assert_eq!(views[1].name, "hero");
        assert_eq!(views[2].name, "side");
        let defaults = parse_views(&json_of("{}")).unwrap();
        assert_eq!(defaults.len(), 6);
        assert!(parse_views(&json_of(r#"{"views":[]}"#)).is_err());
        assert!(parse_views(&json_of(r#"{"views":["nope"]}"#)).is_err());
    }

    fn compare_capabilities_json() -> Json {
        json_of(
            r#"{
                "app": "StoneMesh Viewer",
                "version": "0.5.0",
                "api_version": 1,
                "format_version": 1,
                "render_version": 1,
                "coordinate_origin": "top_left",
                "framing": ["reference"],
                "passes": ["coverage", "depth", "base_color", "alpha"],
                "supported_passes": ["coverage", "depth", "base_color", "alpha"],
                "unsupported_passes": ["normals", "ids", "uv"],
                "compare_available": true,
                "compare_required_mode": "--headless",
                "compare": {
                    "endpoint": "/v1/compare",
                    "available": true,
                    "required_mode": "--headless",
                    "unavailable_code": "headless_required"
                },
                "features": {
                    "return_images_default": false,
                    "return_images_supported": false,
                    "images_returned": false,
                    "file_writes": false
                },
                "limits": {
                    "size_min": 16,
                    "size_max": 1024,
                    "size_default": 512,
                    "views_min": 1,
                    "views_max": 4,
                    "passes_max": 4,
                    "tile_size_min": 1,
                    "tile_size_max": 1024,
                    "tile_size_default": 32,
                    "max_tiles": 16384,
                    "depth_tolerance_default": 0,
                    "color_tolerance_default": 0,
                    "color_tolerance_max": 255,
                    "time_budget_ms_min": 100,
                    "time_budget_ms_default": 20000,
                    "time_budget_ms_max": 60000
                }
            }"#,
        )
    }

    fn complete_compare_body(reference: &str, candidate: &str) -> Json {
        json_of(&format!(
            r#"{{
                "schema_version": 1,
                "format_version": 1,
                "render_version": 1,
                "app": "StoneMesh Viewer",
                "version": "0.5.0",
                "api_version": 1,
                "status": "complete",
                "ok": true,
                "qa_status": null,
                "timed_out": false,
                "error": null,
                "reference": {{"path": {}, "format": "glb", "size_bytes": 1, "content_hash": "fnv1a64:01"}},
                "candidate": {{"path": {}, "format": "glb", "size_bytes": 1, "content_hash": "fnv1a64:01"}},
                "framing": "reference",
                "passes": ["coverage"],
                "size": 512,
                "return_images": false,
                "images": [],
                "written_files": [],
                "views": [{{"index": 0, "status": "complete", "ok": true}}]
            }}"#,
            Json::Str(reference.to_owned()).stringify(),
            Json::Str(candidate.to_owned()).stringify()
        ))
    }

    #[test]
    fn compare_input_validation_rejects_unbounded_and_unsupported_arguments() {
        let base = r#""reference":"D:\\ref.glb","candidate":"D:\\cand.glb""#;
        for (extra, expected) in [
            (r#","return_images":true"#, "return_images=true"),
            (r#","framing":"combined""#, "unsupported framing"),
            (
                r#","output_path":"D:\\out.png""#,
                "unsupported compare_models field",
            ),
            (r#","views":[{"pitch_deg":90}]"#, "pitch_deg"),
            (r#","views":[{"unknown":1}]"#, "unsupported views[0] field"),
            (r#","views":[]"#, "at least one camera view"),
            (r#","passes":[]"#, "non-empty array"),
            (r#","depth_tolerance":-1"#, "depth_tolerance"),
            (r#","size":"big""#, "size must be an integer"),
        ] {
            let args = json_of(&format!("{{{base}{extra}}}"));
            let error = parse_compare_input(&args).unwrap_err();
            assert!(
                error.0.contains(expected),
                "expected {expected:?} in {:?}",
                error.0
            );
        }
        for bad in [
            r#"{"reference":"D:\\ref.glb"}"#,
            r#"{"reference":"","candidate":"D:\\cand.glb"}"#,
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","views":["front"]}"#,
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","passes":[1]}"#,
        ] {
            assert!(
                parse_compare_input(&json_of(bad)).is_err(),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn compare_request_uses_capability_limits_defaults_and_timeout() {
        let caps = parse_compare_capabilities(&compare_capabilities_json()).unwrap();
        let input = parse_compare_input(&json_of(
            r#"{
                "reference": "D:\\ref.glb",
                "candidate": "D:\\cand.glb",
                "views": [{"yaw_deg": -144, "pitch_deg": 23, "zoom": 1.27}],
                "passes": ["coverage", "depth"],
                "size": 256,
                "color_tolerance": 4,
                "depth_tolerance": 0.01,
                "timeout_ms": 1500
            }"#,
        ))
        .unwrap();
        let (body, budget) =
            build_compare_request(&input, r"D:\ref.glb", r"D:\cand.glb", &caps).unwrap();
        assert_eq!(budget, 1500);
        assert_eq!(
            body.get("return_images").and_then(Json::as_bool),
            Some(false)
        );
        assert_eq!(body.get("size").and_then(Json::as_i64), Some(256));
        assert_eq!(body.get("tile_size").and_then(Json::as_i64), Some(32));
        assert_eq!(
            body.get("time_budget_ms").and_then(Json::as_i64),
            Some(1500)
        );
        assert_eq!(body.get("color_tolerance").and_then(Json::as_i64), Some(4));
        assert_eq!(
            body.get("framing").and_then(Json::as_str),
            Some("reference")
        );
        if let Some(Json::Arr(passes)) = body.get("passes") {
            assert_eq!(passes.len(), 2);
        } else {
            panic!("passes must be an array");
        }
        let defaults = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb"}"#,
        ))
        .unwrap();
        let (default_body, default_budget) =
            build_compare_request(&defaults, r"D:\ref.glb", r"D:\cand.glb", &caps).unwrap();
        assert_eq!(default_budget, 20_000);
        assert_eq!(default_body.get("size").and_then(Json::as_i64), Some(512));
        assert_eq!(
            default_body.get("time_budget_ms").and_then(Json::as_i64),
            Some(20_000)
        );
        if let Some(Json::Arr(passes)) = default_body.get("passes") {
            assert_eq!(passes.len(), 4);
        } else {
            panic!("passes must be an array");
        }
        let with_bad_pass = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","passes":["normals"]}"#,
        ))
        .unwrap();
        let error = build_compare_request(&with_bad_pass, r"D:\ref.glb", r"D:\cand.glb", &caps)
            .unwrap_err();
        assert!(error.0.contains("unsupported pass: normals"));
        assert!(error.0.contains("coverage"));
        let too_big = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","size":2048}"#,
        ))
        .unwrap();
        assert!(build_compare_request(&too_big, r"D:\ref.glb", r"D:\cand.glb", &caps).is_err());
        let too_small_tiles = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","size":512,"tile_size":1}"#,
        ))
        .unwrap();
        let error = build_compare_request(&too_small_tiles, r"D:\ref.glb", r"D:\cand.glb", &caps)
            .unwrap_err();
        assert!(error.0.contains("max_tiles"));
        let too_many_views = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","views":[{"yaw_deg":1},{"yaw_deg":2},{"yaw_deg":3},{"yaw_deg":4},{"yaw_deg":5}]}"#,
        ))
        .unwrap();
        assert!(
            build_compare_request(&too_many_views, r"D:\ref.glb", r"D:\cand.glb", &caps).is_err()
        );
        let too_slow = parse_compare_input(&json_of(
            r#"{"reference":"D:\\ref.glb","candidate":"D:\\cand.glb","timeout_ms":90000}"#,
        ))
        .unwrap();
        assert!(build_compare_request(&too_slow, r"D:\ref.glb", r"D:\cand.glb", &caps).is_err());
        assert!(parse_compare_capabilities(&json_of(
            r#"{"app":"StoneMesh Viewer","api_version":2,"format_version":1,"render_version":1,"compare_available":true}"#
        ))
        .is_err());
        let headless = parse_compare_capabilities(&json_of(
            r#"{
                "app": "StoneMesh Viewer",
                "api_version": 1,
                "format_version": 1,
                "render_version": 1,
                "compare_available": false,
                "compare": {"available": false, "required_mode": "--headless", "unavailable_code": "headless_required"}
            }"#,
        ))
        .unwrap_err();
        assert!(headless.0.contains("--headless"));
    }

    #[test]
    fn compare_response_classifies_structured_states_without_false_success() {
        let reference = r"D:\ref.glb";
        let candidate = r"D:\cand.glb";
        let complete = complete_compare_body(reference, candidate);
        let result = compare_response_result(200, &complete, reference, candidate).unwrap();
        assert_eq!(result.get("isError").and_then(Json::as_bool), Some(false));
        let incomplete = json_of(&format!(
            r#"{{
                "schema_version": 1, "format_version": 1, "render_version": 1,
                "app": "StoneMesh Viewer", "api_version": 1,
                "status": "incomplete", "ok": false, "qa_status": "QA_INCOMPLETE",
                "timed_out": false,
                "error": {{"code": "render_failed", "message": "D3D11 device creation failed", "reason": "render_failed", "qa_status": "QA_INCOMPLETE"}},
                "reference": {{"path": {}}}, "candidate": {{"path": {}}},
                "return_images": false, "images": [], "written_files": [],
                "views": [{{"index": 0, "status": "incomplete", "ok": false}}]
            }}"#,
            Json::Str(reference.to_owned()).stringify(),
            Json::Str(candidate.to_owned()).stringify()
        ));
        let result = compare_response_result(422, &incomplete, reference, candidate).unwrap();
        assert_eq!(result.get("isError").and_then(Json::as_bool), Some(true));
        let cancelled = json_of(&format!(
            r#"{{
                "schema_version": 1, "format_version": 1, "render_version": 1,
                "app": "StoneMesh Viewer", "api_version": 1,
                "status": "cancelled", "ok": false, "qa_status": "QA_INCOMPLETE",
                "timed_out": true,
                "error": {{"code": "timeout", "message": "time budget exceeded", "reason": "time_budget_exceeded", "qa_status": "QA_INCOMPLETE"}},
                "reference": {{"path": {}}}, "candidate": {{"path": {}}},
                "return_images": false, "images": [], "written_files": [],
                "views": [{{"index": 0, "status": "cancelled", "ok": false}}]
            }}"#,
            Json::Str(reference.to_owned()).stringify(),
            Json::Str(candidate.to_owned()).stringify()
        ));
        let result = compare_response_result(504, &cancelled, reference, candidate).unwrap();
        assert_eq!(result.get("isError").and_then(Json::as_bool), Some(true));
        if let Json::Arr(content) = result.get("content").unwrap() {
            let Json::Str(text) = &content[0].get("text").unwrap() else {
                panic!("expected text result");
            };
            let parsed = json::parse(text).unwrap();
            assert_eq!(
                parsed.get("status").and_then(Json::as_str),
                Some("cancelled")
            );
            assert_eq!(parsed.get("timed_out").and_then(Json::as_bool), Some(true));
        } else {
            panic!("expected content array");
        }
        let busy =
            json_of(r#"{"error":{"code":"busy","message":"viewer API is busy; retry shortly"}}"#);
        assert!(compare_response_result(503, &busy, reference, candidate)
            .unwrap_err()
            .0
            .contains("busy"));
        let missing_status = json_of(r#"{"app":"StoneMesh Viewer"}"#);
        assert!(compare_response_result(200, &missing_status, reference, candidate).is_err());
        let inconsistent = json_of(&format!(
            r#"{{
                "schema_version": 1, "format_version": 1, "render_version": 1,
                "app": "StoneMesh Viewer", "api_version": 1,
                "status": "incomplete", "ok": true, "qa_status": "QA_INCOMPLETE",
                "reference": {{"path": {}}}, "candidate": {{"path": {}}}, "views": []
            }}"#,
            Json::Str(reference.to_owned()).stringify(),
            Json::Str(candidate.to_owned()).stringify()
        ));
        assert!(
            compare_response_result(200, &inconsistent, reference, candidate)
                .unwrap_err()
                .0
                .contains("false success")
        );
        let with_images = json_of(&format!(
            r#"{{
                "schema_version": 1, "format_version": 1, "render_version": 1,
                "app": "StoneMesh Viewer", "api_version": 1,
                "status": "complete", "ok": true, "qa_status": null,
                "reference": {{"path": {}}}, "candidate": {{"path": {}}},
                "images": ["png"], "written_files": [], "views": [{{"status": "complete", "ok": true}}]
            }}"#,
            Json::Str(reference.to_owned()).stringify(),
            Json::Str(candidate.to_owned()).stringify()
        ));
        assert!(
            compare_response_result(200, &with_images, reference, candidate)
                .unwrap_err()
                .0
                .contains("images")
        );
    }
}
