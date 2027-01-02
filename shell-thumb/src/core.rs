// Bounded CPU-only GLB thumbnail core for the Windows Shell thumbnail provider.
// Input is one in-memory GLB slice: no filesystem access, no sidecar resources,
// no DLL loading and no GPU. Every limit is a hard cap; deadline is cooperative
// cancellation (the Shell can stop waiting at any time, the provider stops on its own).
#[path = "../../src/json.rs"]
mod json;

use json::Json;
use meshoptimizer_rs::{codec, Workspace};
use std::{
    cell::{Cell, OnceCell},
    fmt,
    io::Read,
    ops::Range,
    time::{Duration, Instant},
};

pub const MAX_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
// The shared json.rs parser allocates one 32-byte Json value per token. A
// string/escape-aware scan caps tokens (and nesting) before that allocation.
pub const MAX_JSON_VALUES: usize = 100_000;
pub const MAX_JSON_DEPTH: usize = 64;
pub const MAX_VERTICES: usize = 200_000;
pub const MAX_TRIANGLES: usize = 300_000;
pub const MAX_ACCESSOR_COUNT: usize = MAX_TRIANGLES * 3;
pub const MAX_NODES: usize = 4096;
pub const MAX_NODE_DEPTH: usize = 64;
pub const MAX_BUFFER_VIEWS: usize = 8192;
// A GLB thumbnail has only one actual BIN. Logical meshopt placeholders never
// allocate; cap their total declarations and separately cap requested decoded geometry.
const MAX_BUFFERS: usize = 16;
const MAX_LOGICAL_BYTES: usize = 512 * 1024 * 1024;
const MAX_MESHOPT_VIEW_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESHOPT_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MESHOPT: &str = "EXT_meshopt_compression";
pub const MAX_ACCESSORS: usize = 4096;
pub const MAX_MESHES: usize = 1024;
pub const MAX_MATERIALS: usize = 1024;
pub const MAX_SCENES: usize = 16;
pub const MAX_PRIMITIVES: usize = 4096;
pub const MAX_THUMBNAIL_SIZE: u32 = 1024;
pub const TIME_LIMIT: Duration = Duration::from_millis(1500);
const PALETTE: [[f32; 3]; 4] = [
    [0.44, 0.50, 0.62],
    [0.55, 0.44, 0.35],
    [0.39, 0.52, 0.46],
    [0.52, 0.47, 0.58],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbError {
    Invalid(&'static str),
    TooLarge,
    Timeout,
    NoGeometry,
    Io,
}

impl fmt::Display for ThumbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "invalid GLB ({what})"),
            Self::TooLarge => f.write_str("GLB exceeds thumbnail limits"),
            Self::Timeout => f.write_str("thumbnail time limit reached"),
            Self::NoGeometry => f.write_str("no renderable geometry"),
            Self::Io => f.write_str("stream read failed"),
        }
    }
}

impl std::error::Error for ThumbError {}

#[derive(Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    pub fn after(limit: Duration) -> Self {
        Self(Instant::now() + limit)
    }

    pub fn from_instant(instant: Instant) -> Self {
        Self(instant)
    }

    fn check(self) -> Result<(), ThumbError> {
        if Instant::now() >= self.0 {
            Err(ThumbError::Timeout)
        } else {
            Ok(())
        }
    }
}

/// Opaque top-down BGRA pixels (alpha 255) ready for a 32-bit shell DIB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Read a shell stream with a hard byte limit and deadline. `declared` is only a hint.
pub fn read_limited(
    reader: &mut impl Read,
    declared: Option<u64>,
    limit: usize,
    deadline: Deadline,
) -> Result<Vec<u8>, ThumbError> {
    if declared.is_some_and(|len| len > limit as u64) {
        return Err(ThumbError::TooLarge);
    }
    let mut out =
        Vec::with_capacity(declared.unwrap_or(0).min(limit as u64).min(64 * 1024) as usize);
    let mut chunk = [0u8; 64 * 1024];
    loop {
        deadline.check()?;
        let n = reader.read(&mut chunk).map_err(|_| ThumbError::Io)?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > limit {
            return Err(ThumbError::TooLarge);
        }
        out.extend_from_slice(&chunk[..n]);
    }
    Ok(out)
}

pub fn render_glb(data: &[u8], size: u32, deadline: Deadline) -> Result<Thumbnail, ThumbError> {
    deadline.check()?;
    if size == 0 {
        return Err(ThumbError::Invalid("size"));
    }
    let size = size.min(MAX_THUMBNAIL_SIZE);
    let scene = parse_glb(data, deadline)?;
    rasterize(&scene, size, deadline)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Scalar,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
}

struct View {
    storage: ViewStorage,
    len: usize,
    stride: Option<usize>,
}

enum ViewStorage {
    Bin(Range<usize>),
    Meshopt(Compressed),
}

struct Compressed {
    source: Range<usize>,
    mode: codec::Mode,
    filter: codec::Filter,
    count: usize,
    stride: usize,
    decoded: OnceCell<Vec<u8>>,
}

struct Accessor {
    view: Option<usize>,
    offset: usize,
    count: usize,
    comp: u32,
    ty: Ty,
    sparse: bool,
    normalized: bool,
}

struct Tri {
    v: [u32; 3],
    color: [u8; 3],
}

struct Scene {
    positions: Vec<[f32; 3]>,
    triangles: Vec<Tri>,
    min: [f32; 3],
    max: [f32; 3],
}

type Mat4 = [[f32; 4]; 4];

const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

struct Glb<'a> {
    views: Vec<View>,
    accessors: Vec<Accessor>,
    buffer: &'a [u8],
    decoded_bytes: Cell<usize>,
    materials: Vec<[f32; 3]>,
    quantized_positions: bool,
    deadline: Deadline,
    scene: Scene,
    primitives: usize,
}

