use crate::i18n::tr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{
    io::Read,
    path::{Path, PathBuf},
};
// Each worker parses one model at a time, including nested sidecar reads.
// Bind the token to that worker only for the lifetime of the job.
thread_local! {
    static CANCEL: std::cell::RefCell<Option<Arc<AtomicBool>>>=const {std::cell::RefCell::new(None)};
}
pub fn with_cancel<T>(token: Arc<AtomicBool>, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CANCEL.set(self.0.take());
        }
    }
    let _guard = Restore(CANCEL.replace(Some(token)));
    work()
}
pub fn checkpoint() -> Result<(), String> {
    if CANCEL.with_borrow(|token| token.as_ref().is_some_and(|t| t.load(Ordering::Relaxed))) {
        return Err(tr("Cancelled", "Отменено").into());
    }
    Ok(())
}

pub const MAX_VERTICES: usize = 12_000_000;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    // Bit k hides the triangulation diagonal opposite corner k.
    pub hidden: u32,
}

pub fn polygon_triangle(mut tri: [Vertex; 3], corners: [usize; 3], count: usize) -> [Vertex; 3] {
    let mut hidden = 0;
    for k in 0..3 {
        let d = corners[(k + 1) % 3].abs_diff(corners[(k + 2) % 3]);
        if d != 1 && d != count - 1 {
            hidden |= 1 << k;
        }
    }
    for v in &mut tri {
        v.hidden = hidden;
    }
    tri
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
    // Explicit legacy policy for OBJ/FBX: the single-model textured view has
    // always applied a cutout at 0.18. This is not glTF OPAQUE.
    #[default]
    LegacyCutout,
}
pub const DEFAULT_ALPHA_CUTOFF: f32 = 0.5;
pub const LEGACY_ALPHA_CUTOFF: f32 = 0.18;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WrapMode {
    #[default]
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}
impl WrapMode {
    pub fn index(self) -> usize {
        match self {
            WrapMode::Repeat => 0,
            WrapMode::ClampToEdge => 1,
            WrapMode::MirroredRepeat => 2,
        }
    }
}
pub fn alpha_cutoff_or_default(value: Option<f32>) -> f32 {
    match value {
        Some(v) if v.is_finite() => v.max(0.0),
        _ => DEFAULT_ALPHA_CUTOFF,
    }
}
// KHR_texture_transform: scale each axis, rotate around (0, 0), then translate.
pub fn uv_affine(scale: [f32; 2], rotation: f32, offset: [f32; 2]) -> [[f32; 3]; 2] {
    let (sin, cos) = rotation.sin_cos();
    [
        [cos * scale[0], -sin * scale[1], offset[0]],
        [sin * scale[0], cos * scale[1], offset[1]],
    ]
}
pub fn apply_uv_affine(uv: [f32; 2], m: [[f32; 3]; 2]) -> [f32; 2] {
    [
        m[0][0] * uv[0] + m[0][1] * uv[1] + m[0][2],
        m[1][0] * uv[0] + m[1][1] * uv[1] + m[1][2],
    ]
}
#[derive(Clone, Copy, Debug)]
pub struct MaterialStyle {
    pub color: [f32; 3],
    pub texture: Option<usize>,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub alpha_factor: f32,
    pub wrap_s: WrapMode,
    pub wrap_t: WrapMode,
}
#[derive(Debug)]
pub struct MaterialVariant {
    pub ids: Vec<usize>,
    pub style: MaterialStyle,
    /// Optional UV override, expanded per triangle for a static batch or per source vertex for skin.
    pub uvs: Option<Vec<[f32; 2]>>,
}
#[derive(Debug)]
pub struct Part {
    pub vertices: Vec<Vertex>,
    /// glTF node has a skin: omitted from static batches while rig skin draws.
    pub skinned: bool,
    pub color: [f32; 3],
    pub texture: Option<usize>,
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub alpha_factor: f32,
    pub wrap_s: WrapMode,
    pub wrap_t: WrapMode,
    pub variants: Vec<MaterialVariant>,
}
impl Default for Part {
    fn default() -> Self {
        Self {
            vertices: Vec::new(),
            skinned: false,
            color: [0.0; 3],
            texture: None,
            alpha_mode: AlphaMode::LegacyCutout,
            alpha_cutoff: LEGACY_ALPHA_CUTOFF,
            alpha_factor: 1.0,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            variants: Vec::new(),
        }
    }
}
#[derive(Debug)]
pub enum Image {
    File(PathBuf),
    Bytes(Vec<u8>),
}
#[derive(Debug, Clone, Default)]
pub struct TextureInfo {
    pub name: String,
    pub source: String,
    pub path: Option<String>,
}
#[derive(Debug, Clone, Default)]
pub struct ModelMeta {
    pub material_names: Vec<String>,
    pub material_variants: Vec<String>,
    pub textures: Vec<TextureInfo>,
    pub missing_textures: Vec<String>,
    pub has_uvs: bool,
    pub uv_sets: u32,
    pub animations: Vec<String>,
    pub bones: usize,
    pub skins: usize,
    pub skinned: bool,
    pub lods: Vec<String>,
    pub nodes: usize,
    pub meshes: usize,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub dimensions: [f32; 3],
    pub center: [f32; 3],
    pub content_hash: String,
}
pub fn push_unique(list: &mut Vec<String>, value: &str) {
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    if !list.iter().any(|existing| existing == value) {
        list.push(value.to_owned());
    }
}
pub fn record_texture(meta: &mut ModelMeta, name: &str, source: &str, path: Option<String>) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    let duplicate = meta.textures.iter().any(|existing| {
        existing.name == name && existing.source == source && existing.path == path
    });
    if !duplicate {
        meta.textures.push(TextureInfo {
            name: name.to_owned(),
            source: source.to_owned(),
            path,
        });
    }
    if source == "missing" {
        push_unique(&mut meta.missing_textures, name);
    }
}
pub fn is_lod_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find("lod") {
        let start = from + pos;
        let before_ok = start == 0 || !lower.as_bytes()[start - 1].is_ascii_alphanumeric();
        let after = lower.as_bytes().get(start + 3).copied();
        let after_ok = match after {
            None => true,
            Some(byte) => !byte.is_ascii_alphabetic(),
        };
        if before_ok && after_ok {
            return true;
        }
        from = start + 3;
    }
    false
}
#[derive(Debug, Default)]
pub struct Model {
    pub parts: Vec<Part>,
    pub images: Vec<Image>,
    pub faces: usize,
    pub quads: Option<usize>,
    pub triangles: usize,
    pub meta: ModelMeta,
}

