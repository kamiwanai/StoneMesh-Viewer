use crate::{
    api::{self, ApiServer},
    graphics::{Camera, Renderer, SIDE},
    i18n::Lang,
    json::Json,
    library::*,
    settings,
    settings_ui::{self, CHANGED},
    shell,
};
use std::{
    ffi::OsString,
    mem::size_of,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::Instant,
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};
const TILE: i32 = 152;
const CLOSE_W: i32 = 48;
const GEAR_W: i32 = 42;
const HEADER_H: i32 = 42;
const COUNTER_W: i32 = 130;
const NOTICE_TIMER: usize = 1;
const NOTICE_TIME: u32 = 3000;
const NOTICE_TICK: u32 = 50;
const NOTICE_Y: i32 = 18;
const NOTICE_H: i32 = 48;
const NOTICE_BTN_W: i32 = 96;

fn notice_rect(w: i32) -> RECT {
    let width = (w - 48).clamp(240, 760);
    rect((w - width) / 2, NOTICE_Y, width, NOTICE_H)
}
fn notice_button_rect(w: i32) -> RECT {
    let r = notice_rect(w);
    rect(r.right - 8 - NOTICE_BTN_W, r.top + 7, NOTICE_BTN_W, 30)
}
fn in_rect(r: RECT, x: i32, y: i32) -> bool {
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}

fn close_rect(w: i32) -> RECT {
    rect(w - CLOSE_W, 0, CLOSE_W, HEADER_H)
}
fn gear_rect(w: i32) -> RECT {
    rect(w - CLOSE_W - GEAR_W, 0, GEAR_W, HEADER_H)
}
fn over_close(w: i32, x: i32, y: i32) -> bool {
    let r = close_rect(w);
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
fn over_gear(w: i32, x: i32, y: i32) -> bool {
    let r = gear_rect(w);
    (r.left..r.right).contains(&x) && (r.top..r.bottom).contains(&y)
}
fn counter_x(w: i32) -> i32 {
    w - CLOSE_W - GEAR_W - 8 - COUNTER_W
}
unsafe fn draw_close(dc: HDC, w: i32, hover: bool) {
    fill(dc, close_rect(w), if hover { 0x606060 } else { 0x303030 });
    let pen = CreatePen(PS_SOLID, 2, COLORREF(0xffffff));
    let old = SelectObject(dc, pen);
    let (x, y) = (w - CLOSE_W / 2, HEADER_H / 2);
    for d in [-7, 7] {
        let _ = MoveToEx(dc, x - 7, y - d, None);
        let _ = LineTo(dc, x + 7, y + d);
    }
    SelectObject(dc, old);
    let _ = DeleteObject(pen);
}
unsafe fn draw_gear(dc: HDC, w: i32, hover: bool) {
    let r = gear_rect(w);
    let background = if hover { 0x383838 } else { 0x181818 };
    if hover {
        fill(dc, r, background);
    }
    let foreground = if hover { 0xffffff } else { 0xbcbcbc };
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let mut points = [POINT::default(); 32];
    let step = std::f32::consts::TAU / 8.;
    for tooth in 0..8 {
        let center = tooth as f32 * step + step * 0.5;
        let shape = [(-0.30, 6.2), (-0.18, 9.2), (0.18, 9.2), (0.30, 6.2)];
        for (corner, (offset, radius)) in shape.into_iter().enumerate() {
            let angle = center + offset * step;
            points[tooth * 4 + corner] = POINT {
                x: cx + (angle.cos() * radius).round() as i32,
                y: cy + (angle.sin() * radius).round() as i32,
            };
        }
    }
    let pen = CreatePen(PS_SOLID, 1, COLORREF(foreground));
    let brush = CreateSolidBrush(COLORREF(foreground));
    let old_pen = SelectObject(dc, pen);
    let old_brush = SelectObject(dc, brush);
    let _ = Polygon(dc, &points);
    let hole_pen = CreatePen(PS_SOLID, 1, COLORREF(background));
    let hole_brush = CreateSolidBrush(COLORREF(background));
    let old_hole_pen = SelectObject(dc, hole_pen);
    let old_hole_brush = SelectObject(dc, hole_brush);
    let _ = Ellipse(dc, cx - 3, cy - 3, cx + 4, cy + 4);
    SelectObject(dc, old_hole_pen);
    SelectObject(dc, old_hole_brush);
    let _ = DeleteObject(hole_pen);
    let _ = DeleteObject(hole_brush);
    SelectObject(dc, old_pen);
    SelectObject(dc, old_brush);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(brush);
}
const TOP: i32 = 82;
const BOTTOM: i32 = TOP + 165;
const WM_MOUSELEAVE: u32 = 0x2a3;
pub unsafe fn pick(hwnd: HWND) -> Option<PathBuf> {
    let mut file = [0u16; 32768];
    let mut ofn = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        hwndOwner: hwnd,
        lpstrFilter: Lang::current().filter(),
        lpstrFile: PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as _,
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_DONTADDTORECENT,
        ..Default::default()
    };
    let ok = GetOpenFileNameW(&mut ofn).as_bool();
    // The modal dialog may already have dispatched our worker notifications.
    if !hwnd.is_invalid() {
        let _ = PostMessageW(hwnd, DONE, WPARAM(0), LPARAM(0));
    }
    if !ok {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(
        &file[..file.iter().position(|v| *v == 0)?],
    )))
}
fn name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
unsafe fn fill(dc: HDC, r: RECT, c: u32) {
    let b = CreateSolidBrush(COLORREF(c));
    FillRect(dc, &r, b);
    let _ = DeleteObject(b);
}
unsafe fn text(dc: HDC, mut r: RECT, s: &str, center: bool, bright: bool) {
    let mut utf: Vec<_> = s.encode_utf16().collect();
    SetTextColor(dc, COLORREF(if bright { 0xffffff } else { 0xbcbcbc }));
    DrawTextW(
        dc,
        &mut utf,
        &mut r,
        DT_VCENTER
            | DT_SINGLELINE
            | DT_NOPREFIX
            | DT_END_ELLIPSIS
            | if center { DT_CENTER } else { DT_LEFT },
    );
}
struct Notice {
    message: String,
    file: String,
    undo: shell::Recycled,
    remaining_ms: u32,
    last: Instant,
    paused: bool,
    button_hover: bool,
}
struct View {
    hwnd: HWND,
    lib: Library,
    dir: PathBuf,
    dirs: Vec<PathBuf>,
    idx: usize,
    dir_start: usize,
    start: usize,
    direction: isize,
    panel: bool,
    hover: (i32, i32),
    full: bool,
    edges: bool,
    textures: bool,
    cam: Camera,
    drag: u32,
    close_pressed: bool,
    last: (i32, i32),
    w: i32,
    h: i32,
    wheel: i32,
    trace: bool,
    epoch: Instant,
    pending: Option<(Instant, bool)>,
    notice: Option<Notice>,
    font: HFONT,
    lang: Lang,
}
fn json_number(value: f32) -> Json {
    Json::Num((value as f64 * 1000.0).round() / 1000.0)
}