fn parse_glb(data: &[u8], deadline: Deadline) -> Result<Scene, ThumbError> {
    deadline.check()?;
    if data.len() < 12 || &data[..4] != b"glTF" {
        return Err(ThumbError::Invalid("header"));
    }
    if le_u32(data, 4)? != 2 {
        return Err(ThumbError::Invalid("version"));
    }
    let total = le_u32(data, 8)? as usize;
    if total < 12 || total > data.len() {
        return Err(ThumbError::Invalid("length"));
    }
    let mut json_bytes: Option<&[u8]> = None;
    let mut bin: Option<&[u8]> = None;
    let mut off = 12usize;
    while off < total {
        deadline.check()?;
        if off + 8 > total {
            return Err(ThumbError::Invalid("chunk header"));
        }
        let len = le_u32(data, off)? as usize;
        let kind = le_u32(data, off + 4)?;
        let start = off + 8;
        let end = start
            .checked_add(len)
            .ok_or(ThumbError::Invalid("chunk length"))?;
        if end > total {
            return Err(ThumbError::Invalid("chunk range"));
        }
        match kind {
            0x4E4F_534A => {
                if json_bytes.is_some() {
                    return Err(ThumbError::Invalid("duplicate json"));
                }
                if len > MAX_JSON_BYTES {
                    return Err(ThumbError::TooLarge);
                }
                json_bytes = Some(&data[start..end]);
            }
            0x004E_4942 => {
                if bin.is_some() {
                    return Err(ThumbError::Invalid("duplicate bin"));
                }
                bin = Some(&data[start..end]);
            }
            _ => {}
        }
        off = end;
    }
    let json_bytes = json_bytes.ok_or(ThumbError::Invalid("missing json"))?;
    let text = std::str::from_utf8(json_bytes).map_err(|_| ThumbError::Invalid("json utf8"))?;
    let text = text.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    // Bound parser output/amplification and honor the deadline BEFORE json::parse.
    scan_json_budget(text, deadline)?;
    let root = json::parse(text).map_err(|_| ThumbError::Invalid("json"))?;
    deadline.check()?;

    let version = root
        .get("asset")
        .and_then(|asset| asset.get("version"))
        .and_then(Json::as_str)
        .ok_or(ThumbError::Invalid("asset"))?;
    if !version.starts_with("2.") {
        return Err(ThumbError::Invalid("asset"));
    }

    let buffers = field_array(&root, "buffers").ok_or(ThumbError::Invalid("buffers"))?;
    if buffers.is_empty() {
        return Err(ThumbError::NoGeometry);
    }
    if buffers.len() > MAX_BUFFERS {
        return Err(ThumbError::TooLarge);
    }
    let required = field_array(&root, "extensionsRequired")
        .is_some_and(|exts| exts.iter().any(|e| e.as_str() == Some(MESHOPT)));
    let bin = bin.ok_or(ThumbError::Invalid("missing bin"))?;
    let mut sizes = Vec::with_capacity(buffers.len());
    let mut declared_total = 0usize;
    for (i, b) in buffers.iter().enumerate() {
        if b.get("uri").is_some() {
            return Err(ThumbError::Invalid("external buffer"));
        }
        let len = opt_index(b, "byteLength")?.ok_or(ThumbError::Invalid("buffer length"))?;
        let tagged = match b.get("extensions").and_then(|e| e.get(MESHOPT)) {
            None => false,
            Some(ext) => ext
                .get("fallback")
                .and_then(Json::as_bool)
                .ok_or(ThumbError::Invalid("meshopt fallback"))?,
        };
        // One actual BIN; every later URI-less buffer is a logical placeholder
        // only in a meshopt-required GLB. Optional external fallback is unsupported.
        if (i == 0 && (tagged || len > bin.len())) || (i != 0 && !required) {
            return Err(ThumbError::Invalid("buffer range"));
        }
        declared_total = declared_total
            .checked_add(len)
            .ok_or(ThumbError::TooLarge)?;
        if declared_total > MAX_LOGICAL_BYTES {
            return Err(ThumbError::TooLarge);
        }
        sizes.push(len);
    }
    let buffer = &bin[..sizes[0]];

    let json_views = field_array(&root, "bufferViews").ok_or(ThumbError::Invalid("bufferViews"))?;
    if json_views.len() > MAX_BUFFER_VIEWS {
        return Err(ThumbError::TooLarge);
    }
    let mut views = Vec::with_capacity(json_views.len());
    let mut compressed_ranges = Vec::new();
    let mut placeholders_used = vec![false; sizes.len()];
    for (i, view) in json_views.iter().enumerate() {
        if i % 1024 == 0 {
            deadline.check()?;
        }
        let dest = opt_index(view, "buffer")?.ok_or(ThumbError::Invalid("buffer index"))?;
        let dest_len = *sizes.get(dest).ok_or(ThumbError::Invalid("buffer index"))?;
        let offset = opt_index(view, "byteOffset")?.unwrap_or(0);
        let len = opt_index(view, "byteLength")?.ok_or(ThumbError::Invalid("bufferView length"))?;
        let end = offset
            .checked_add(len)
            .ok_or(ThumbError::Invalid("bufferView range"))?;
        if end > dest_len {
            return Err(ThumbError::Invalid("bufferView range"));
        }
        let stride = opt_index(view, "byteStride")?;
        if stride.is_some_and(|s| s == 0 || s > 64 * 1024) {
            return Err(ThumbError::Invalid("byteStride"));
        }
        let storage = match view.get("extensions").and_then(|e| e.get(MESHOPT)) {
            None if dest == 0 => ViewStorage::Bin(offset..end),
            None => return Err(ThumbError::Invalid("uncompressed placeholder view")),
            Some(ext) => {
                let comp = parse_compressed(ext, len, stride, buffer.len())?;
                compressed_ranges.push((dest, offset, end));
                placeholders_used[dest] = true;
                ViewStorage::Meshopt(comp)
            }
        };
        views.push(View {
            storage,
            len,
            stride,
        });
    }
    // Same nonoverlapping destination/source rules as the viewer: no ambiguous
    // decoded ranges and no encoded bytes in a destination range of the real BIN.
    if placeholders_used.iter().skip(1).any(|used| !used) {
        return Err(ThumbError::Invalid("unused meshopt placeholder"));
    }
    compressed_ranges.sort_unstable();
    if compressed_ranges
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0 && pair[0].2 > pair[1].1)
    {
        return Err(ThumbError::Invalid("overlapping meshopt views"));
    }
    let physical = &compressed_ranges[..compressed_ranges.partition_point(|r| r.0 == 0)];
    for view in &views {
        if let ViewStorage::Meshopt(comp) = &view.storage {
            let at = physical.partition_point(|r| r.2 <= comp.source.start);
            if physical.get(at).is_some_and(|r| r.1 < comp.source.end) {
                return Err(ThumbError::Invalid("overlapping meshopt source"));
            }
        }
    }

    let json_accs = field_array(&root, "accessors").ok_or(ThumbError::Invalid("accessors"))?;
    if json_accs.len() > MAX_ACCESSORS {
        return Err(ThumbError::TooLarge);
    }
    let quantized_positions = ["extensionsUsed", "extensionsRequired"].iter().any(|key| {
        field_array(&root, key).is_some_and(|exts| {
            exts.iter()
                .any(|ext| ext.as_str() == Some("KHR_mesh_quantization"))
        })
    });
    let mut accessors = Vec::with_capacity(json_accs.len());
    for (i, acc) in json_accs.iter().enumerate() {
        if i % 1024 == 0 {
            deadline.check()?;
        }
        let view = opt_index(acc, "bufferView")?;
        if let Some(v) = view {
            if v >= views.len() {
                return Err(ThumbError::Invalid("accessor view"));
            }
        }
        let offset = opt_index(acc, "byteOffset")?.unwrap_or(0);
        let count = as_index(
            acc.get("count")
                .ok_or(ThumbError::Invalid("accessor count"))?,
        )?;
        if count > MAX_ACCESSOR_COUNT {
            return Err(ThumbError::TooLarge);
        }
        let comp = u32::try_from(as_index(
            acc.get("componentType")
                .ok_or(ThumbError::Invalid("accessor componentType"))?,
        )?)
        .map_err(|_| ThumbError::Invalid("accessor componentType"))?;
        let ty = match acc.get("type").and_then(Json::as_str) {
            Some("SCALAR") => Ty::Scalar,
            Some("VEC2") => Ty::Vec2,
            Some("VEC3") => Ty::Vec3,
            Some("VEC4") => Ty::Vec4,
            Some("MAT2") => Ty::Mat2,
            Some("MAT3") => Ty::Mat3,
            Some("MAT4") => Ty::Mat4,
            _ => return Err(ThumbError::Invalid("accessor type")),
        };
        accessors.push(Accessor {
            view,
            offset,
            count,
            comp,
            ty,
            sparse: acc.get("sparse").is_some(),
            normalized: match acc.get("normalized") {
                None => false,
                Some(value) => value
                    .as_bool()
                    .ok_or(ThumbError::Invalid("accessor normalized"))?,
            },
        });
    }

    let mut materials = Vec::new();
    if let Some(json_mats) = field_array(&root, "materials") {
        if json_mats.len() > MAX_MATERIALS {
            return Err(ThumbError::TooLarge);
        }
        for mat in json_mats {
            let color = mat
                .get("pbrMetallicRoughness")
                .and_then(|pbr| pbr.get("baseColorFactor"))
                .map(parse_color)
                .transpose()?
                .unwrap_or([0.72, 0.76, 0.82]);
            materials.push(color);
        }
    }

    let json_meshes = field_array(&root, "meshes").ok_or(ThumbError::Invalid("meshes"))?;
    if json_meshes.len() > MAX_MESHES {
        return Err(ThumbError::TooLarge);
    }
    let json_nodes = match field_array(&root, "nodes") {
        Some(nodes) => {
            if nodes.len() > MAX_NODES {
                return Err(ThumbError::TooLarge);
            }
            nodes
        }
        None => &[],
    };
    let json_scenes = field_array(&root, "scenes").ok_or(ThumbError::Invalid("scenes"))?;
    if json_scenes.is_empty() || json_scenes.len() > MAX_SCENES {
        return Err(ThumbError::Invalid("scenes"));
    }
    let scene_index = opt_index(&root, "scene")?.unwrap_or(0);
    let scene_json = json_scenes
        .get(scene_index)
        .ok_or(ThumbError::Invalid("scene index"))?;
    let roots = scene_json
        .get("nodes")
        .and_then(array)
        .ok_or(ThumbError::Invalid("scene nodes"))?;
    if roots.len() > MAX_NODES {
        return Err(ThumbError::TooLarge);
    }

    let mut glb = Glb {
        views,
        accessors,
        buffer,
        decoded_bytes: Cell::new(0),
        materials,
        quantized_positions,
        deadline,
        scene: Scene {
            positions: Vec::new(),
            triangles: Vec::new(),
            min: [f32::INFINITY; 3],
            max: [f32::NEG_INFINITY; 3],
        },
        primitives: 0,
    };
    let mut stack: Vec<(usize, Mat4, usize)> = Vec::new();
    for root_node in roots.iter().rev() {
        stack.push((as_index(root_node)?, IDENTITY, 0));
    }
    let mut visited = 0usize;
    while let Some((node_index, parent, depth)) = stack.pop() {
        deadline.check()?;
        if depth > MAX_NODE_DEPTH {
            return Err(ThumbError::TooLarge);
        }
        visited += 1;
        if visited > MAX_NODES || stack.len() > MAX_NODES {
            return Err(ThumbError::TooLarge);
        }
        let node = json_nodes
            .get(node_index)
            .ok_or(ThumbError::Invalid("node index"))?;
        let world = mat_mul(&parent, &node_matrix(node)?);
        if let Some(mesh_value) = node.get("mesh") {
            let mesh_index = as_index(mesh_value)?;
            let mesh = json_meshes
                .get(mesh_index)
                .ok_or(ThumbError::Invalid("mesh index"))?;
            let primitives = mesh
                .get("primitives")
                .and_then(array)
                .ok_or(ThumbError::Invalid("primitives"))?;
            if primitives.len() > MAX_PRIMITIVES {
                return Err(ThumbError::TooLarge);
            }
            for primitive in primitives {
                deadline.check()?;
                glb.primitives += 1;
                if glb.primitives > MAX_PRIMITIVES {
                    return Err(ThumbError::TooLarge);
                }
                glb.add_primitive(primitive, &world, mesh_index)?;
            }
        }
        if let Some(children) = node.get("children") {
            let children = array(children).ok_or(ThumbError::Invalid("children"))?;
            if children.len() > MAX_NODES || depth == MAX_NODE_DEPTH && !children.is_empty() {
                return Err(ThumbError::TooLarge);
            }
            for child in children.iter().rev() {
                stack.push((as_index(child)?, world, depth + 1));
            }
        }
    }
    if glb.scene.triangles.is_empty() || glb.scene.positions.is_empty() {
        return Err(ThumbError::NoGeometry);
    }
    Ok(glb.scene)
}

