use crate::{
    json::Json,
    sheet::{self, Tile},
    Viewer,
};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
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
}