fn json_precise(value: f32) -> Json {
    Json::Num((value as f64 * 1_000_000.0).round() / 1_000_000.0)
}

fn json_vec3(value: [f32; 3]) -> Json {
    Json::Arr(value.iter().map(|number| json_precise(*number)).collect())
}

fn json_strings(values: &[String]) -> Json {
    Json::Arr(values.iter().cloned().map(Json::Str).collect())
}

fn camera_json(camera: &Camera) -> Json {
    Json::Obj(vec![
        ("yaw_deg".into(), json_number(camera.yaw.to_degrees())),
        ("pitch_deg".into(), json_number(camera.pitch.to_degrees())),
        ("zoom".into(), json_number(camera.zoom)),
        ("pan_x".into(), json_number(camera.x)),
        ("pan_y".into(), json_number(camera.y)),
    ])
}

fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn supported_model(path: &Path) -> bool {
    matches!(extension(path).as_str(), "obj" | "fbx" | "glb" | "gltf")
}

fn same_path(a: &Path, b: &Path) -> bool {
    let normalize = |path: &Path| {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    !b.as_os_str().is_empty() && normalize(a) == normalize(b)
}

fn json_file(path: &Path, index: usize, count: usize) -> Json {
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    Json::Obj(vec![
        ("name".into(), Json::Str(name(path))),
        (
            "path".into(),
            Json::Str(path.to_string_lossy().into_owned()),
        ),
        ("index".into(), Json::Num(index as f64)),
        ("count".into(), Json::Num(count as f64)),
        ("format".into(), Json::Str(extension(path))),
        ("size_bytes".into(), Json::Num(size as f64)),
    ])
}

impl View {
    fn info_json(&self) -> Json {
        let (state, error) = match self.lib.get(self.idx) {
            Some(Ok(_)) => ("ready", Json::Null),
            Some(Err(message)) => ("error", Json::Str(message.clone())),
            None if self.lib.files.is_empty() => ("empty", Json::Null),
            None => ("loading", Json::Null),
        };
        let current = self.lib.files.get(self.idx);
        let file = current
            .map(|path| json_file(path, self.idx, self.lib.files.len()))
            .unwrap_or(Json::Null);
        let model = match (self.lib.get(self.idx), current) {
            (Some(Ok(scene)), Some(path)) => {
                let meta = &scene.meta;
                let textures = meta
                    .textures
                    .iter()
                    .map(|texture| {
                        Json::Obj(vec![
                            ("name".into(), Json::Str(texture.name.clone())),
                            ("source".into(), Json::Str(texture.source.clone())),
                            (
                                "path".into(),
                                texture
                                    .path
                                    .as_ref()
                                    .map(|path| Json::Str(path.clone()))
                                    .unwrap_or(Json::Null),
                            ),
                        ])
                    })
                    .collect();
                Json::Obj(vec![
                    ("format".into(), Json::Str(extension(path))),
                    (
                        "file_size_bytes".into(),
                        Json::Num(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as f64),
                    ),
                    ("vertices".into(), Json::Num(scene.vertices as f64)),
                    ("parts".into(), Json::Num(scene.parts as f64)),
                    (
                        "textured_parts".into(),
                        Json::Num(scene.textured_parts as f64),
                    ),
                    ("faces".into(), Json::Num(scene.faces as f64)),
                    (
                        "quads".into(),
                        scene
                            .quads
                            .map(|quads| Json::Num(quads as f64))
                            .unwrap_or(Json::Null),
                    ),
                    ("triangles".into(), Json::Num(scene.triangles as f64)),
                    ("gpu_bytes".into(), Json::Num(scene.bytes as f64)),
                    (
                        "bounds".into(),
                        Json::Obj(vec![
                            ("min".into(), json_vec3(meta.bounds_min)),
                            ("max".into(), json_vec3(meta.bounds_max)),
                            ("size".into(), json_vec3(meta.dimensions)),
                            ("center".into(), json_vec3(meta.center)),
                        ]),
                    ),
                    ("materials".into(), json_strings(&meta.material_names)),
                    ("textures".into(), Json::Arr(textures)),
                    ("missing_textures".into(), json_strings(&meta.missing_textures)),
                    (
                        "uv".into(),
                        Json::Obj(vec![
                            ("has_uvs".into(), Json::Bool(meta.has_uvs)),
                            ("sets".into(), Json::Num(meta.uv_sets as f64)),
                        ]),
                    ),
                    ("animations".into(), json_strings(&meta.animations)),
                    (
                        "skeleton".into(),
                        Json::Obj(vec![
                            ("bones".into(), Json::Num(meta.bones as f64)),
                            ("skins".into(), Json::Num(meta.skins as f64)),
                            ("skinned".into(), Json::Bool(meta.skinned)),
                        ]),
                    ),
                    ("lods".into(), json_strings(&meta.lods)),
                    ("nodes".into(), Json::Num(meta.nodes as f64)),
                    ("meshes".into(), Json::Num(meta.meshes as f64)),
                    (
                        "content_hash".into(),
                        if meta.content_hash.is_empty() {
                            Json::Null
                        } else {
                            Json::Str(meta.content_hash.clone())
                        },
                    ),
                ])
            }
            _ => Json::Null,
        };
        Json::Obj(vec![
            ("app".into(), Json::Str("StoneMesh Viewer".into())),
            ("version".into(), Json::Str(api::VERSION.into())),
            ("state".into(), Json::Str(state.into())),
            ("error".into(), error),
            ("file".into(), file),
            (
                "directory".into(),
                if self.dir.as_os_str().is_empty() {
                    Json::Null
                } else {
                    Json::Str(self.dir.to_string_lossy().into_owned())
                },
            ),
            ("file_count".into(), Json::Num(self.lib.files.len() as f64)),
            ("model".into(), model),
            ("camera".into(), camera_json(&self.cam)),
            (
                "view".into(),
                Json::Obj(vec![
                    ("textures".into(), Json::Bool(self.textures)),
                    ("edges".into(), Json::Bool(self.edges)),
                ]),
            ),
        ])
    }

    fn api_models(&self, request: &api::Request) -> api::Response {
        let raw_dir = request
            .query("dir")
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let dir = match raw_dir {
            Some(raw) => std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw)),
            None if !self.dir.as_os_str().is_empty() => self.dir.clone(),
            None => {
                return api::Response::error(
                    400,
                    "no_directory",
                    "no folder is open; pass ?dir=<absolute path>",
                )
            }
        };
        if !dir.is_dir() {
            return api::Response::error(
                404,
                "directory_not_found",
                format!("folder not found: {}", dir.display()),
            );
        }
        let (files, dirs) = list(&dir);
        let current = same_path(&dir, &self.dir);
        let count = files.len();
        let file_items: Vec<Json> = files
            .into_iter()
            .enumerate()
            .map(|(i, path)| {
                let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
                Json::Obj(vec![
                    ("name".into(), Json::Str(name(&path))),
                    (
                        "path".into(),
                        Json::Str(path.to_string_lossy().into_owned()),
                    ),
                    ("size_bytes".into(), Json::Num(size as f64)),
                    ("current".into(), Json::Bool(current && i == self.idx)),
                ])
            })
            .collect();
        let dir_items: Vec<Json> = dirs
            .into_iter()
            .map(|path| {
                Json::Obj(vec![
                    ("name".into(), Json::Str(name(&path))),
                    (
                        "path".into(),
                        Json::Str(path.to_string_lossy().into_owned()),
                    ),
                ])
            })
            .collect();
        let value = Json::Obj(vec![
            (
                "directory".into(),
                Json::Str(dir.to_string_lossy().into_owned()),
            ),
            ("current".into(), Json::Bool(current)),
            (
                "current_index".into(),
                if current {
                    Json::Num(self.idx as f64)
                } else {
                    Json::Null
                },
            ),
            ("count".into(), Json::Num(count as f64)),
            ("files".into(), Json::Arr(file_items)),
            ("directories".into(), Json::Arr(dir_items)),
        ]);
        api::Response::json(200, &value)
    }

    fn api_open(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let Some(raw) = body
            .get("path")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return (
                api::Response::error(400, "bad_request", "path is required"),
                false,
            );
        };
        let path = std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw));
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                return (
                    api::Response::error(
                        404,
                        "path_not_found",
                        format!("{}: {error}", path.display()),
                    ),
                    false,
                )
            }
        };
        if !metadata.is_dir() && !(metadata.is_file() && supported_model(&path)) {
            return (
                api::Response::error(
                    400,
                    "unsupported_path",
                    "path must be an OBJ, FBX, GLB, or glTF file, or a folder",
                ),
                false,
            );
        }
        unsafe { self.folder(path) };
        (api::Response::json(200, &self.info_json()), true)
    }

    fn api_step(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let delta = match body.get("delta") {
            None | Some(Json::Null) => 1,
            Some(value) => match value.as_i64() {
                Some(delta) => delta,
                None => {
                    return (
                        api::Response::error(400, "bad_request", "delta must be an integer"),
                        false,
                    )
                }
            },
        };
        if self.lib.files.is_empty() {
            return (
                api::Response::error(409, "no_models", "the current folder has no models"),
                false,
            );
        }
        if delta != 0 {
            let count = self.lib.files.len() as i64;
            let target = (self.idx as i64 + delta).rem_euclid(count) as usize;
            unsafe { self.select(target, if delta < 0 { -1 } else { 1 }) };
        }
        (api::Response::json(200, &self.info_json()), delta != 0)
    }

    fn api_camera(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let patch = match api::CameraPatch::from_json(&body) {
            Ok(patch) => patch,
            Err(error) => return (api::Response::error(400, "bad_request", error), false),
        };
        let changed = patch.apply(&mut self.cam);
        (api::Response::json(200, &self.info_json()), changed)
    }

    fn api_view(&mut self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let mut changed = false;
        for (key, slot) in [("textures", &mut self.textures), ("edges", &mut self.edges)] {
            match body.get(key) {
                None | Some(Json::Null) => {}
                Some(Json::Bool(value)) => {
                    changed |= *slot != *value;
                    *slot = *value;
                }
                Some(_) => {
                    return (
                        api::Response::error(
                            400,
                            "bad_request",
                            format!("{key} must be true or false"),
                        ),
                        false,
                    )
                }
            }
        }
        (api::Response::json(200, &self.info_json()), changed)
    }

    fn api_check_references(&self, request: &api::Request) -> (api::Response, bool) {
        let body = match request.json() {
            Ok(body) => body,
            Err(response) => return (response, false),
        };
        let Some(raw) = body
            .get("path")
            .and_then(Json::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
        else {
            return (
                api::Response::error(400, "bad_request", "path is required"),
                false,
            );
        };
        let path = std::path::absolute(Path::new(raw)).unwrap_or_else(|_| PathBuf::from(raw));
        if !path.is_file() {
            return (
                api::Response::error(
                    404,
                    "path_not_found",
                    format!("file not found: {}", path.display()),
                ),
                false,
            );
        }
        match crate::refs::check(&path) {
            Ok(value) => (api::Response::json(200, &value), false),
            Err(error) => (
                api::Response::error(422, "reference_check_error", error),
                false,
            ),
        }
    }

    fn api_screenshot(
        &mut self,
        request: &api::Request,
        query: bool,
        renderer: &mut Renderer,
    ) -> (api::Response, bool) {
        let options = if query {
            api::ShotOptions::from_query(&request.query)
        } else {
            match request.json() {
                Ok(body) => api::ShotOptions::from_json(&body),
                Err(response) => return (response, false),
            }
        };
        let options = match options {
            Ok(options) => options,
            Err(error) => return (api::Response::error(400, "bad_request", error), false),
        };
        let redraw = options.camera.apply(&mut self.cam);
        let (w, h) = (options.width, options.height);
        let textured = options.textures.unwrap_or(self.textures);
        let edges = options.edges.unwrap_or(self.edges);
        let rgba = {
            let scene = match self.lib.get(self.idx) {
                Some(Ok(scene)) => scene,
                Some(Err(error)) => {
                    return (
                        api::Response::error(422, "model_error", error.clone()),
                        redraw,
                    )
                }
                None if self.lib.files.is_empty() => {
                    return (
                        api::Response::error(409, "no_model", "open a model first"),
                        redraw,
                    )
                }
                None => {
                    return (
                        api::Response::error(
                            409,
                            "model_loading",
                            "the model is still loading; retry the screenshot",
                        ),
                        redraw,
                    )
                }
            };
            match unsafe { renderer.snapshot((w, h), scene, self.cam, textured, edges) } {
                Ok(rgba) => rgba,
                Err(error) => {
                    return (
                        api::Response::error(
                            500,
                            "render_error",
                            format!("could not render screenshot: {error}"),
                        ),
                        redraw,
                    )
                }
            }
        };
        let png = match unsafe { crate::graphics::encode_png(w, h, &rgba) } {
            Ok(png) => png,
            Err(error) => {
                return (
                    api::Response::error(
                        500,
                        "render_error",
                        format!("could not encode PNG: {error}"),
                    ),
                    redraw,
                )
            }
        };
        if let Some(save) = options.save {
            let path =
                std::path::absolute(Path::new(&save)).unwrap_or_else(|_| PathBuf::from(&save));
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    return (
                        api::Response::error(
                            500,
                            "io_error",
                            format!("could not create {}: {error}", parent.display()),
                        ),
                        redraw,
                    );
                }
            }
            if let Err(error) = std::fs::write(&path, &png) {
                return (
                    api::Response::error(
                        500,
                        "io_error",
                        format!("could not write {}: {error}", path.display()),
                    ),
                    redraw,
                );
            }
            let value = Json::Obj(vec![
                (
                    "saved".into(),
                    Json::Str(path.to_string_lossy().into_owned()),
                ),
                ("width".into(), Json::Num(w as f64)),
                ("height".into(), Json::Num(h as f64)),
                ("bytes".into(), Json::Num(png.len() as f64)),
                ("mime_type".into(), Json::Str("image/png".into())),
                ("info".into(), self.info_json()),
            ]);
            (api::Response::json(200, &value), redraw)
        } else {
            (api::Response::png(png), redraw)
        }
    }

    fn api_handle(
        &mut self,
        request: &api::Request,
        renderer: &mut Renderer,
    ) -> (api::Response, bool) {
        let method = request.method.as_str();
        let path = if request.path.len() > 1 {
            request.path.trim_end_matches('/')
        } else {
            request.path.as_str()
        };
        match (method, path) {
            ("GET", "/health" | "/v1/health") => {
                let value = Json::Obj(vec![
                    ("ok".into(), Json::Bool(true)),
                    ("app".into(), Json::Str("StoneMesh Viewer".into())),
                    ("version".into(), Json::Str(api::VERSION.into())),
                    ("api_version".into(), Json::Num(1.)),
                    ("pid".into(), Json::Num(std::process::id() as f64)),
                ]);
                (api::Response::json(200, &value), false)
            }
            ("GET", "/v1/info") => (api::Response::json(200, &self.info_json()), false),
            ("GET", "/v1/models") => (self.api_models(request), false),
            ("POST", "/v1/open") => self.api_open(request),
            ("POST", "/v1/step") => self.api_step(request),
            ("POST", "/v1/camera") => self.api_camera(request),
            ("POST", "/v1/view") => self.api_view(request),
            ("GET" | "POST", "/v1/screenshot") => {
                self.api_screenshot(request, method == "GET", renderer)
            }
            ("POST", "/v1/check_references") => self.api_check_references(request),
            _ if matches!(
                path,
                "/health"
                    | "/v1/health"
                    | "/v1/info"
                    | "/v1/models"
                    | "/v1/open"
                    | "/v1/step"
                    | "/v1/camera"
                    | "/v1/view"
                    | "/v1/screenshot"
                    | "/v1/check_references"
            ) =>
            {
                (
                    api::Response::error(
                        405,
                        "method_not_allowed",
                        format!("{method} is not allowed for {path}"),
                    ),
                    false,
                )
            }
            _ => (
                api::Response::error(404, "not_found", format!("unknown endpoint: {path}")),
                false,
            ),
        }
    }

    fn visible(&self) -> std::ops::Range<usize> {
        self.start..if self.panel {
            self.start + ((self.w + TILE - 1) / TILE) as usize
        } else {
            self.start
        }
    }
    fn plan(&mut self) {
        self.lib.plan(self.idx, self.direction, self.visible())
    }
    fn save_view_settings(&self) {
        settings::update(|s| {
            s.edges = self.edges;
            s.textures = self.textures;
        });
    }
    unsafe fn folder(&mut self, path: PathBuf) {
        let dir = if path.is_dir() {
            path.clone()
        } else {
            path.parent().unwrap_or(&path).to_owned()
        };
        let (files, dirs) = list(&dir);
        let selected = path.to_string_lossy().to_lowercase();
        let idx = files
            .iter()
            .position(|p| p == &path || p.to_string_lossy().to_lowercase() == selected)
            .unwrap_or(0);
        self.lib.reset(files);
        self.dirs = dirs;
        self.dir = dir;
        self.dir_start = 0;
        self.start = 0;
        self.select(idx, 1);
    }
    unsafe fn select(&mut self, idx: usize, dir: isize) {
        self.pending = Some((Instant::now(), self.lib.get(idx).is_some()));
        self.idx = idx;
        self.direction = dir;
        self.cam = Camera::default();
        let cols = (self.w / TILE).max(1) as usize;
        let max_start = self.lib.files.len().saturating_sub(cols);
        if idx < self.start || idx >= self.start + cols {
            self.start = idx.saturating_sub(cols / 2).min(max_start);
        } else {
            self.start = self.start.min(max_start);
        }
        self.plan();
        let title = if let Some(p) = self.lib.files.get(idx) {
            format!("{}  —  StoneMesh Viewer", name(p))
        } else {
            "StoneMesh Viewer".to_owned()
        };
        let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        if self.trace {
            eprintln!(
                "target {} {} {}",
                self.epoch.elapsed().as_micros(),
                idx,
                self.lib.get(idx).is_some()
            )
        }
    }
    unsafe fn step(&mut self, dir: isize) {
        if !self.lib.files.is_empty() {
            let i = (self.idx as isize + dir).rem_euclid(self.lib.files.len() as isize);
            self.select(i as usize, dir.signum())
        }
    }
    unsafe fn delete_current(&mut self) {
        let Some(path) = self.lib.files.get(self.idx).cloned() else {
            return;
        };
        let file = name(&path);
        let title = HSTRING::from(self.lang.delete_title());
        let question = HSTRING::from(self.lang.confirm_delete(&file));
        if MessageBoxW(
            self.hwnd,
            &question,
            &title,
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) != IDYES
        {
            return;
        }
        let recycled = match shell::recycle(&path) {
            Ok(recycled) => recycled,
            Err(error) => {
                let message = HSTRING::from(self.lang.delete_failed(&file, &error));
                MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
                return;
            }
        };
        self.lib.remove(self.idx);
        let next = self.idx.min(self.lib.files.len().saturating_sub(1));
        self.select(next, 1);
        self.notice = Some(Notice {
            message: self.lang.deleted_to_recycle_bin(&file),
            file,
            undo: recycled,
            remaining_ms: NOTICE_TIME,
            last: Instant::now(),
            paused: false,
            button_hover: false,
        });
        let _ = SetTimer(self.hwnd, NOTICE_TIMER, NOTICE_TICK, None);
    }
    unsafe fn undo_delete(&mut self) {
        let Some(notice) = self.notice.take() else {
            return;
        };
        let _ = KillTimer(self.hwnd, NOTICE_TIMER);
        match shell::restore(&notice.undo) {
            Ok(()) => self.folder(notice.undo.original.clone()),
            Err(error) => {
                let title = HSTRING::from(self.lang.delete_title());
                let message = HSTRING::from(self.lang.restore_failed(&notice.file, &error));
                MessageBoxW(self.hwnd, &message, &title, MB_OK | MB_ICONERROR);
                let mut notice = notice;
                notice.last = Instant::now();
                notice.paused = false;
                notice.button_hover = false;
                self.notice = Some(notice);
                let _ = SetTimer(self.hwnd, NOTICE_TIMER, NOTICE_TICK, None);
            }
        }
    }
    unsafe fn toggle(&mut self) {
        self.full = !self.full;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as _,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(
            MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST),
            &mut info,
        );
        let (style, r) = if self.full {
            (WS_POPUP, info.rcMonitor)
        } else {
            let mut r = info.rcWork;
            let dx = (r.right - r.left) / 8;
            let dy = (r.bottom - r.top) / 8;
            r.left += dx;
            r.top += dy;
            r.right -= dx;
            r.bottom -= dy;
            (WS_OVERLAPPEDWINDOW, r)
        };
        SetWindowLongPtrW(self.hwnd, GWL_STYLE, (style | WS_VISIBLE).0 as _);
        let _ = SetWindowPos(
            self.hwnd,
            HWND_TOP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
    }
    unsafe fn paint(&self, dc: HDC) {
        let old = SelectObject(dc, self.font);
        SetBkMode(dc, TRANSPARENT);
        let (w, h) = (self.w, self.h);
        let status = match self.lib.get(self.idx) {
            Some(Ok(s)) => {
                let stats = self.lang.stats(s.faces, s.quads, s.triangles);
                text(dc, rect(6, h - 27, w - 6, 26), &stats, false, true);
                None
            }
            Some(Err(e)) => Some(
                self.lang
                    .failed_to_open(&name(&self.lib.files[self.idx]), e),
            ),
            None if self.lib.files.is_empty() => Some(self.lang.no_models().to_owned()),
            None => Some(self.lang.loading(&name(&self.lib.files[self.idx]))),
        };
        if let Some(s) = status {
            fill(dc, rect(0, 0, w, h), 0);
            text(dc, rect(20, h / 2 - 24, w - 40, 48), &s, true, true)
        }
        if self.panel {
            fill(dc, rect(0, 0, w, BOTTOM), 0x181818);
            let (mx, my) = self.hover;
            for (x, label) in [(8, self.lang.up()), (108, self.lang.open())] {
                fill(
                    dc,
                    rect(x, 6, 94, 32),
                    if (x..x + 94).contains(&mx) && my < 42 {
                        0x505050
                    } else {
                        0x303030
                    },
                );
                text(dc, rect(x, 6, 94, 32), label, true, true);
            }
            let counter_x = counter_x(w);
            text(
                dc,
                rect(220, 2, (counter_x - 8 - 220).max(0), 40),
                &self.dir.to_string_lossy(),
                false,
                true,
            );
            text(
                dc,
                rect(counter_x, 2, COUNTER_W, 40),
                &format!(
                    "{}  /  {}",
                    (self.idx + 1).min(self.lib.files.len()),
                    self.lib.files.len()
                ),
                true,
                false,
            );
            draw_gear(dc, w, over_gear(w, mx, my));
            draw_close(dc, w, over_close(w, mx, my));
            if self.dirs.is_empty() {
                text(
                    dc,
                    rect(16, 43, w - 20, 32),
                    self.lang.no_subfolders(),
                    false,
                    false,
                )
            }
            for (i, p) in self
                .dirs
                .iter()
                .skip(self.dir_start)
                .take(((self.w + TILE - 1) / TILE) as usize)
                .enumerate()
            {
                let x = i as i32 * TILE;
                let over = (x..x + TILE).contains(&mx) && (42..TOP).contains(&my);
                fill(
                    dc,
                    rect(x + 6, 45, TILE - 8, 30),
                    if over { 0x454545 } else { 0x242424 },
                );
                text(
                    dc,
                    rect(x + 14, 45, TILE - 24, 30),
                    &format!("›  {}", name(p)),
                    false,
                    over,
                );
            }
            for i in self.visible().take_while(|i| *i < self.lib.files.len()) {
                let x = (i - self.start) as i32 * TILE;
                let selected = i == self.idx;
                let over = (x..x + TILE).contains(&mx) && my >= TOP;
                fill(
                    dc,
                    rect(x + 5, TOP, TILE - 7, 153),
                    if selected {
                        0xffffff
                    } else if over {
                        0x777777
                    } else {
                        0x303030
                    },
                );
                fill(
                    dc,
                    rect(x + 7, TOP + 2, TILE - 11, 149),
                    if selected { 0x383838 } else { 0x101010 },
                );
                let side = SIDE as i32;
                if let Some(v) = self.lib.thumbs.get(&i).filter(|v| !v.is_empty()) {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: size_of::<BITMAPINFOHEADER>() as _,
                            biWidth: side,
                            biHeight: -side,
                            biPlanes: 1,
                            biBitCount: 32,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    StretchDIBits(
                        dc,
                        x + (TILE - side) / 2,
                        TOP + 5,
                        side,
                        side,
                        0,
                        0,
                        side,
                        side,
                        Some(v.as_ptr().cast()),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                } else {
                    text(
                        dc,
                        rect(x, TOP, TILE, side),
                        if self.lib.thumbs.contains_key(&i) {
                            "×"
                        } else {
                            "…"
                        },
                        true,
                        false,
                    )
                }
                text(
                    dc,
                    rect(x + 13, TOP + 116, TILE - 24, 33),
                    &name(&self.lib.files[i]),
                    true,
                    selected || over,
                );
            }
        }
        if let Some(notice) = &self.notice {
            let r = notice_rect(w);
            fill(dc, r, 0x303030);
            fill(dc, rect(r.left, r.top, r.right - r.left, 1), 0x606060);
            let button = notice_button_rect(w);
            let over = notice.button_hover || in_rect(button, self.hover.0, self.hover.1);
            fill(dc, button, if over { 0x555555 } else { 0x404040 });
            text(dc, button, self.lang.cancel(), true, true);
            text(
                dc,
                RECT {
                    left: r.left + 16,
                    top: r.top,
                    right: button.left - 12,
                    bottom: r.bottom - 4,
                },
                &notice.message,
                false,
                true,
            );
            let bar_y = r.bottom - 4;
            let width = r.right - r.left;
            fill(dc, rect(r.left, bar_y, width, 4), 0x181818);
            let progress =
                ((width as f32) * notice.remaining_ms as f32 / NOTICE_TIME as f32).round() as i32;
            if progress > 0 {
                fill(dc, rect(r.left, bar_y, progress, 4), 0xffffff);
            }
        }
        SelectObject(dc, old);
    }
    unsafe fn event(&mut self, msg: &MSG) -> bool {
        if msg.hwnd != self.hwnd {
            let _ = TranslateMessage(msg);
            DispatchMessageW(msg);
            return false;
        }
        let (x, y) = (
            msg.lParam.0 as i16 as i32,
            (msg.lParam.0 >> 16) as i16 as i32,
        );
        let key = msg.wParam.0 as u16;
        match msg.message {
            CHANGED => {
                let saved = settings::get();
                let previous_lang = self.lang;
                self.lang = Lang::current();
                self.edges = saved.edges;
                self.textures = saved.textures;
                if self.lang != previous_lang {
                    self.lib.clear_errors();
                    self.plan();
                }
                return true;
            }
            DONE => {
                let mut redraw = false;
                for (i, ms, full) in self.lib.accept(self.idx) {
                    if self.trace {
                        eprintln!(
                            "loaded {} {i} {ms:.3} {full} {}",
                            self.epoch.elapsed().as_micros(),
                            self.lib.bytes
                        )
                    }
                    redraw |= (full && i == self.idx) || self.visible().contains(&i);
                }
                if self.trace && self.lib.idle() {
                    eprintln!("idle {}", self.epoch.elapsed().as_micros())
                }
                return redraw;
            }
            WM_KEYDOWN => {
                let first = msg.lParam.0 & (1 << 30) == 0;
                match key {
                    27 => PostQuitMessage(0),
                    37 => self.step(-1),
                    39 => self.step(1),
                    46 if first => self.delete_current(),
                    67 if first => {
                        self.edges = !self.edges;
                        self.save_view_settings();
                    }
                    86 if first => {
                        self.textures = !self.textures;
                        self.save_view_settings();
                    }
                    79 if first && GetKeyState(17) < 0 => {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p)
                        }
                    }
                    _ => return false,
                }
            }
            WM_TIMER if msg.wParam.0 == NOTICE_TIMER => {
                let now = Instant::now();
                let mut cursor = POINT::default();
                let pos = (GetCursorPos(&mut cursor).is_ok()
                    && ScreenToClient(self.hwnd, &mut cursor).as_bool())
                .then_some((cursor.x, cursor.y));
                let mut redraw = false;
                let mut clear = false;
                if let Some(notice) = &mut self.notice {
                    let dt = now
                        .duration_since(notice.last)
                        .as_millis()
                        .min(u32::MAX as u128) as u32;
                    notice.last = now;
                    let over_notice =
                        pos.is_some_and(|(cx, cy)| in_rect(notice_rect(self.w), cx, cy));
                    let over_button =
                        pos.is_some_and(|(cx, cy)| in_rect(notice_button_rect(self.w), cx, cy));
                    redraw = notice.paused != over_notice || notice.button_hover != over_button;
                    notice.paused = over_notice;
                    notice.button_hover = over_button;
                    if !over_notice {
                        if dt >= notice.remaining_ms {
                            clear = true;
                        } else {
                            notice.remaining_ms -= dt;
                            redraw = true;
                        }
                    }
                } else {
                    let _ = KillTimer(self.hwnd, NOTICE_TIMER);
                }
                if let Some((cx, cy)) = pos {
                    if (0..self.w).contains(&cx) && (0..self.h).contains(&cy) {
                        self.hover = (cx, cy);
                    } else if self.drag == 0 {
                        self.hover = (-1, -1);
                    }
                }
                if clear {
                    self.notice = None;
                }
                return redraw || clear;
            }
            WM_LBUTTONDBLCLK if self.notice.is_some() && in_rect(notice_rect(self.w), x, y) => {}
            WM_LBUTTONDBLCLK if !self.panel => self.toggle(),
            WM_LBUTTONDOWN if self.notice.is_some() && in_rect(notice_rect(self.w), x, y) => {
                if in_rect(notice_button_rect(self.w), x, y) {
                    self.undo_delete();
                }
            }
            WM_LBUTTONDOWN if self.panel => {
                if over_close(self.w, x, y) {
                    self.close_pressed = true;
                    SetCapture(self.hwnd);
                    return false;
                }
                if over_gear(self.w, x, y) {
                    let _ = settings_ui::open(self.hwnd);
                    return false;
                }
                if y < HEADER_H {
                    if (8..102).contains(&x) {
                        if let Some(dir) = self.dir.parent() {
                            self.folder(dir.to_owned())
                        }
                    } else if (108..202).contains(&x) {
                        if let Some(p) = pick(self.hwnd) {
                            self.folder(p)
                        }
                    }
                } else if y < TOP {
                    if let Some(dir) = self.dirs.get(self.dir_start + (x / TILE) as usize) {
                        self.folder(dir.clone())
                    }
                } else {
                    let i = self.start + (x / TILE) as usize;
                    if i < self.lib.files.len() {
                        self.select(i, if i < self.idx { -1 } else { 1 })
                    }
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN if !self.panel => {
                self.drag = msg.message;
                self.last = (x, y);
                SetCapture(self.hwnd);
                return false;
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_CANCELMODE | WM_CAPTURECHANGED => {
                let close =
                    self.close_pressed && msg.message == WM_LBUTTONUP && over_close(self.w, x, y);
                self.close_pressed = false;
                self.drag = 0;
                let _ = ReleaseCapture();
                if close {
                    PostQuitMessage(0);
                }
                return false;
            }
            WM_MOUSEMOVE => {
                self.hover = (x, y);
                if self.drag != 0 {
                    let (dx, dy) = ((x - self.last.0) as f32, (y - self.last.1) as f32);
                    self.last = (x, y);
                    if self.drag == WM_LBUTTONDOWN {
                        self.cam.yaw -= dx * 0.009;
                        self.cam.pitch += dy * 0.009;
                    } else {
                        self.cam.x += dx * 2. / self.w as f32;
                        self.cam.y -= dy * 2. / self.h as f32;
                    }
                } else {
                    let show = self.close_pressed || y < 7 || (self.panel && y < BOTTOM);
                    if show != self.panel {
                        self.panel = show;
                        self.plan();
                        let mut cursor = POINT::default();
                        if show
                            && GetCursorPos(&mut cursor).is_ok()
                            && WindowFromPoint(cursor) == self.hwnd
                        {
                            let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as _,
                                dwFlags: TME_LEAVE,
                                hwndTrack: self.hwnd,
                                ..Default::default()
                            });
                        }
                    } else if !show {
                        return false;
                    }
                }
            }
            WM_MOUSELEAVE if self.panel => {
                self.panel = false;
                self.plan()
            }
            WM_MOUSEWHEEL => {
                self.wheel += (msg.wParam.0 >> 16) as i16 as i32;
                let n = self.wheel / 120;
                self.wheel %= 120;
                if n == 0 {
                    return false;
                }
                if self.panel {
                    let cols = (self.w / TILE).max(1) as usize;
                    let scroll = |v: usize, len: usize| {
                        (v as i32 - n * 2).clamp(0, len.saturating_sub(cols) as i32) as usize
                    };
                    if self.hover.1 < TOP {
                        self.dir_start = scroll(self.dir_start, self.dirs.len())
                    } else {
                        self.start = scroll(self.start, self.lib.files.len());
                        self.plan()
                    }
                } else if key & 8 != 0 {
                    self.cam.zoom = (self.cam.zoom * 1.14f32.powi(n)).clamp(0.03, 80.)
                } else {
                    self.step(-n as isize)
                }
            }
            WM_PAINT => {
                let _ = ValidateRect(self.hwnd, None);
            }
            _ => {
                let _ = TranslateMessage(msg);
                DispatchMessageW(msg);
                return false;
            }
        }
        true
    }
}
unsafe fn serve_api_calls(server: &ApiServer, view: &mut View, renderer: &mut Renderer) -> bool {
    let mut redraw = false;
    while let Ok(call) = server.try_recv() {
        let (response, changed) = view.api_handle(&call.request, renderer);
        redraw |= changed;
        let _ = call.reply.send(response);
    }
    redraw
}