impl Glb<'_> {
    fn add_primitive(
        &mut self,
        primitive: &Json,
        world: &Mat4,
        mesh_index: usize,
    ) -> Result<(), ThumbError> {
        if opt_index(primitive, "mode")?.unwrap_or(4) != 4 {
            return Ok(());
        }
        let attributes = primitive
            .get("attributes")
            .ok_or(ThumbError::Invalid("attributes"))?;
        let position_index = as_index(
            attributes
                .get("POSITION")
                .ok_or(ThumbError::Invalid("position"))?,
        )?;
        let local = self.read_positions(position_index)?;
        if local.is_empty() {
            return Ok(());
        }
        let base = self.scene.positions.len();
        if base + local.len() > MAX_VERTICES {
            return Err(ThumbError::TooLarge);
        }
        let color = match opt_index(primitive, "material")? {
            Some(index) => *self
                .materials
                .get(index)
                .ok_or(ThumbError::Invalid("material index"))?,
            None => PALETTE[mesh_index % PALETTE.len()],
        };
        let color = pack_color(color);
        let indices = match primitive.get("indices") {
            Some(value) => Some(self.read_indices(as_index(value)?)?),
            None => None,
        };
        let triangle_count = match &indices {
            Some(list) => {
                if list.len() % 3 != 0 {
                    return Err(ThumbError::Invalid("index count"));
                }
                list.len() / 3
            }
            None => {
                if local.len() % 3 != 0 {
                    return Err(ThumbError::Invalid("vertex count"));
                }
                local.len() / 3
            }
        };
        if triangle_count == 0 {
            return Ok(());
        }
        if self.scene.triangles.len() + triangle_count > MAX_TRIANGLES {
            return Err(ThumbError::TooLarge);
        }
        let base_u32 = base as u32;
        for (i, point) in local.iter().enumerate() {
            if i % 4096 == 0 {
                self.deadline.check()?;
            }
            let p = transform_point(world, *point)?;
            for axis in 0..3 {
                self.scene.min[axis] = self.scene.min[axis].min(p[axis]);
                self.scene.max[axis] = self.scene.max[axis].max(p[axis]);
            }
            self.scene.positions.push(p);
        }
        for t in 0..triangle_count {
            if t % 4096 == 0 {
                self.deadline.check()?;
            }
            let mut tri = [0u32; 3];
            for k in 0..3 {
                let index = match &indices {
                    Some(list) => list[t * 3 + k] as usize,
                    None => t * 3 + k,
                };
                if index >= local.len() {
                    return Err(ThumbError::Invalid("index range"));
                }
                tri[k] = base_u32 + index as u32;
            }
            self.scene.triangles.push(Tri { v: tri, color });
        }
        Ok(())
    }

    fn read_positions(&self, index: usize) -> Result<Vec<[f32; 3]>, ThumbError> {
        let acc = self
            .accessors
            .get(index)
            .ok_or(ThumbError::Invalid("position accessor"))?;
        if acc.ty != Ty::Vec3 || acc.sparse {
            return Err(ThumbError::Invalid("position accessor"));
        }
        let size = match acc.comp {
            5126 if !acc.normalized => 4,
            5120 | 5121 if self.quantized_positions => 1,
            5122 | 5123 if self.quantized_positions => 2,
            _ => return Err(ThumbError::Invalid("position componentType")),
        };
        if acc.count > MAX_VERTICES {
            return Err(ThumbError::TooLarge);
        }
        let (bytes, base, stride) = self.accessor_data(acc, size * 3, false)?;
        let read = |p| -> f32 {
            let value = match acc.comp {
                5120 => bytes[p] as i8 as f32,
                5121 => bytes[p] as f32,
                5122 => i16::from_le_bytes([bytes[p], bytes[p + 1]]) as f32,
                5123 => u16::from_le_bytes([bytes[p], bytes[p + 1]]) as f32,
                _ => f32_le(bytes, p),
            };
            if !acc.normalized {
                return value;
            }
            match acc.comp {
                5120 => (value / 127.0).max(-1.0),
                5121 => value / 255.0,
                5122 => (value / 32767.0).max(-1.0),
                5123 => value / 65535.0,
                _ => value,
            }
        };
        let mut out = Vec::with_capacity(acc.count);
        for i in 0..acc.count {
            if i % 4096 == 0 {
                self.deadline.check()?;
            }
            let p = base + i * stride;
            let x = read(p);
            let y = read(p + size);
            let z = read(p + size * 2);
            if !(x.is_finite() && y.is_finite() && z.is_finite()) {
                return Err(ThumbError::Invalid("position value"));
            }
            out.push([x, y, z]);
        }
        Ok(out)
    }

    fn read_indices(&self, index: usize) -> Result<Vec<u32>, ThumbError> {
        let acc = self
            .accessors
            .get(index)
            .ok_or(ThumbError::Invalid("index accessor"))?;
        if acc.ty != Ty::Scalar || acc.sparse || acc.normalized || acc.count > MAX_ACCESSOR_COUNT {
            return Err(ThumbError::Invalid("index accessor"));
        }
        let size = match acc.comp {
            5121 => 1,
            5123 => 2,
            5125 => 4,
            _ => return Err(ThumbError::Invalid("index componentType")),
        };
        let (bytes, base, stride) = self.accessor_data(acc, size, true)?;
        let mut out = Vec::with_capacity(acc.count);
        for i in 0..acc.count {
            if i % 4096 == 0 {
                self.deadline.check()?;
            }
            let p = base + i * stride;
            let value = match size {
                1 => bytes[p] as u32,
                2 => u16::from_le_bytes([bytes[p], bytes[p + 1]]) as u32,
                _ => u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]),
            };
            out.push(value);
        }
        Ok(out)
    }

    fn accessor_data(
        &self,
        acc: &Accessor,
        elem: usize,
        indices: bool,
    ) -> Result<(&[u8], usize, usize), ThumbError> {
        let view_index = acc.view.ok_or(ThumbError::Invalid("accessor view"))?;
        let view = self
            .views
            .get(view_index)
            .ok_or(ThumbError::Invalid("accessor view"))?;
        let stride = view.stride.unwrap_or(elem);
        if stride < elem {
            return Err(ThumbError::Invalid("accessor stride"));
        }
        let base = acc.offset;
        let end = if acc.count == 0 {
            base
        } else {
            base.checked_add(
                (acc.count - 1)
                    .checked_mul(stride)
                    .ok_or(ThumbError::Invalid("accessor range"))?,
            )
            .and_then(|v| v.checked_add(elem))
            .ok_or(ThumbError::Invalid("accessor range"))?
        };
        if end > view.len || base > view.len {
            return Err(ThumbError::Invalid("accessor range"));
        }
        // Decode lazily only the POSITION/index views needed by the thumbnail.
        // Unused textures, normals, UVs and animations never allocate decoded data.
        let bytes = match &view.storage {
            ViewStorage::Bin(range) => self
                .buffer
                .get(range.clone())
                .ok_or(ThumbError::Invalid("bufferView range"))?,
            ViewStorage::Meshopt(comp) => {
                if comp.stride != stride
                    || (indices && comp.mode == codec::Mode::Attributes)
                    || (!indices && comp.mode != codec::Mode::Attributes)
                    || (!indices
                        && matches!(
                            comp.filter,
                            codec::Filter::Octahedral | codec::Filter::Quaternion
                        ))
                {
                    return Err(ThumbError::Invalid("meshopt accessor layout"));
                }
                if let Some(decoded) = comp.decoded.get() {
                    decoded
                } else {
                    self.deadline.check()?;
                    let new_total = self
                        .decoded_bytes
                        .get()
                        .checked_add(view.len)
                        .ok_or(ThumbError::TooLarge)?;
                    if view.len > MAX_MESHOPT_VIEW_BYTES || new_total > MAX_MESHOPT_TOTAL_BYTES {
                        return Err(ThumbError::TooLarge);
                    }
                    let source = self
                        .buffer
                        .get(comp.source.clone())
                        .ok_or(ThumbError::Invalid("compressed range"))?;
                    let mut decoded = Vec::new();
                    decoded
                        .try_reserve_exact(view.len)
                        .map_err(|_| ThumbError::TooLarge)?;
                    decoded.resize(view.len, 0);
                    decode_compressed(comp, source, &mut decoded)?;
                    self.deadline.check()?;
                    self.decoded_bytes.set(new_total);
                    comp.decoded
                        .set(decoded)
                        .map_err(|_| ThumbError::Invalid("meshopt cache"))?;
                    comp.decoded
                        .get()
                        .ok_or(ThumbError::Invalid("meshopt cache"))?
                }
            }
        };
        Ok((bytes, base, stride))
    }
}