pub fn resource(parent: &Path, name: &str) -> Option<PathBuf> {
    let s = name.trim();
    if s.starts_with(['/', '\\']) || s.contains([':', '\0']) || s.is_empty() {
        return None;
    }
    use std::os::windows::fs::MetadataExt;
    use std::path::Component;
    let mut path = parent.to_owned();
    for component in Path::new(s).components() {
        match component {
            Component::CurDir => continue,
            Component::ParentDir => {
                if !path.pop() {
                    return None;
                }
            }
            Component::Normal(part) => {
                let text = part.to_str()?;
                let stem = text.split('.').next()?.trim_end().to_ascii_uppercase();
                if matches!(
                    stem.as_str(),
                    "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$"
                ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit())
                {
                    return None;
                }
                path.push(part);
                // Don't follow reparse points supplied by model references.
                if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_attributes() & 0x400 != 0)
                {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(path)
}
pub fn read(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    checkpoint()?;
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len > limit as u64 {
        return Err(tr("File is too large", "Слишком большой файл").into());
    }
    let mut v = Vec::with_capacity(len as usize);
    while v.len() <= limit {
        checkpoint()?;
        let n = (limit - v.len() + 1).min(1 << 20);
        if (&mut f)
            .take(n as u64)
            .read_to_end(&mut v)
            .map_err(|e| e.to_string())?
            < n
        {
            break;
        }
    }
    checkpoint()?;
    if v.len() > limit {
        return Err(tr("File is too large", "Слишком большой файл").into());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_nonlocal_and_special_resources() {
        let base = Path::new(r"C:\Models");
        for bad in [
            r"\\server\share\a.png",
            "//server/s",
            "https://host/image",
            r"C:\a.png",
            "NUL.png",
            "foo:bar",
            "CON",
            "a\0b",
        ] {
            assert!(resource(base, bad).is_none());
        }
        assert_eq!(
            resource(base, "tiles 01.png"),
            Some(base.join("tiles 01.png"))
        );
    }
    #[test]
    fn lod_names_match_common_suffixes_but_not_random_words() {
        assert!(is_lod_name("Rock_LOD0"));
        assert!(is_lod_name("lod"));
        assert!(is_lod_name("tree-lod-2"));
        assert!(!is_lod_name("lodash"));
        assert!(!is_lod_name("model"));
    }

    #[test]
    fn part_defaults_use_explicit_legacy_cutout_and_wrap_repeat() {
        let part = Part::default();
        assert_eq!(part.alpha_mode, AlphaMode::LegacyCutout);
        assert_eq!(part.alpha_cutoff, LEGACY_ALPHA_CUTOFF);
        assert_eq!(part.alpha_factor, 1.0);
        assert_eq!(part.wrap_s, WrapMode::Repeat);
        assert_eq!(part.wrap_t, WrapMode::Repeat);
        assert_eq!(alpha_cutoff_or_default(None), 0.5);
        assert_eq!(alpha_cutoff_or_default(Some(0.25)), 0.25);
        assert_eq!(alpha_cutoff_or_default(Some(-1.0)), 0.0);
        assert_eq!(alpha_cutoff_or_default(Some(f32::NAN)), 0.5);
        assert_eq!(alpha_cutoff_or_default(Some(f32::INFINITY)), 0.5);
        assert_eq!(WrapMode::Repeat.index(), 0);
        assert_eq!(WrapMode::ClampToEdge.index(), 1);
        assert_eq!(WrapMode::MirroredRepeat.index(), 2);
    }
    #[test]
    fn texture_transform_scales_rotates_then_translates() {
        let m = uv_affine([16.0, 2.0], std::f32::consts::FRAC_PI_2, [1.0, 2.0]);
        let uv = apply_uv_affine([0.25, 0.75], m);
        assert!((uv[0] + 0.5).abs() < 1e-5 && (uv[1] - 6.0).abs() < 1e-5);
        let identity = uv_affine([1.0, 1.0], 0.0, [0.0, 0.0]);
        assert_eq!(apply_uv_affine([0.25, 0.75], identity), [0.25, 0.75]);
        let scaled = uv_affine([2.0, 4.0], 0.0, [0.1, -0.2]);
        let uv = apply_uv_affine([0.5, 0.25], scaled);
        assert!((uv[0] - 1.1).abs() < 1e-5 && (uv[1] - 0.8).abs() < 1e-5);
    }

    #[test]
    fn cancelled_jobs_stop_before_io_and_do_not_poison_next_load() {
        let token = Arc::new(AtomicBool::new(true));
        with_cancel(token, || {
            let cancelled = tr("Cancelled", "Отменено");
            assert_eq!(read(Path::new("not-a-model"), 100).unwrap_err(), cancelled);
            let obj = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3";
            assert_eq!(
                crate::obj::load(obj, Path::new(".")).unwrap_err(),
                cancelled
            );
        });
        checkpoint().unwrap();
    }
}