unsafe fn draw_view(renderer: &mut Renderer, view: &mut View) -> Result<()> {
    let mut r = RECT::default();
    GetClientRect(view.hwnd, &mut r)?;
    if r.right <= 0 || r.bottom <= 0 {
        return Ok(());
    }
    if view.w != r.right {
        view.w = r.right;
        view.plan()
    }
    view.h = r.bottom;
    let item = view.lib.get(view.idx);
    let scene = item.and_then(|s| s.as_ref().ok());
    renderer.draw(
        (view.w as _, view.h as _),
        scene,
        view.cam,
        view.textures,
        view.edges,
        |dc| view.paint(dc),
    )?;
    if item.is_some() {
        if let Some((start, hit)) = view.pending.take() {
            if view.trace {
                eprintln!(
                    "shown {} {} {} {:.3} {} {}",
                    view.epoch.elapsed().as_micros(),
                    view.idx,
                    hit,
                    start.elapsed().as_secs_f64() * 1000.,
                    scene.is_some(),
                    view.lib.bytes
                )
            }
        }
    }
    Ok(())
}

pub unsafe fn run(
    hwnd: HWND,
    path: Option<PathBuf>,
    api_port: Option<u16>,
    headless: bool,
) -> Result<()> {
    let epoch = Instant::now();
    let mut renderer = Renderer::new(hwnd)?;
    let saved = settings::get();
    let mut view = View {
        hwnd,
        lib: Library::new(&renderer.device, hwnd),
        dir: PathBuf::new(),
        dirs: vec![],
        idx: 0,
        dir_start: 0,
        start: 0,
        direction: 1,
        panel: false,
        hover: (-1, -1),
        full: false,
        edges: saved.edges,
        textures: saved.textures,
        cam: Camera::default(),
        drag: 0,
        close_pressed: false,
        last: (0, 0),
        w: 1000,
        h: 700,
        wheel: 0,
        trace: std::env::var_os("STONEMESH_TRACE").is_some(),
        epoch,
        pending: None,
        notice: None,
        font: CreateFontW(-17, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI")),
        lang: Lang::current(),
    };
    if !headless {
        view.toggle();
        let fg = GetForegroundWindow();
        let fg_thread = if fg.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let thread = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != thread {
            let _ = AttachThreadInput(thread, fg_thread, true);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(hwnd);
        if fg_thread != 0 && fg_thread != thread {
            let _ = AttachThreadInput(thread, fg_thread, false);
        }
    }
    if let Some(path) = path {
        view.folder(path);
    }
    let api_server = match api_port {
        Some(port) => {
            Some(ApiServer::start(hwnd, port).map_err(|error| Error::new(E_FAIL, error))?)
        }
        None => None,
    };
    let mut msg = MSG::default();
    loop {
        let mut api_redraw = false;
        if let Some(server) = &api_server {
            api_redraw = serve_api_calls(server, &mut view, &mut renderer);
        }
        if api_redraw && !headless {
            draw_view(&mut renderer, &mut view)?;
        }
        let got = GetMessageW(&mut msg, None, 0, 0);
        if got.0 <= 0 {
            break;
        }
        if msg.message == api::WAKE {
            continue;
        }
        if !view.event(&msg) {
            continue;
        }
        // Apply every step but skip obsolete draws when key repeat outruns Present.
        if view.pending.is_some() {
            let mut next = MSG::default();
            if PeekMessageW(&mut next, hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE).as_bool()
                && next.message == WM_KEYDOWN
                && matches!(next.wParam.0, 37 | 39)
            {
                continue;
            }
        }
        if !headless {
            draw_view(&mut renderer, &mut view)?;
        }
    }
    let _ = DeleteObject(view.font);
    Ok(())
}