fn parse_compressed(
    ext: &Json,
    len: usize,
    parent_stride: Option<usize>,
    bin_len: usize,
) -> Result<Compressed, ThumbError> {
    let invalid = ThumbError::Invalid("meshopt metadata");
    if opt_index(ext, "buffer")? != Some(0) {
        return Err(invalid);
    }
    let start = opt_index(ext, "byteOffset")?.unwrap_or(0);
    let source_len = opt_index(ext, "byteLength")?.ok_or(invalid)?;
    let end = start.checked_add(source_len).ok_or(invalid)?;
    if source_len == 0 || end > bin_len {
        return Err(ThumbError::Invalid("compressed range"));
    }
    let count = opt_index(ext, "count")?.ok_or(invalid)?;
    let stride = opt_index(ext, "byteStride")?.ok_or(invalid)?;
    let mode = codec::Mode::parse(ext.get("mode").and_then(Json::as_str).ok_or(invalid)?)
        .map_err(|_| invalid)?;
    let filter = match ext.get("filter") {
        None => codec::Filter::None,
        Some(v) => codec::Filter::parse(v.as_str().ok_or(invalid)?).map_err(|_| invalid)?,
    };
    // Same checked mode/count/stride/filter layout rules as the proven viewer.
    codec::BufferView::new(mode, filter, count, stride).map_err(|_| invalid)?;
    if count.checked_mul(stride) != Some(len) || parent_stride.is_some_and(|n| n != stride) {
        return Err(invalid);
    }
    Ok(Compressed {
        source: start..end,
        mode,
        filter,
        count,
        stride,
        decoded: OnceCell::new(),
    })
}

// Raw codec accepts v0 and v1 exactly like the installed pure Rust Viewer.
// Caller owns a bounded byte slice; no FFI or compiler runtime required.
fn decode_compressed(
    comp: &Compressed,
    source: &[u8],
    decoded: &mut [u8],
) -> Result<(), ThumbError> {
    let mut ws = Workspace::default();
    let invalid = ThumbError::Invalid("meshopt compressed data");
    match comp.mode {
        codec::Mode::Attributes => {
            codec::decode_vertex_buffer_into(decoded, comp.count, comp.stride, source, &mut ws)
        }
        codec::Mode::Triangles => {
            codec::decode_index_buffer_into(decoded, comp.count, comp.stride, source, &mut ws)
        }
        codec::Mode::Indices => {
            codec::decode_index_sequence_into(decoded, comp.count, comp.stride, source, &mut ws)
        }
    }
    .map_err(|_| invalid)?;
    match comp.filter {
        codec::Filter::None => Ok(()),
        // A geometry-only thumbnail never requests normals or quaternions.
        codec::Filter::Octahedral | codec::Filter::Quaternion => return Err(invalid),
        codec::Filter::Exponential => {
            codec::decode_filter_exp(decoded, comp.count, comp.stride, &mut ws)
        }
    }
    .map_err(|_| invalid)
}

// Bounded pre-scan for json.rs: counts JSON values/keys (including every
// container and string), enforces nesting depth and checks the deadline.
// String content and escapes are skipped so text inside strings is not counted.
fn scan_json_budget(text: &str, deadline: Deadline) -> Result<(), ThumbError> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut values = 0usize;
    let mut depth = 0usize;
    let mut steps = 0usize;
    while i < bytes.len() {
        steps += 1;
        if steps & 0xFFF == 0 {
            deadline.check()?;
        }
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'"' => {
                values += 1;
                if values > MAX_JSON_VALUES {
                    return Err(ThumbError::TooLarge);
                }
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        _ => {
                            if i & 0xFFF == 0 {
                                deadline.check()?;
                            }
                            i += 1;
                        }
                    }
                }
                if !closed {
                    return Err(ThumbError::Invalid("json string"));
                }
            }
            b'{' | b'[' => {
                values += 1;
                if values > MAX_JSON_VALUES {
                    return Err(ThumbError::TooLarge);
                }
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return Err(ThumbError::Invalid("json depth"));
                }
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b':' | b',' => i += 1,
            _ => {
                values += 1;
                if values > MAX_JSON_VALUES {
                    return Err(ThumbError::TooLarge);
                }
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if matches!(
                        b,
                        b' ' | b'\t'
                            | b'\n'
                            | b'\r'
                            | b','
                            | b']'
                            | b'}'
                            | b':'
                            | b'{'
                            | b'['
                            | b'"'
                    ) {
                        break;
                    }
                    if i & 0xFFF == 0 {
                        deadline.check()?;
                    }
                    i += 1;
                }
            }
        }
    }
    deadline.check()
}

fn le_u32(data: &[u8], offset: usize) -> Result<u32, ThumbError> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or(ThumbError::Invalid("truncated"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn f32_le(data: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn array(value: &Json) -> Option<&[Json]> {
    match value {
        Json::Arr(items) => Some(items),
        _ => None,
    }
}

fn field_array<'a>(root: &'a Json, key: &str) -> Option<&'a [Json]> {
    root.get(key).and_then(array)
}

fn as_index(value: &Json) -> Result<usize, ThumbError> {
    value
        .as_i64()
        .filter(|v| *v >= 0)
        .map(|v| v as usize)
        .ok_or(ThumbError::Invalid("index"))
}

fn opt_index(obj: &Json, key: &str) -> Result<Option<usize>, ThumbError> {
    match obj.get(key) {
        Some(value) => Ok(Some(as_index(value)?)),
        None => Ok(None),
    }
}

fn float(value: &Json) -> Result<f32, ThumbError> {
    let n = value.as_f64().ok_or(ThumbError::Invalid("number"))?;
    if !n.is_finite() {
        return Err(ThumbError::Invalid("number"));
    }
    let n = n as f32;
    if n.is_finite() {
        Ok(n)
    } else {
        Err(ThumbError::Invalid("number"))
    }
}

fn opt_vec3(obj: &Json, key: &str) -> Result<Option<[f32; 3]>, ThumbError> {
    let Some(value) = obj.get(key) else {
        return Ok(None);
    };
    let items = array(value).ok_or(ThumbError::Invalid("vector"))?;
    if items.len() != 3 {
        return Err(ThumbError::Invalid("vector"));
    }
    Ok(Some([
        float(&items[0])?,
        float(&items[1])?,
        float(&items[2])?,
    ]))
}

fn opt_vec4(obj: &Json, key: &str) -> Result<Option<[f32; 4]>, ThumbError> {
    let Some(value) = obj.get(key) else {
        return Ok(None);
    };
    let items = array(value).ok_or(ThumbError::Invalid("rotation"))?;
    if items.len() != 4 {
        return Err(ThumbError::Invalid("rotation"));
    }
    Ok(Some([
        float(&items[0])?,
        float(&items[1])?,
        float(&items[2])?,
        float(&items[3])?,
    ]))
}

fn parse_color(value: &Json) -> Result<[f32; 3], ThumbError> {
    let items = array(value).ok_or(ThumbError::Invalid("color"))?;
    if items.len() < 3 {
        return Err(ThumbError::Invalid("color"));
    }
    Ok([
        float(&items[0])?.clamp(0.0, 1.0),
        float(&items[1])?.clamp(0.0, 1.0),
        float(&items[2])?.clamp(0.0, 1.0),
    ])
}

fn pack_color(color: [f32; 3]) -> [u8; 3] {
    [
        (color[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (color[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
        (color[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8,
    ]
}

fn node_matrix(node: &Json) -> Result<Mat4, ThumbError> {
    if let Some(value) = node.get("matrix") {
        let items = array(value).ok_or(ThumbError::Invalid("matrix"))?;
        if items.len() != 16 {
            return Err(ThumbError::Invalid("matrix"));
        }
        let mut m = IDENTITY;
        for c in 0..4 {
            for r in 0..4 {
                m[c][r] = float(&items[c * 4 + r])?;
            }
        }
        return Ok(m);
    }
    let t = opt_vec3(node, "translation")?.unwrap_or([0.0; 3]);
    let mut q = opt_vec4(node, "rotation")?.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = opt_vec3(node, "scale")?.unwrap_or([1.0; 3]);
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !len.is_finite() {
        return Err(ThumbError::Invalid("rotation"));
    }
    if len > 1e-8 {
        for v in &mut q {
            *v /= len;
        }
    } else {
        q = [0.0, 0.0, 0.0, 1.0];
    }
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let r = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y + z * w),
            2.0 * (x * z - y * w),
            0.0,
        ],
        [
            2.0 * (x * y - z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z + x * w),
            0.0,
        ],
        [
            2.0 * (x * z + y * w),
            2.0 * (y * z - x * w),
            1.0 - 2.0 * (x * x + y * y),
            0.0,
        ],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let scale = [
        [s[0], 0.0, 0.0, 0.0],
        [0.0, s[1], 0.0, 0.0],
        [0.0, 0.0, s[2], 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let mut translate = IDENTITY;
    translate[3][0] = t[0];
    translate[3][1] = t[1];
    translate[3][2] = t[2];
    Ok(mat_mul(&translate, &mat_mul(&r, &scale)))
}

fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += a[k][r] * b[c][k];
            }
            out[c][r] = sum;
        }
    }
    out
}

fn transform_point(m: &Mat4, p: [f32; 3]) -> Result<[f32; 3], ThumbError> {
    let v = [p[0], p[1], p[2], 1.0f32];
    let mut out = [0.0f32; 4];
    for r in 0..4 {
        let mut sum = 0.0f32;
        for c in 0..4 {
            sum += m[c][r] * v[c];
        }
        out[r] = sum;
    }
    if !out.iter().all(|v| v.is_finite()) {
        return Err(ThumbError::Invalid("transform"));
    }
    let w = out[3];
    if (w - 1.0).abs() > 1e-5 {
        if w.abs() < 1e-6 {
            return Err(ThumbError::Invalid("transform"));
        }
        out[0] /= w;
        out[1] /= w;
        out[2] /= w;
    }
    Ok([out[0], out[1], out[2]])
}

struct Camera {
    position: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    forward: [f32; 3],
    tan_half: f32,
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len < 1e-8 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

fn rasterize(scene: &Scene, size: u32, deadline: Deadline) -> Result<Thumbnail, ThumbError> {
    let out = size as usize;
    // 2x supersampling for the common <=256 px shell sizes; capped at 512² internal.
    let ss = if out <= 256 { 2 } else { 1 };
    let n = out * ss;
    let mut pixels = vec![0u8; n * n * 4];
    // Stores 1/view_z so perspective-correct depth increases toward the camera.
    let mut depth = vec![0.0f32; n * n];
    for y in 0..n {
        if y % 64 == 0 {
            deadline.check()?;
        }
        let t = y as f32 / (n.saturating_sub(1).max(1)) as f32;
        let top = 36.0f32;
        let bottom = 20.0f32;
        let v = (top + (bottom - top) * t + 0.5) as u8;
        let row = &mut pixels[y * n * 4..(y + 1) * n * 4];
        for pixel in row.chunks_exact_mut(4) {
            pixel[0] = v;
            pixel[1] = v;
            pixel[2] = v;
            pixel[3] = 255;
        }
    }

    let center = [
        (scene.min[0] + scene.max[0]) * 0.5,
        (scene.min[1] + scene.max[1]) * 0.5,
        (scene.min[2] + scene.max[2]) * 0.5,
    ];
    let extent = [
        scene.max[0] - scene.min[0],
        scene.max[1] - scene.min[1],
        scene.max[2] - scene.min[2],
    ];
    let radius =
        0.5 * (extent[0] * extent[0] + extent[1] * extent[1] + extent[2] * extent[2]).sqrt();
    if !radius.is_finite() || radius < 1e-6 {
        return Err(ThumbError::NoGeometry);
    }
    let fov = 32.0f32.to_radians();
    let view_dir = normalize([0.55, 0.42, 0.72]).ok_or(ThumbError::Invalid("camera"))?;
    let distance = radius / (fov * 0.5).sin() * 1.06;
    let position = [
        center[0] + view_dir[0] * distance,
        center[1] + view_dir[1] * distance,
        center[2] + view_dir[2] * distance,
    ];
    let forward = normalize(sub(center, position)).ok_or(ThumbError::Invalid("camera"))?;
    let right = normalize(cross(forward, [0.0, 1.0, 0.0]))
        .or_else(|| normalize(cross(forward, [1.0, 0.0, 0.0])))
        .ok_or(ThumbError::Invalid("camera"))?;
    let up = cross(right, forward);
    let camera = Camera {
        position,
        right,
        up,
        forward,
        tan_half: (fov * 0.5).tan(),
    };
    let light1 = normalize([0.35, 0.80, 0.50]).unwrap_or([0.0, 1.0, 0.0]);
    let light2 = normalize([-0.55, 0.15, 0.35]).unwrap_or([-1.0, 0.0, 0.0]);

    for (i, tri) in scene.triangles.iter().enumerate() {
        if i & 255 == 0 {
            deadline.check()?;
        }
        let p0 = scene.positions[tri.v[0] as usize];
        let p1 = scene.positions[tri.v[1] as usize];
        let p2 = scene.positions[tri.v[2] as usize];
        let Some((v0, s0)) = project(&camera, p0, n as f32) else {
            continue;
        };
        let Some((v1, s1)) = project(&camera, p1, n as f32) else {
            continue;
        };
        let Some((v2, s2)) = project(&camera, p2, n as f32) else {
            continue;
        };
        let Some(mut normal) = normalize(cross(sub(p1, p0), sub(p2, p0))) else {
            continue;
        };
        let centroid = [
            (p0[0] + p1[0] + p2[0]) / 3.0,
            (p0[1] + p1[1] + p2[1]) / 3.0,
            (p0[2] + p1[2] + p2[2]) / 3.0,
        ];
        let toward = normalize(sub(camera.position, centroid)).unwrap_or(view_dir);
        if dot(normal, toward) < 0.0 {
            normal = [-normal[0], -normal[1], -normal[2]];
        }
        let light =
            0.24 + 0.70 * dot(normal, light1).max(0.0) + 0.16 * dot(normal, light2).max(0.0);
        let base = [
            tri.color[0] as f32 / 255.0,
            tri.color[1] as f32 / 255.0,
            tri.color[2] as f32 / 255.0,
        ];
        let srgb = [
            to_srgb(base[0] * light),
            to_srgb(base[1] * light),
            to_srgb(base[2] * light),
        ];
        let color = [
            (srgb[2] * 255.0 + 0.5) as u8,
            (srgb[1] * 255.0 + 0.5) as u8,
            (srgb[0] * 255.0 + 0.5) as u8,
            255u8,
        ];
        let area = edge(s0, s1, s2);
        if !area.is_finite() || area.abs() < 1e-6 {
            continue;
        }
        let inv = 1.0 / area;
        let max_px = (n - 1) as f32;
        let min_x = s0[0].min(s1[0]).min(s2[0]).floor().max(0.0).min(max_px) as i32;
        let max_x = s0[0].max(s1[0]).max(s2[0]).ceil().max(0.0).min(max_px) as i32;
        let min_y = s0[1].min(s1[1]).min(s2[1]).floor().max(0.0).min(max_px) as i32;
        let max_y = s0[1].max(s1[1]).max(s2[1]).ceil().max(0.0).min(max_px) as i32;
        if max_x < min_x || max_y < min_y {
            continue;
        }
        for y in min_y..=max_y {
            if y & 31 == 0 {
                deadline.check()?;
            }
            let py = y as f32 + 0.5;
            for x in min_x..=max_x {
                let p = [x as f32 + 0.5, py];
                let w0 = edge(s1, s2, p) * inv;
                let w1 = edge(s2, s0, p) * inv;
                let w2 = edge(s0, s1, p) * inv;
                if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                    continue;
                }
                let inv_z = w0 / v0[2] + w1 / v1[2] + w2 / v2[2];
                let idx = y as usize * n + x as usize;
                if inv_z > depth[idx] {
                    depth[idx] = inv_z;
                    let dst = idx * 4;
                    pixels[dst..dst + 4].copy_from_slice(&color);
                }
            }
        }
    }

    if ss == 1 {
        return Ok(Thumbnail {
            width: size,
            height: size,
            bgra: pixels,
        });
    }
    let mut out_pixels = vec![0u8; out * out * 4];
    for y in 0..out {
        if y % 32 == 0 {
            deadline.check()?;
        }
        for x in 0..out {
            let mut sum = [0u32; 3];
            for dy in 0..ss {
                for dx in 0..ss {
                    let src = ((y * ss + dy) * n + (x * ss + dx)) * 4;
                    for c in 0..3 {
                        sum[c] += pixels[src + c] as u32;
                    }
                }
            }
            let count = (ss * ss) as u32;
            let dst = (y * out + x) * 4;
            out_pixels[dst] = (sum[0] / count) as u8;
            out_pixels[dst + 1] = (sum[1] / count) as u8;
            out_pixels[dst + 2] = (sum[2] / count) as u8;
            out_pixels[dst + 3] = 255;
        }
    }
    Ok(Thumbnail {
        width: size,
        height: size,
        bgra: out_pixels,
    })
}

fn project(camera: &Camera, p: [f32; 3], n: f32) -> Option<([f32; 3], [f32; 2])> {
    let d = sub(p, camera.position);
    let vz = dot(d, camera.forward);
    if !vz.is_finite() || vz <= 1e-4 {
        return None;
    }
    let vx = dot(d, camera.right);
    let vy = dot(d, camera.up);
    let scale = 1.0 / (vz * camera.tan_half);
    let x = (vx * scale * 0.5 + 0.5) * n;
    let y = (1.0 - (vy * scale * 0.5 + 0.5)) * n;
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    Some(([vx, vy, vz], [x, y]))
}

fn edge(a: [f32; 2], b: [f32; 2], p: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn to_srgb(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fresh() -> Deadline {
        Deadline::after(Duration::from_secs(10))
    }

    fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut json = json.as_bytes().to_vec();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let mut bin = bin.to_vec();
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        let total = 12 + 8 + json.len() + 8 + bin.len();
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
        out.extend_from_slice(&json);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    fn cube_bin() -> Vec<u8> {
        let positions: [[f32; 3]; 8] = [
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        let indices: [u16; 36] = [
            0, 1, 2, 0, 2, 3, 4, 6, 5, 4, 7, 6, 0, 4, 5, 0, 5, 1, 1, 5, 6, 1, 6, 2, 2, 6, 7, 2, 7,
            3, 3, 7, 4, 3, 4, 0,
        ];
        let mut bin = Vec::new();
        for p in positions {
            for v in p {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        bin
    }

    const CUBE_JSON: &str = r#"{
        "asset":{"version":"2.0","extras":{"name":"Модель"}},
        "buffers":[{"byteLength":168}],
        "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":96},{"buffer":0,"byteOffset":96,"byteLength":72}],
        "accessors":[
            {"bufferView":0,"componentType":5126,"count":8,"type":"VEC3"},
            {"bufferView":1,"componentType":5123,"count":36,"type":"SCALAR"}
        ],
        "meshes":[{"name":"Куб","primitives":[{"attributes":{"POSITION":0},"indices":1,"material":0}]}],
        "materials":[{"pbrMetallicRoughness":{"baseColorFactor":[0.8,0.35,0.2,1.0]}}],
        "nodes":[{"name":"Куб","mesh":0}],
        "scenes":[{"nodes":[0]}],
        "scene":0
    }"#;

    // Mirrors the opaque vertical background gradient after 2x box filtering.
    fn expected_background(y: usize, out: usize, ss: usize) -> [u8; 4] {
        let n = out * ss;
        let row_value = |row: usize| -> u32 {
            let t = row as f32 / (n.saturating_sub(1).max(1)) as f32;
            (36.0f32 + (20.0f32 - 36.0f32) * t + 0.5) as u32
        };
        let mut sum = 0u32;
        for dy in 0..ss {
            sum += row_value(y * ss + dy);
        }
        // Every row has ss identical column samples; the box average is the row mean.
        let v = (sum / ss as u32) as u8;
        [v, v, v, 255]
    }

    #[test]
    fn quantized_positions_match_float_cube_with_stride_and_node_dequantization() {
        let original = cube_bin();
        let mut bin = Vec::new();
        for p in original[..96].chunks_exact(12) {
            for k in 0..3 {
                let v = f32_le(p, k * 4);
                bin.extend_from_slice(&((v + 1.0) as u16).to_le_bytes());
            }
            bin.extend_from_slice(&[0, 0]);
        }
        bin.extend_from_slice(&original[96..]);
        let quant = CUBE_JSON
            .replace(r#""asset":{"version":"2.0","extras":{"name":"Модель"}},"#, r#""asset":{"version":"2.0"},"extensionsUsed":["KHR_mesh_quantization"],"#)
            .replace(r#""byteLength":168"#, r#""byteLength":136"#)
            .replace(r#"{"buffer":0,"byteOffset":0,"byteLength":96}"#,r#"{"buffer":0,"byteOffset":0,"byteLength":64,"byteStride":8}"#)
            .replace(r#""byteOffset":96,"byteLength":72"#,r#""byteOffset":64,"byteLength":72"#)
            .replace(r#""componentType":5126,"count":8,"type":"VEC3"#,r#""componentType":5123,"count":8,"type":"VEC3"#)
            .replace(r#""nodes":[{"name":"Куб","mesh":0}]"#,r#""nodes":[{"name":"Куб","mesh":0,"translation":[-1,-1,-1]}]"#);
        let normal = render_glb(&glb(CUBE_JSON,&original), 64, fresh()).unwrap();
        let decoded = render_glb(&glb(&quant,&bin),64,fresh()).unwrap();
        assert_eq!(normal,decoded);
        let missing_extension = quant.replace(r#""extensionsUsed":["KHR_mesh_quantization"],"#, "");
        assert!(render_glb(&glb(&missing_extension,&bin),64,fresh()).is_err());
    }

    // Independent byte streams generated by meshopt C++ 0.7.0 in SM22,
    // interpreted here as 5 tightly-packed quantized U8x3+padding positions.
    const COMPRESSED_POS: &[u8] = &[
        161, 255, 0, 237, 12, 47, 210, 0, 171, 0, 131, 132, 0, 103, 0, 165, 166, 0, 35, 0, 67, 68,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120, 86, 52, 18, 0,
    ];
    const COMPRESSED_TRIS: &[u8] = &[
        225, 240, 16, 0, 118, 135, 86, 103, 120, 169, 134, 101, 137, 104, 152, 1, 105, 0, 0,
    ];
    const COMPRESSED_INDICES: &[u8] = &[209, 0, 4, 4, 0, 2, 8, 0, 0, 0, 0];

    fn meshopt_fixture(tagged: bool, triangle: bool, unused: bool) -> (String, Vec<u8>, Vec<u8>) {
        let encoded_indices = if triangle {
            COMPRESSED_TRIS
        } else {
            COMPRESSED_INDICES
        };
        let bin = [COMPRESSED_POS, encoded_indices].concat();
        let fallback = if tagged {
            r#","extensions":{"EXT_meshopt_compression":{"fallback":true}}"#
        } else {
            ""
        };
        let unused_view = if unused {
            // Valid metadata, intentionally invalid encoded bytes of an unused normal.
            r#",{"buffer":1,"byteOffset":32,"byteLength":4,"extensions":{"EXT_meshopt_compression":{"buffer":0,"byteOffset":0,"byteLength":1,"byteStride":4,"count":1,"mode":"ATTRIBUTES","filter":"OCTAHEDRAL"}}}"#
        } else {
            ""
        };
        let json = format!(
            r#"{{
            "asset":{{"version":"2.0"}},
            "extensionsRequired":["EXT_meshopt_compression","KHR_mesh_quantization"],
            "buffers":[{{"byteLength":{src_len}}},{{"byteLength":{dst_len}{fallback}}}],
            "bufferViews":[
                {{"buffer":1,"byteOffset":0,"byteLength":20,"byteStride":4,"extensions":{{"EXT_meshopt_compression":{{"buffer":0,"byteLength":{pos_len},"byteStride":4,"count":5,"mode":"ATTRIBUTES"}}}}}},
                {{"buffer":1,"byteOffset":20,"byteLength":12,"extensions":{{"EXT_meshopt_compression":{{"buffer":0,"byteOffset":{pos_len},"byteLength":{idx_len},"byteStride":2,"count":6,"mode":"{mode}"}}}}}}{unused_view}
            ],
            "accessors":[{{"bufferView":0,"componentType":5121,"count":5,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":6,"type":"SCALAR"}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}],
            "nodes":[{{"mesh":0}}],"scenes":[{{"nodes":[0]}}],"scene":0
        }}"#,
            src_len = bin.len(),
            dst_len = if unused { 36 } else { 32 },
            pos_len = COMPRESSED_POS.len(),
            idx_len = encoded_indices.len(),
            mode = if triangle { "TRIANGLES" } else { "INDICES" }
        );
        let vertices = [0x12345678u32, 1, 7, 0xdeadbeef, 88];
        let mut plain: Vec<u8> = vertices.into_iter().flat_map(u32::to_le_bytes).collect();
        let indices: [u16; 6] = if triangle {
            [0, 1, 2, 1, 3, 2]
        } else {
            [0, 1, 2, 2, 1, 3]
        };
        plain.extend(indices.into_iter().flat_map(u16::to_le_bytes));
        (json, bin, plain)
    }

    #[test]
    fn meshopt_thumbnail_matches_plain_and_skips_unused_views() {
        let plain_json = r#"{
            "asset":{"version":"2.0"},"extensionsRequired":["KHR_mesh_quantization"],
            "buffers":[{"byteLength":32}],
            "bufferViews":[{"buffer":0,"byteLength":20,"byteStride":4},{"buffer":0,"byteOffset":20,"byteLength":12}],
            "accessors":[{"bufferView":0,"componentType":5121,"count":5,"type":"VEC3"},{"bufferView":1,"componentType":5123,"count":6,"type":"SCALAR"}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
            "nodes":[{"mesh":0}],"scenes":[{"nodes":[0]}],"scene":0
        }"#;
        for tagged in [false, true] {
            for triangle in [false, true] {
                for unused in [false, true] {
                    let (json, bin, plain) = meshopt_fixture(tagged, triangle, unused);
                    let expected = render_glb(&glb(plain_json, &plain), 64, fresh()).unwrap();
                    let actual = render_glb(&glb(&json, &bin), 64, fresh()).unwrap();
                    assert_eq!(expected, actual);
                }
            }
        }
    }


    #[test]
    fn meshopt_huge_needed_view_rejected_before_decode_or_allocation() {
        let (json, bin, _) = meshopt_fixture(true, true, false);
        let big = MAX_MESHOPT_VIEW_BYTES + 4;
        let json = json
            .replace(r#""byteLength":32,"extensions""#, &format!(r#""byteLength":{},"extensions""#, big + 12))
            .replace(r#""byteLength":20,"byteStride":4"#, &format!(r#""byteLength":{big},"byteStride":4"#))
            .replace(r#""count":5,"mode":"ATTRIBUTES""#, &format!(r#""count":{},"mode":"ATTRIBUTES""#, big / 4))
            .replace(r#""byteOffset":20,"byteLength":12"#, &format!(r#""byteOffset":{big},"byteLength":12"#));
        assert_eq!(render_glb(&glb(&json, &bin), 64, fresh()), Err(ThumbError::TooLarge));
    }

    #[test]
    fn meshopt_invalid_metadata_stream_and_deadline_fail_closed() {
        let (json, mut bin, _) = meshopt_fixture(true, true, false);
        for bad in [
            json.replace(r#""count":5"#, r#""count":6"#),
            json.replace(
                r#""byteStride":4,"count":5"#,
                r#""byteStride":260,"count":5"#,
            ),
            json.replace(r#""mode":"ATTRIBUTES""#, r#""mode":"INVALID""#),
            json.replace(r#""buffer":0,"byteLength":"#, r#""buffer":1,"byteLength":"#),
            json.replace(
                r#""extensionsRequired":["EXT_meshopt_compression","KHR_mesh_quantization"]"#,
                r#""extensionsRequired":["KHR_mesh_quantization"]"#,
            ),
            json.replace(
                r#""byteOffset":20,"byteLength":12"#,
                r#""byteOffset":0,"byteLength":12"#,
            ),
            json.replace(
                r#""byteLength":32,"extensions""#,
                r#""byteLength":999999999,"extensions""#,
            ),
        ] {
            assert_ne!(bad, json);
            assert!(render_glb(&glb(&bad, &bin), 64, fresh()).is_err());
        }
        // Uncompressed view must never read placeholder bytes.
        let mut bad_root = json::parse(&json).unwrap();
        let Json::Obj(fields) = &mut bad_root else {
            panic!("fixture root")
        };
        let Json::Arr(views) = &mut fields
            .iter_mut()
            .find(|(k, _)| k == "bufferViews")
            .unwrap()
            .1
        else {
            panic!("fixture views")
        };
        let Json::Obj(view) = &mut views[0] else {
            panic!("fixture view")
        };
        view.retain(|(k, _)| k != "extensions");
        assert!(render_glb(&glb(&bad_root.stringify(), &bin), 64, fresh()).is_err());
        bin[0] = 0;
        assert!(render_glb(&glb(&json, &bin), 64, fresh()).is_err());
        assert_eq!(
            render_glb(&glb(&json, &bin), 64, Deadline::after(Duration::ZERO)),
            Err(ThumbError::Timeout)
        );
    }

    #[test]
    fn renders_synthetic_cube_deterministically() {
        let data = glb(CUBE_JSON, &cube_bin());
        let first = render_glb(&data, 128, fresh()).unwrap();
        let second = render_glb(&data, 128, fresh()).unwrap();
        assert_eq!(first, second);
        let out = 128usize;
        assert_eq!((first.width, first.height), (128, 128));
        assert_eq!(first.bgra.len(), out * out * 4);
        assert!(first.bgra.chunks_exact(4).all(|p| p[3] == 255));
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * out + x) * 4;
            [
                first.bgra[i],
                first.bgra[i + 1],
                first.bgra[i + 2],
                first.bgra[i + 3],
            ]
        };
        // Corners must be the exact opaque gray gradient, not geometry.
        assert_eq!(pixel(0, 0), expected_background(0, out, 2));
        assert_eq!(
            pixel(out - 1, out - 1),
            expected_background(out - 1, out, 2)
        );
        // The center is covered by the orange cube, not by background.
        let center = pixel(out / 2, out / 2);
        assert_ne!(center, expected_background(out / 2, out, 2));
        let mut geometry = 0usize;
        let mut colored = 0usize;
        for y in 0..out {
            let bg = expected_background(y, out, 2);
            for x in 0..out {
                let p = pixel(x, y);
                if p == bg {
                    continue;
                }
                geometry += 1;
                if p[2] > p[0].saturating_add(8) {
                    colored += 1;
                }
            }
        }
        assert!(
            geometry > 1_500 && geometry < out * out / 2,
            "cube silhouette must be a bounded part of the frame: {geometry}"
        );
        assert!(
            colored > 1_000 && colored <= geometry,
            "colored lit cube faces should be visible: {colored} of {geometry}"
        );
    }

    #[test]
    fn applies_trs_and_matrix_nodes_and_ignores_unused_accessors() {
        let trs_json = r#"{
            "asset":{"version":"2.0"},
            "buffers":[{"byteLength":168}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":96},{"buffer":0,"byteOffset":96,"byteLength":72}],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":8,"type":"VEC2"},
                {"bufferView":0,"componentType":5126,"count":8,"type":"VEC3","sparse":{"count":1,"indices":{"bufferView":0,"componentType":5123},"values":{"bufferView":0}}},
                {"bufferView":0,"componentType":5126,"count":8,"type":"VEC3"},
                {"bufferView":1,"componentType":5123,"count":36,"type":"SCALAR"}
            ],
            "meshes":[{"primitives":[{"attributes":{"POSITION":2},"indices":3}]}],
            "nodes":[{"mesh":0,"rotation":[0.0,0.3826834,0.0,0.9238795],"scale":[1.0,0.6,1.0],"translation":[0.5,0.0,0.0],"children":[1]},{"mesh":0,"scale":[0.2,0.2,0.2]}],
            "scenes":[{"nodes":[0]}],
            "scene":0
        }"#;
        let data = glb(trs_json, &cube_bin());
        let image = render_glb(&data, 96, fresh()).unwrap();
        assert_eq!(image.width, 96);

        let matrix_json = CUBE_JSON.replace(
            r#""nodes":[{"name":"Куб","mesh":0}]"#,
            r#""nodes":[{"name":"Куб","mesh":0,"matrix":[1,0,0,0,0,1,0,0,0,0,1,0,0.25,0.5,0,1]}]"#,
        );
        let data = glb(&matrix_json, &cube_bin());
        assert!(render_glb(&data, 96, fresh()).is_ok());

        let bad_matrix = CUBE_JSON.replace(
            r#""nodes":[{"name":"Куб","mesh":0}]"#,
            r#""nodes":[{"name":"Куб","mesh":0,"matrix":[1,0,0,0,0,1,0]}]"#,
        );
        assert!(render_glb(&glb(&bad_matrix, &cube_bin()), 96, fresh()).is_err());
    }

    #[test]
    fn rejects_malformed_and_oversized_glb() {
        let data = glb(CUBE_JSON, &cube_bin());
        assert!(render_glb(&[], 64, fresh()).is_err());
        assert!(render_glb(&data[..10], 64, fresh()).is_err());
        let mut bad_magic = data.clone();
        bad_magic[0] = b'X';
        assert!(render_glb(&bad_magic, 64, fresh()).is_err());
        let mut bad_len = data.clone();
        bad_len[8..12].copy_from_slice(&(u32::MAX).to_le_bytes());
        assert!(render_glb(&bad_len, 64, fresh()).is_err());

        let external = CUBE_JSON.replace(
            r#""buffers":[{"byteLength":168}]"#,
            r#""buffers":[{"byteLength":168,"uri":"C:/secret.glb"}]"#,
        );
        assert!(render_glb(&glb(&external, &cube_bin()), 64, fresh()).is_err());

        let bad_range = CUBE_JSON.replace(
            r#"{"bufferView":0,"componentType":5126,"count":8,"type":"VEC3"}"#,
            r#"{"bufferView":0,"componentType":5126,"count":9,"type":"VEC3"}"#,
        );
        assert!(render_glb(&glb(&bad_range, &cube_bin()), 64, fresh()).is_err());

        let too_many = CUBE_JSON.replace(
            r#"{"bufferView":0,"componentType":5126,"count":8,"type":"VEC3"}"#,
            &format!(
                r#"{{"bufferView":0,"componentType":5126,"count":{},"type":"VEC3"}}"#,
                MAX_ACCESSOR_COUNT + 1
            ),
        );
        assert_eq!(
            render_glb(&glb(&too_many, &cube_bin()), 64, fresh()),
            Err(ThumbError::TooLarge)
        );

        let mut bad_utf8 = glb(CUBE_JSON, &cube_bin());
        let json_start = 12 + 8;
        bad_utf8[json_start] = 0xFF;
        assert!(render_glb(&bad_utf8, 64, fresh()).is_err());

        let wrapped_component =
            CUBE_JSON.replace(r#""componentType":5126"#, r#""componentType":4294972422"#);
        assert_eq!(
            render_glb(&glb(&wrapped_component, &cube_bin()), 64, fresh()),
            Err(ThumbError::Invalid("accessor componentType"))
        );

        let giant_json = " ".repeat(MAX_JSON_BYTES + 1);
        assert_eq!(
            render_glb(&glb(&giant_json, &[]), 64, fresh()),
            Err(ThumbError::TooLarge)
        );
    }

    #[test]
    fn rejects_json_amplification_before_parsing() {
        // ~0.2 MiB of "[0,0,...]" would allocate >3 MiB of Json values before
        // hitting geometry limits; the pre-scan must reject it as TooLarge.
        let zeros = vec!["0"; MAX_JSON_VALUES + 1].join(",");
        let payload = format!(r#"{{"asset":{{"version":"2.0"}},"x":[{zeros}]}}"#);
        assert!(payload.len() < MAX_JSON_BYTES);
        let data = glb(&payload, &[]);
        assert_eq!(render_glb(&data, 64, fresh()), Err(ThumbError::TooLarge));
        assert_eq!(
            scan_json_budget(&payload, Deadline::after(Duration::ZERO)),
            Err(ThumbError::Timeout)
        );
    }

    #[test]
    fn json_scan_handles_strings_escapes_depth_and_errors() {
        // Thousands of brackets/commas/quotes inside an escaped JSON string
        // must count as one value, not as tokens or nesting.
        let unit = r#"\"[[[[[[0,0,0,0]]]]]]\\\""#;
        let body = unit.repeat(20_000);
        let json = CUBE_JSON.replace(r#""scene":0"#, &format!(r#""scene":0,"extras":"{body}""#));
        assert!(json.len() < MAX_JSON_BYTES);
        assert!(scan_json_budget(&json, fresh()).is_ok());
        assert!(render_glb(&glb(&json, &cube_bin()), 64, fresh()).is_ok());

        assert_eq!(
            scan_json_budget(r#"{"a":"unterminated"#, fresh()),
            Err(ThumbError::Invalid("json string"))
        );
        let deep = "[".repeat(MAX_JSON_DEPTH + 1) + &"]".repeat(MAX_JSON_DEPTH + 1);
        assert_eq!(
            scan_json_budget(&deep, fresh()),
            Err(ThumbError::Invalid("json depth"))
        );
        let huge = format!("[{}]", vec!["0"; MAX_JSON_VALUES].join(","));
        assert_eq!(scan_json_budget(&huge, fresh()), Err(ThumbError::TooLarge));
    }

    #[test]
    fn enforces_deadline_and_size_bounds() {
        let data = glb(CUBE_JSON, &cube_bin());
        assert_eq!(
            render_glb(&data, 64, Deadline::after(Duration::ZERO)),
            Err(ThumbError::Timeout)
        );
        assert_eq!(
            render_glb(&data, 0, fresh()),
            Err(ThumbError::Invalid("size"))
        );
        let capped = render_glb(&data, MAX_THUMBNAIL_SIZE * 4, fresh()).unwrap();
        assert_eq!(
            (capped.width, capped.height),
            (MAX_THUMBNAIL_SIZE, MAX_THUMBNAIL_SIZE)
        );
        assert_eq!(
            capped.bgra.len(),
            (MAX_THUMBNAIL_SIZE * MAX_THUMBNAIL_SIZE * 4) as usize
        );
    }

    #[test]
    fn reads_streams_with_hard_limit() {
        let bytes: &[u8] = b"0123456789";
        assert_eq!(
            read_limited(&mut Cursor::new(bytes), None, 5, fresh()),
            Err(ThumbError::TooLarge)
        );
        assert_eq!(
            read_limited(&mut Cursor::new(bytes), Some(100), 5, fresh()),
            Err(ThumbError::TooLarge)
        );
        assert_eq!(
            read_limited(&mut Cursor::new(bytes), Some(10), 10, fresh()).unwrap(),
            bytes.to_vec()
        );
        assert_eq!(
            read_limited(&mut Cursor::new(bytes), Some(0), 10, fresh()).unwrap(),
            bytes.to_vec()
        );
        assert_eq!(
            read_limited(
                &mut Cursor::new(bytes),
                None,
                10,
                Deadline::after(Duration::ZERO)
            ),
            Err(ThumbError::Timeout)
        );
        struct Liar;
        impl Read for Liar {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = i as u8;
                }
                Ok(buf.len())
            }
        }
        assert_eq!(
            read_limited(&mut Liar, Some(0), 1000, fresh()),
            Err(ThumbError::TooLarge)
        );
    }
}
