use crate::{
    i18n::{tr, tr_owned},
    model::{
        self, AlphaMode, Image, MaterialStyle, MaterialVariant, Model, ModelMeta, Part, Vertex,
        WrapMode, MAX_VERTICES,
    },
};
use gltf::json;
use gltf::json::accessor::{ComponentType, Type as AccessorType};
use gltf::json::material::AlphaMode as GltfAlphaMode;
use gltf::json::validation::Checked;
use std::collections::{HashMap, HashSet};
use std::path::Path;
#[path = "meshopt_decode.rs"]
mod meshopt_decode;

const MAX_TOTAL_BYTES: usize = 512 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_NODE_VISITS: usize = 1_000_000;
const MAX_VARIANTS: usize = 64;
// Bound optional extra UV geometry; variants sharing material UVs do not duplicate vertices.
pub(crate) const MAX_VARIANT_UVS: usize = 2_000_000;

pub(crate) type World = [[f32; 4]; 4];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextureState {
    // No baseColorTexture declared: valid untextured material.
    Untextured,
    // Declared, but the texture/image entry is unresolved, missing on disk or
    // has no payload. Geometry still loads and missing files stay diagnosed in
    // meta.missing_textures; no texture can be sampled.
    Unresolved,
    // Declared and resolvable to bytes or an existing local file.
    Available,
}
#[derive(Clone, Copy)]
pub(crate) struct MatInfo {
    pub(crate) color: [f32; 3],
    pub(crate) texture: Option<usize>,
    pub(crate) texture_state: TextureState,
    pub(crate) uv_set: u32,
    pub(crate) uv_transform: Option<[[f32; 3]; 2]>,
    pub(crate) alpha_mode: AlphaMode,
    pub(crate) alpha_cutoff: f32,
    pub(crate) alpha_factor: f32,
    pub(crate) wrap_s: WrapMode,
    pub(crate) wrap_t: WrapMode,
}

impl MatInfo {
    pub(crate) fn style(self) -> MaterialStyle {
        MaterialStyle {
            color: self.color,
            texture: self.texture,
            alpha_mode: self.alpha_mode,
            alpha_cutoff: self.alpha_cutoff,
            alpha_factor: self.alpha_factor,
            wrap_s: self.wrap_s,
            wrap_t: self.wrap_t,
        }
    }
}

pub(crate) fn variant_names(root: &json::Root) -> Vec<String> {
    root.extensions
        .as_ref()
        .and_then(|e| e.khr_materials_variants.as_ref())
        .map(|e| {
            e.variants
                .iter()
                .take(MAX_VARIANTS)
                .enumerate()
                .map(|(i, v)| {
                    let name: String = v
                        .name
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(120)
                        .collect();
                    if name.trim().is_empty() {
                        format!("Variant {}", i + 1)
                    } else {
                        name
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn variant_mappings(
    root: &json::Root,
    primitive: &json::mesh::Primitive,
) -> Vec<(usize, Vec<usize>)> {
    let count = root
        .extensions
        .as_ref()
        .and_then(|e| e.khr_materials_variants.as_ref())
        .map_or(0, |e| e.variants.len().min(MAX_VARIANTS));
    let Some(ext) = primitive
        .extensions
        .as_ref()
        .and_then(|e| e.khr_materials_variants.as_ref())
    else {
        return Vec::new();
    };
    // A conflicting duplicate (invalid glTF) falls back to original rather than arbitrarily selecting one.
    let mut by_variant = std::collections::BTreeMap::<usize, Option<usize>>::new();
    for mapping in &ext.mappings {
        let material = mapping.material as usize;
        if material >= root.materials.len() {
            continue;
        }
        for &id in &mapping.variants {
            let id = id as usize;
            if id >= count {
                continue;
            }
            by_variant
                .entry(id)
                .and_modify(|previous| {
                    if *previous != Some(material) {
                        *previous = None;
                    }
                })
                .or_insert(Some(material));
        }
    }
    let mut grouped = std::collections::BTreeMap::<usize, Vec<usize>>::new();
    for (id, material) in by_variant {
        if let Some(material) = material {
            grouped.entry(material).or_default().push(id);
        }
    }
    grouped.into_iter().collect()
}

// The base loader already bakes the selected TEXCOORD and KHR_texture_transform.
// Only allocate alternate UVs when the texture actually needs different coordinates.
pub(crate) fn variant_uvs(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    primitive: &json::mesh::Primitive,
    base: Option<MatInfo>,
    alt: MatInfo,
    count: usize,
    budget: usize,
) -> Result<Option<Vec<[f32; 2]>>, String> {
    if alt.texture_state != TextureState::Available {
        return Ok(None);
    }
    let index = primitive
        .attributes
        .iter()
        .find_map(|(sem, idx)| match sem {
            Checked::Valid(json::mesh::Semantic::TexCoords(set)) if *set == alt.uv_set => {
                Some(idx.value())
            }
            _ => None,
        })
        .ok_or_else(|| tr("Missing variant TEXCOORD", "Нет TEXCOORD варианта").to_owned())?;
    if base.is_some_and(|b| b.uv_set == alt.uv_set && b.uv_transform == alt.uv_transform) {
        return Ok(None);
    }
    if count > budget {
        return Err(tr("Variant UV budget exceeded", "Превышен лимит UV варианта").into());
    }
    if accessor_count(root, index)? != count {
        return Err(tr(
            "Invalid variant UV count",
            "Некорректное количество UV варианта",
        )
        .into());
    }
    let mut points = read_uv(root, buffers, index)?;
    if let Some(transform) = alt.uv_transform {
        for (i, p) in points.iter_mut().enumerate() {
            if i % 16384 == 0 {
                model::checkpoint()?;
            }
            *p = model::apply_uv_affine(*p, transform);
        }
    }
    if points.len() != count || points.iter().any(|p| !p.iter().all(|v| v.is_finite())) {
        return Err(tr("Invalid variant UV data", "Некорректные UV варианта").into());
    }
    Ok(Some(points))
}
/// Resolves the existing material/image rules for the on-demand rig skin path
/// without loading static geometry.
pub(crate) fn resolve_rig_materials(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    parent: &Path,
) -> Result<(Vec<MatInfo>, Vec<Image>), String> {
    let mut loader = Loader {
        root,
        buffers,
        parent,
        model: Model::default(),
        part_map: HashMap::new(),
        mat_cache: HashMap::new(),
        image_cache: HashMap::new(),
        image_bytes: 0,
        total_vertices: 0,
        variant_uv_count: 0,
        node_visits: 0,
    };
    let mut materials = Vec::with_capacity(root.materials.len());
    for index in 0..root.materials.len() {
        model::checkpoint()?;
        materials.push(loader.resolve_material(Some(index))?);
    }
    Ok((materials, loader.model.images))
}
fn wrap_mode(mode: Checked<json::texture::WrappingMode>) -> WrapMode {
    match mode {
        Checked::Valid(json::texture::WrappingMode::ClampToEdge) => WrapMode::ClampToEdge,
        Checked::Valid(json::texture::WrappingMode::MirroredRepeat) => WrapMode::MirroredRepeat,
        _ => WrapMode::Repeat,
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Triangles,
    Strip,
    Fan,
}

#[derive(Clone, Copy)]
struct ViewMeta {
    len: usize,
    stride: Option<usize>,
}

#[derive(Clone, Copy)]
struct SparseLayout<'a> {
    count: usize,
    idx_data: &'a [u8],
    idx_offset: usize,
    idx_stride: usize,
    idx_size: usize,
    idx_ct: ComponentType,
    val_data: &'a [u8],
    val_offset: usize,
    val_stride: usize,
}

impl<'a> SparseLayout<'a> {
    fn index(&self, k: usize) -> usize {
        let p = self.idx_offset + self.idx_stride * k;
        let b = &self.idx_data[p..p + self.idx_size];
        match self.idx_ct {
            ComponentType::U8 => b[0] as usize,
            ComponentType::U16 => u16_le(b, 0) as usize,
            ComponentType::U32 => u32_le(b, 0) as usize,
            _ => 0,
        }
    }

    fn value(&self, k: usize, item_size: usize) -> &[u8] {
        let p = self.val_offset + self.val_stride * k;
        &self.val_data[p..p + item_size]
    }
}

struct Loader<'a> {
    root: &'a json::Root,
    buffers: &'a [Result<Vec<u8>, String>],
    parent: &'a Path,
    model: Model,
    part_map: HashMap<(Option<usize>, bool), usize>,
    mat_cache: HashMap<Option<usize>, MatInfo>,
    image_cache: HashMap<usize, Option<usize>>,
    image_bytes: usize,
    total_vertices: usize,
    variant_uv_count: usize,
    node_visits: usize,
}

pub fn load(data: &[u8], parent: &Path) -> Result<Model, String> {
    let gltf = parse(data)?;
    model::checkpoint()?;
    let root = gltf.document.as_json();
    if !root.asset.version.starts_with("2.") {
        return Err(tr("Only glTF 2.0 is supported", "Поддерживается glTF 2.0").into());
    }
    if root.buffers.len() > 2048 {
        return Err(tr("Too many buffers", "Слишком много буферов").into());
    }
    let buffers = load_buffers(root, gltf.blob.as_deref(), parent)?;
    model::checkpoint()?;
    let meta = collect_meta(root, parent);
    let mut loader = Loader {
        root,
        buffers: &buffers,
        parent,
        model: Model {
            quads: None,
            meta,
            ..Default::default()
        },
        part_map: HashMap::new(),
        mat_cache: HashMap::new(),
        image_cache: HashMap::new(),
        image_bytes: 0,
        total_vertices: 0,
        variant_uv_count: 0,
        node_visits: 0,
    };
    loader.traverse()?;
    Ok(loader.model)
}

fn collect_meta(root: &json::Root, parent: &Path) -> ModelMeta {
    let mut meta = ModelMeta::default();
    meta.material_variants = variant_names(root);
    for material in &root.materials {
        if let Some(name) = material.name.as_deref() {
            model::push_unique(&mut meta.material_names, name);
        }
    }
    for (index, image) in root.images.iter().enumerate() {
        let name = image
            .name
            .clone()
            .or_else(|| image.uri.clone())
            .unwrap_or_else(|| format!("embedded_{}", index + 1));
        if image.buffer_view.is_some()
            || image.uri.as_deref().is_some_and(|uri| {
                uri.get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
            })
        {
            model::record_texture(&mut meta, &name, "embedded", None);
        } else if let Some(uri) = image.uri.as_deref() {
            let resolved = percent_decode_str(uri)
                .ok()
                .and_then(|decoded| model::resource(parent, &decoded))
                .filter(|path| path.is_file());
            match resolved {
                Some(path) => model::record_texture(
                    &mut meta,
                    &name,
                    "file",
                    Some(path.to_string_lossy().into_owned()),
                ),
                None => model::record_texture(&mut meta, &name, "missing", None),
            }
        } else {
            model::record_texture(&mut meta, &name, "missing", None);
        }
    }
    for (index, animation) in root.animations.iter().enumerate() {
        let name = animation
            .name
            .clone()
            .unwrap_or_else(|| format!("animation_{}", index + 1));
        model::push_unique(&mut meta.animations, &name);
    }
    meta.skins = root.skins.len();
    let mut joints = HashSet::new();
    for skin in &root.skins {
        for joint in &skin.joints {
            joints.insert(joint.value());
        }
    }
    meta.bones = joints.len();
    meta.skinned = root.nodes.iter().any(|node| node.skin.is_some());
    for mesh in &root.meshes {
        if let Some(name) = mesh.name.as_deref() {
            if model::is_lod_name(name) {
                model::push_unique(&mut meta.lods, name);
            }
        }
        for primitive in &mesh.primitives {
            for semantic in primitive.attributes.keys() {
                if let Checked::Valid(json::mesh::Semantic::TexCoords(set)) = semantic {
                    meta.has_uvs = true;
                    meta.uv_sets = meta.uv_sets.max(set.saturating_add(1));
                }
            }
        }
    }
    for node in &root.nodes {
        if let Some(name) = node.name.as_deref() {
            if model::is_lod_name(name) {
                model::push_unique(&mut meta.lods, name);
            }
        }
    }
    meta.nodes = root.nodes.len();
    meta.meshes = root.meshes.len();
    meta
}

pub(crate) fn parse(data: &[u8]) -> Result<gltf::Gltf, String> {
    if data.starts_with(b"glTF") {
        if data.len() < 12 {
            return Err(tr("Corrupt GLB", "Повреждённый GLB").into());
        }
        let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        if len < 12 || len > data.len() {
            return Err(tr("Corrupt GLB", "Повреждённый GLB").into());
        }
    }
    gltf::Gltf::from_slice_without_validation(data)
        .map_err(|e| tr_owned(format!("glTF error: {e}"), format!("Ошибка glTF: {e}")))
}

pub(crate) fn load_buffers(
    root: &json::Root,
    blob: Option<&[u8]>,
    parent: &Path,
) -> Result<Vec<Result<Vec<u8>, String>>, String> {
    let plan = meshopt_decode::plan(root, blob.is_some(), MAX_TOTAL_BYTES, model::checkpoint)?;
    let mut remaining = MAX_TOTAL_BYTES - plan.as_ref().map_or(0, |p| p.scratch_bytes());
    let mut out = Vec::with_capacity(root.buffers.len());
    for (index, buffer) in root.buffers.iter().enumerate() {
        if model::checkpoint().is_err() {
            break;
        }
        let result = match plan.as_ref().filter(|p| p.is_fallback(index)) {
            Some(p) => usize::try_from(buffer.byte_length.0)
                .map_err(|_| "Invalid fallback buffer size".to_string())
                .and_then(|len| p.allocate_fallback(len, remaining)),
            None => load_buffer(buffer, blob, parent, remaining),
        };
        match result {
            Ok((data, used)) => match remaining.checked_sub(used) {
                Some(left) => {
                    remaining = left;
                    out.push(Ok(data));
                }
                None => out.push(Err(tr(
                    "Total data limit exceeded",
                    "Превышен общий лимит данных",
                )
                .into())),
            },
            Err(e) => out.push(Err(e)),
        }
    }
    if let Some(plan) = plan {
        plan.decode(&mut out, model::checkpoint)?;
    }
    Ok(out)
}

fn load_buffer(
    buffer: &json::buffer::Buffer,
    blob: Option<&[u8]>,
    parent: &Path,
    remaining: usize,
) -> Result<(Vec<u8>, usize), String> {
    let byte_len = usize::try_from(buffer.byte_length.0)
        .map_err(|_| tr("Invalid buffer length", "Некорректная длина буфера").to_string())?;
    if byte_len > remaining {
        return Err(tr("Total data limit exceeded", "Превышен общий лимит данных").into());
    }
    let (mut data, used) = if let Some(uri) = buffer.uri.as_deref() {
        read_uri(uri, parent, remaining)?
    } else {
        let blob =
            blob.ok_or_else(|| tr("Missing BIN data", "Отсутствуют BIN-данные").to_string())?;
        if blob.len() < byte_len {
            return Err(tr("Invalid buffer size", "Некорректный размер буфера").into());
        }
        let mut data = Vec::new();
        data.try_reserve_exact(byte_len)
            .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
        data.extend_from_slice(&blob[..byte_len]);
        (data, byte_len)
    };
    if data.len() < byte_len {
        return Err(tr(
            "Buffer is shorter than declared length",
            "Буфер меньше заявленной длины",
        )
        .into());
    }
    if used > remaining {
        return Err(tr("Total data limit exceeded", "Превышен общий лимит данных").into());
    }
    data.truncate(byte_len);
    Ok((data, used))
}

fn read_uri(uri: &str, parent: &Path, limit: usize) -> Result<(Vec<u8>, usize), String> {
    if is_data_uri(uri) {
        let data = parse_data_uri(uri, limit)?;
        let used = data.len();
        Ok((data, used))
    } else {
        let name = percent_decode_str(uri)?;
        let path = model::resource(parent, &name)
            .ok_or_else(|| tr("Invalid resource path", "Недопустимый путь ресурса").to_string())?;
        let data = model::read(&path, limit)?;
        let used = data.len();
        Ok((data, used))
    }
}

impl<'a> Loader<'a> {
    fn traverse(&mut self) -> Result<(), String> {
        let root = self.root;
        let roots: Vec<usize> = if let Some(scene_idx) = root.scene.as_ref() {
            let scene = root
                .scenes
                .get(scene_idx.value())
                .ok_or_else(|| tr("Invalid scene index", "Неверный индекс сцены").to_string())?;
            scene.nodes.iter().map(|n| n.value()).collect()
        } else if let Some(scene) = root.scenes.first() {
            scene.nodes.iter().map(|n| n.value()).collect()
        } else {
            let mut child = vec![false; root.nodes.len()];
            for node in &root.nodes {
                if let Some(children) = &node.children {
                    for c in children {
                        if let Some(slot) = child.get_mut(c.value()) {
                            *slot = true;
                        }
                    }
                }
            }
            root.nodes
                .iter()
                .enumerate()
                .filter(|(i, _)| !child[*i])
                .map(|(i, _)| i)
                .collect()
        };
        let mut path = HashSet::new();
        for index in roots {
            self.visit(index, &identity(), 0, &mut path)?;
        }
        Ok(())
    }

    fn visit(
        &mut self,
        node_index: usize,
        parent: &World,
        depth: usize,
        path: &mut HashSet<usize>,
    ) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(tr(
                "Node hierarchy is too deep",
                "Слишком глубокая иерархия узлов",
            )
            .into());
        }
        if !path.insert(node_index) {
            return Err(tr("Cycle in node hierarchy", "Цикл в иерархии узлов").into());
        }
        self.node_visits += 1;
        if self.node_visits > MAX_NODE_VISITS {
            return Err(tr("Too many scene nodes", "Слишком много узлов сцены").into());
        }
        let root: &'a json::Root = self.root;
        let node = root
            .nodes
            .get(node_index)
            .ok_or_else(|| tr("Invalid node index", "Неверный индекс узла").to_string())?;
        let local = node_matrix(node);
        let world = mul(parent, &local);
        if let Some(mesh_idx) = node.mesh.as_ref() {
            let mesh = root
                .meshes
                .get(mesh_idx.value())
                .ok_or_else(|| tr("Invalid mesh index", "Неверный индекс меша").to_string())?;
            let skinned = node.skin.is_some();
            for prim in &mesh.primitives {
                self.add_primitive(prim, &world, skinned)?;
            }
        }
        if let Some(children) = &node.children {
            for child in children {
                self.visit(child.value(), &world, depth + 1, path)?;
            }
        }
        path.remove(&node_index);
        Ok(())
    }

    fn add_primitive(
        &mut self,
        prim: &'a json::mesh::Primitive,
        world: &World,
        skinned: bool,
    ) -> Result<(), String> {
        model::checkpoint()?;
        let kind = match &prim.mode {
            Checked::Valid(json::mesh::Mode::Triangles) => Kind::Triangles,
            Checked::Valid(json::mesh::Mode::TriangleStrip) => Kind::Strip,
            Checked::Valid(json::mesh::Mode::TriangleFan) => Kind::Fan,
            Checked::Valid(_) => return Ok(()),
            Checked::Invalid => {
                return Err(tr("Invalid primitive mode", "Некорректный режим примитива").into())
            }
        };
        let mat_key = prim.material.as_ref().map(|i| i.value());
        let mat = self.resolve_material(mat_key)?;
        let mut pos_idx = None;
        let mut uv_idx = None;
        for (sem, idx) in &prim.attributes {
            if let Checked::Valid(sem) = sem {
                match sem {
                    json::mesh::Semantic::Positions => pos_idx = Some(idx.value()),
                    json::mesh::Semantic::TexCoords(set) if *set == mat.uv_set => {
                        uv_idx = Some(idx.value())
                    }
                    _ => {}
                }
            }
        }
        let pos_idx = pos_idx.ok_or_else(|| {
            tr(
                "Primitive has no POSITION attribute",
                "У примитива нет POSITION",
            )
            .to_string()
        })?;
        let pos_count = accessor_count(self.root, pos_idx)?;
        if pos_count == 0 {
            return Ok(());
        }
        if pos_count > MAX_VERTICES.saturating_add(2) {
            return Err(tr(
                "Too many source vertices",
                "Слишком много вершин в источнике",
            )
            .into());
        }
        let indices_idx = prim.indices.as_ref().map(|i| i.value());
        let index_count = match indices_idx {
            Some(idx) => accessor_count(self.root, idx)?,
            None => pos_count,
        };
        let tris = match kind {
            Kind::Triangles => index_count / 3,
            Kind::Strip | Kind::Fan => index_count.saturating_sub(2),
        };
        if tris == 0 {
            return Ok(());
        }
        let out_verts = tris
            .checked_mul(3)
            .ok_or_else(|| tr("Too many vertices", "Слишком много вершин").to_string())?;
        if out_verts > MAX_VERTICES.saturating_sub(self.total_vertices) {
            return Err(tr("Too many vertices", "Слишком много вершин").into());
        }
        let positions = read_positions(self.root, self.buffers, pos_idx)?;
        if positions.len() != pos_count {
            return Err(tr(
                "Invalid POSITION accessor",
                "Некорректный аксессор POSITION",
            )
            .into());
        }
        // Missing TEXCOORD_n is fatal only for a texture that can actually be
        // sampled. Missing external images stay geometry-only with their
        // existing texture reference and missing_textures metadata.
        if mat.texture_state == TextureState::Available && uv_idx.is_none() {
            return Err(tr_owned(
                format!("Missing TEXCOORD_{} for available texture", mat.uv_set),
                format!("Отсутствует TEXCOORD_{} для доступной текстуры", mat.uv_set),
            ));
        }
        let uvs = if let Some(idx) = uv_idx {
            if accessor_count(self.root, idx)? != pos_count {
                return Err(tr("Invalid UV count", "Неверное количество UV").into());
            }
            let mut uv = read_uv(self.root, self.buffers, idx)?;
            if let Some(transform) = mat.uv_transform {
                for point in &mut uv {
                    *point = model::apply_uv_affine(*point, transform);
                }
            }
            if uv.len() != pos_count {
                return Err(tr(
                    "Mismatched TEXCOORD accessor",
                    "Несогласованный аксессор TEXCOORD",
                )
                .into());
            }
            Some(uv)
        } else {
            None
        };
        let indices = if let Some(idx) = indices_idx {
            Some(read_indices(self.root, self.buffers, idx)?)
        } else {
            None
        };
        let vertices = build_vertices(
            kind,
            &positions,
            uvs.as_deref(),
            indices.as_deref(),
            world,
            tris,
            out_verts,
        )?;
        let mut variants = Vec::new();
        for (material, ids) in variant_mappings(self.root, prim) {
            if Some(material) == mat_key {
                continue;
            }
            model::checkpoint()?;
            let alt = self.resolve_material(Some(material))?;
            let changed_uv = match variant_uvs(
                self.root,
                self.buffers,
                prim,
                Some(mat),
                alt,
                pos_count,
                if out_verts <= MAX_VARIANT_UVS.saturating_sub(self.variant_uv_count) {
                    MAX_VARIANT_UVS.saturating_sub(self.variant_uv_count)
                } else {
                    0
                },
            ) {
                Ok(uv) => uv,
                Err(_) => {
                    model::checkpoint()?;
                    continue;
                }
            };
            let expanded = if let Some(uv) = changed_uv {
                if out_verts > MAX_VARIANT_UVS.saturating_sub(self.variant_uv_count) {
                    continue;
                }
                let mut out = Vec::with_capacity(out_verts);
                for t in 0..tris {
                    if t % 4096 == 0 {
                        model::checkpoint()?;
                    }
                    for i in triangle_sources(kind, t) {
                        let src = indices.as_ref().map_or(i, |values| values[i] as usize);
                        out.push(uv[src]);
                    }
                }
                self.variant_uv_count += out_verts;
                Some(out)
            } else {
                None
            };
            variants.push(MaterialVariant {
                ids,
                style: alt.style(),
                uvs: expanded,
            });
        }
        let part_key = (mat_key, skinned);
        // Keep mapped primitives separate: merging with an unrelated primitive of the
        // same default material would wrongly switch both when a variant is selected.
        let existing = if variants.is_empty() {
            self.part_map.get(&part_key).copied()
        } else {
            None
        };
        let part_index = match existing {
            Some(i) => i,
            None => {
                let i = self.model.parts.len();
                let mapped = !variants.is_empty();
                self.model.parts.push(Part {
                    vertices: Vec::new(),
                    skinned,
                    color: mat.color,
                    texture: mat.texture,
                    alpha_mode: mat.alpha_mode,
                    alpha_cutoff: mat.alpha_cutoff,
                    alpha_factor: mat.alpha_factor,
                    wrap_s: mat.wrap_s,
                    wrap_t: mat.wrap_t,
                    variants,
                });
                if !mapped {
                    self.part_map.insert(part_key, i);
                }
                i
            }
        };
        let part = &mut self.model.parts[part_index];
        if part.vertices.is_empty() {
            part.vertices = vertices;
        } else {
            part.vertices
                .try_reserve(vertices.len())
                .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
            part.vertices.extend(vertices);
        }
        self.total_vertices += out_verts;
        self.model.faces += tris;
        self.model.triangles += tris;
        Ok(())
    }

    fn resolve_material(&mut self, material_index: Option<usize>) -> Result<MatInfo, String> {
        if let Some(&info) = self.mat_cache.get(&material_index) {
            return Ok(info);
        }
        let info = match material_index {
            None => MatInfo {
                color: [0.8; 3],
                texture: None,
                texture_state: TextureState::Untextured,
                uv_set: 0,
                uv_transform: None,
                alpha_mode: AlphaMode::Opaque,
                alpha_cutoff: crate::model::DEFAULT_ALPHA_CUTOFF,
                alpha_factor: 1.0,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
            },
            Some(index) => {
                let root = self.root;
                let material = root.materials.get(index).ok_or_else(|| {
                    tr("Invalid material index", "Неверный индекс материала").to_string()
                })?;
                let pbr = &material.pbr_metallic_roughness;
                let factor = pbr.base_color_factor.0;
                let tint = [clamp01(factor[0]), clamp01(factor[1]), clamp01(factor[2])];
                let alpha_mode = match material.alpha_mode {
                    Checked::Valid(GltfAlphaMode::Mask) => AlphaMode::Mask,
                    Checked::Valid(GltfAlphaMode::Blend) => AlphaMode::Blend,
                    _ => AlphaMode::Opaque,
                };
                let alpha_cutoff =
                    crate::model::alpha_cutoff_or_default(material.alpha_cutoff.map(|c| c.0));
                let alpha_factor = clamp01(factor[3]);
                let tex = pbr.base_color_texture.as_ref();
                let transform = tex.and_then(|t| t.extensions.as_ref()?.texture_transform.as_ref());
                let uv_set = transform
                    .and_then(|tr| tr.tex_coord)
                    .unwrap_or_else(|| tex.map_or(0, |t| t.tex_coord));
                let uv_transform =
                    transform.map(|tr| model::uv_affine(tr.scale.0, tr.rotation.0, tr.offset.0));
                let texture_entry = tex.and_then(|t| root.textures.get(t.index.value()));
                let texture = texture_entry.and_then(|data| {
                    let webp = data
                        .extensions
                        .as_ref()
                        .and_then(|ext| ext.others.get("EXT_texture_webp"))
                        .and_then(|ext| ext.get("source")?.as_u64())
                        .and_then(|i| usize::try_from(i).ok());
                    webp.and_then(|i| self.resolve_image(i))
                        .or_else(|| self.resolve_image(data.source.value()))
                });
                let (wrap_s, wrap_t) = texture_entry
                    .and_then(|data| data.sampler.as_ref())
                    .and_then(|sampler| root.samplers.get(sampler.value()))
                    .map(|sampler| (wrap_mode(sampler.wrap_s), wrap_mode(sampler.wrap_t)))
                    .unwrap_or((WrapMode::Repeat, WrapMode::Repeat));
                let texture_state = if tex.is_none() {
                    TextureState::Untextured
                } else if texture.is_some_and(|index| {
                    matches!(
                        self.model.images.get(index),
                        Some(Image::Bytes(bytes)) if !bytes.is_empty()
                    ) || matches!(
                        self.model.images.get(index),
                        Some(Image::File(path)) if path.is_file()
                    )
                }) {
                    TextureState::Available
                } else {
                    TextureState::Unresolved
                };
                let color = if texture.is_some() || tint != [1.0; 3] {
                    tint
                } else {
                    [0.8; 3]
                };
                MatInfo {
                    color,
                    texture,
                    texture_state,
                    uv_set,
                    uv_transform,
                    alpha_mode,
                    alpha_cutoff,
                    alpha_factor,
                    wrap_s,
                    wrap_t,
                }
            }
        };
        self.mat_cache.insert(material_index, info);
        Ok(info)
    }

    fn resolve_image(&mut self, image_index: usize) -> Option<usize> {
        if let Some(&cached) = self.image_cache.get(&image_index) {
            return cached;
        }
        let root = self.root;
        let image = match root.images.get(image_index) {
            Some(image) => image,
            None => {
                self.image_cache.insert(image_index, None);
                return None;
            }
        };
        let resolved = if let Some(view_idx) = image.buffer_view.as_ref() {
            self.embedded_image(view_idx.value())
        } else if let Some(uri) = image.uri.as_deref() {
            if is_data_uri(uri) {
                let remaining = MAX_TOTAL_BYTES.saturating_sub(self.image_bytes);
                match parse_data_uri(uri, remaining) {
                    Ok(bytes) if !bytes.is_empty() => {
                        self.image_bytes += bytes.len();
                        Some(Image::Bytes(bytes))
                    }
                    _ => None,
                }
            } else {
                percent_decode_str(uri)
                    .ok()
                    .and_then(|name| model::resource(self.parent, &name))
                    .map(Image::File)
            }
        } else {
            None
        };
        let result = resolved.map(|image| {
            let index = self.model.images.len();
            self.model.images.push(image);
            index
        });
        self.image_cache.insert(image_index, result);
        result
    }

    fn embedded_image(&mut self, view_index: usize) -> Option<Image> {
        let root = self.root;
        let view = root.buffer_views.get(view_index)?;
        let data = self
            .buffers
            .get(view.buffer.value())
            .and_then(|r| r.as_ref().ok())?;
        let offset = usize::try_from(view.byte_offset.map_or(0, |o| o.0)).ok()?;
        let len = usize::try_from(view.byte_length.0).ok()?;
        if len == 0 || len > MAX_TOTAL_BYTES.saturating_sub(self.image_bytes) {
            return None;
        }
        let end = offset.checked_add(len)?;
        let slice = data.get(offset..end)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        bytes.extend_from_slice(slice);
        self.image_bytes += len;
        Some(Image::Bytes(bytes))
    }
}

pub(crate) fn accessor_count(root: &json::Root, index: usize) -> Result<usize, String> {
    let accessor = root
        .accessors
        .get(index)
        .ok_or_else(|| tr("Invalid accessor index", "Неверный индекс аксессора").to_string())?;
    usize::try_from(accessor.count.0)
        .map_err(|_| tr("Accessor is too large", "Слишком большой аксессор").into())
}

pub(crate) fn accessor_info(
    root: &json::Root,
    index: usize,
) -> Result<(usize, ComponentType, AccessorType, &json::Accessor), String> {
    let accessor = root
        .accessors
        .get(index)
        .ok_or_else(|| tr("Invalid accessor index", "Неверный индекс аксессора").to_string())?;
    let count = usize::try_from(accessor.count.0)
        .map_err(|_| tr("Accessor is too large", "Слишком большой аксессор").to_string())?;
    let ct = match &accessor.component_type {
        Checked::Valid(g) => g.0,
        Checked::Invalid => {
            return Err(tr("Invalid component type", "Некорректный тип компонента").into())
        }
    };
    let dims = match &accessor.type_ {
        Checked::Valid(t) => *t,
        Checked::Invalid => {
            return Err(tr("Invalid accessor type", "Некорректный тип аксессора").into())
        }
    };
    Ok((count, ct, dims, accessor))
}

fn view_slice<'a>(
    root: &json::Root,
    buffers: &'a [Result<Vec<u8>, String>],
    view_index: usize,
) -> Result<(&'a [u8], ViewMeta), String> {
    let view = root
        .buffer_views
        .get(view_index)
        .ok_or_else(|| tr("Invalid bufferView index", "Неверный индекс bufferView").to_string())?;
    let data = match buffers.get(view.buffer.value()) {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(e.clone()),
        None => return Err(tr("Invalid buffer index", "Неверный индекс буфера").into()),
    };
    let offset = usize::try_from(view.byte_offset.map_or(0, |o| o.0))
        .map_err(|_| tr("Offset is too large", "Слишком большой offset").to_string())?;
    let len = usize::try_from(view.byte_length.0).map_err(|_| {
        tr(
            "bufferView length is too large",
            "Слишком большая длина bufferView",
        )
        .to_string()
    })?;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| tr("bufferView is too large", "Слишком большой bufferView").to_string())?;
    let slice = data.get(offset..end).ok_or_else(|| {
        tr(
            "bufferView exceeds buffer bounds",
            "bufferView выходит за пределы буфера",
        )
        .to_string()
    })?;
    let stride = view.byte_stride.as_ref().map(|s| s.0).filter(|&s| s != 0);
    Ok((slice, ViewMeta { len, stride }))
}

fn check_item_range(
    offset: usize,
    stride: usize,
    count: usize,
    item_size: usize,
    view_len: usize,
) -> Result<(), String> {
    if count == 0 {
        return Ok(());
    }
    if stride < item_size {
        return Err(tr("Invalid data stride", "Некорректный шаг данных").into());
    }
    let span = stride
        .checked_mul(count - 1)
        .and_then(|x| x.checked_add(item_size))
        .ok_or_else(|| tr("Accessor is too large", "Слишком большой аксессор").to_string())?;
    let end = offset
        .checked_add(span)
        .ok_or_else(|| tr("Accessor is too large", "Слишком большой аксессор").to_string())?;
    if end > view_len {
        return Err(tr(
            "Accessor exceeds bufferView bounds",
            "Аксессор выходит за пределы bufferView",
        )
        .into());
    }
    Ok(())
}

type Layout<'a> = (&'a [u8], usize, usize);
fn base_layout<'a>(
    root: &json::Root,
    buffers: &'a [Result<Vec<u8>, String>],
    accessor: &json::Accessor,
    count: usize,
    item_size: usize,
) -> Result<Option<Layout<'a>>, String> {
    if let Some(view_idx) = accessor.buffer_view.as_ref() {
        let (slice, meta) = view_slice(root, buffers, view_idx.value())?;
        let offset = usize::try_from(accessor.byte_offset.map_or(0, |o| o.0))
            .map_err(|_| tr("Offset is too large", "Слишком большой offset").to_string())?;
        let stride = meta.stride.unwrap_or(item_size);
        check_item_range(offset, stride, count, item_size, meta.len)?;
        Ok(Some((slice, offset, stride)))
    } else if accessor.sparse.is_none() {
        Err(tr("Accessor has no bufferView", "У аксессора нет bufferView").into())
    } else {
        Ok(None)
    }
}

fn sparse_layout<'a>(
    root: &json::Root,
    buffers: &'a [Result<Vec<u8>, String>],
    sparse: &json::accessor::sparse::Sparse,
    accessor_count: usize,
    item_size: usize,
) -> Result<SparseLayout<'a>, String> {
    let count = usize::try_from(sparse.count.0)
        .map_err(|_| tr("Sparse accessor is too large", "Слишком большой sparse").to_string())?;
    if count > accessor_count {
        return Err(tr("Invalid sparse accessor", "Некорректный sparse").into());
    }
    if count == 0 {
        return Ok(SparseLayout {
            count: 0,
            idx_data: &[],
            idx_offset: 0,
            idx_stride: 0,
            idx_size: 0,
            idx_ct: ComponentType::U8,
            val_data: &[],
            val_offset: 0,
            val_stride: 0,
        });
    }
    let idx_ct = match &sparse.indices.component_type {
        Checked::Valid(c) => c.0,
        Checked::Invalid => {
            return Err(tr(
                "Invalid sparse index type",
                "Некорректный тип индексов sparse",
            )
            .into())
        }
    };
    let idx_size = match idx_ct {
        ComponentType::U8 => 1,
        ComponentType::U16 => 2,
        ComponentType::U32 => 4,
        _ => {
            return Err(tr(
                "Invalid sparse index type",
                "Некорректный тип индексов sparse",
            )
            .into())
        }
    };
    let (idx_data, idx_meta) = view_slice(root, buffers, sparse.indices.buffer_view.value())?;
    let idx_offset = usize::try_from(sparse.indices.byte_offset.0)
        .map_err(|_| tr("Offset is too large", "Слишком большой offset").to_string())?;
    let idx_stride = idx_meta.stride.unwrap_or(idx_size);
    check_item_range(idx_offset, idx_stride, count, idx_size, idx_meta.len)?;
    let (val_data, val_meta) = view_slice(root, buffers, sparse.values.buffer_view.value())?;
    let val_offset = usize::try_from(sparse.values.byte_offset.0)
        .map_err(|_| tr("Offset is too large", "Слишком большой offset").to_string())?;
    let val_stride = val_meta.stride.unwrap_or(item_size);
    check_item_range(val_offset, val_stride, count, item_size, val_meta.len)?;
    Ok(SparseLayout {
        count,
        idx_data,
        idx_offset,
        idx_stride,
        idx_size,
        idx_ct,
        val_data,
        val_offset,
        val_stride,
    })
}

fn read_positions(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
) -> Result<Vec<[f32; 3]>, String> {
    read_attribute(root, buffers, index, AccessorType::Vec3, "POSITION")
}
fn read_uv(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
) -> Result<Vec<[f32; 2]>, String> {
    read_attribute(root, buffers, index, AccessorType::Vec2, "TEXCOORD")
}

// KHR_mesh_quantization stores an integer directly unless normalized is set.
// World and material matrices provide the remaining dequantization.
pub(crate) fn read_attribute<const N: usize>(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
    expected: AccessorType,
    label: &str,
) -> Result<Vec<[f32; N]>, String> {
    let (count, ct, dims, accessor) = accessor_info(root, index)?;
    if dims != expected || ct == ComponentType::U32 {
        return Err(tr_owned(
            format!("Invalid {label} format: {ct:?} {dims:?}"),
            format!("Некорректный формат {label}: {ct:?} {dims:?}"),
        ));
    }
    let size = ct.size();
    let item_size = size * N;
    let decode = |bytes: &[u8]| {
        std::array::from_fn(|i| {
            let p = i * size;
            let normalized = accessor.normalized;
            match ct {
                ComponentType::F32 => f32_le(bytes, p),
                ComponentType::U8 => bytes[p] as f32 / if normalized { 255. } else { 1. },
                ComponentType::U16 => {
                    u16_le(bytes, p) as f32 / if normalized { 65535. } else { 1. }
                }
                ComponentType::I8 => {
                    let x = bytes[p] as i8 as f32;
                    if normalized {
                        (x / 127.).max(-1.)
                    } else {
                        x
                    }
                }
                ComponentType::I16 => {
                    let x = u16_le(bytes, p) as i16 as f32;
                    if normalized {
                        (x / 32767.).max(-1.)
                    } else {
                        x
                    }
                }
                ComponentType::U32 => unreachable!(),
            }
        })
    };
    let mut out = Vec::new();
    if count == 0 {
        return Ok(out);
    }
    let base = base_layout(root, buffers, accessor, count, item_size)?;
    out.try_reserve_exact(count)
        .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
    if let Some((slice, offset, stride)) = base {
        for i in 0..count {
            if i % 16384 == 0 {
                model::checkpoint()?;
            }
            let p = offset + i * stride;
            out.push(decode(&slice[p..p + item_size]));
        }
    } else {
        out.resize(count, [0.; N]);
    }
    if let Some(sparse) = accessor.sparse.as_ref() {
        let layout = sparse_layout(root, buffers, sparse, count, item_size)?;
        for k in 0..layout.count {
            let slot = out.get_mut(layout.index(k)).ok_or_else(|| {
                tr(
                    "Sparse index out of accessor bounds",
                    "Индекс sparse вне аксессора",
                )
                .to_string()
            })?;
            *slot = decode(layout.value(k, item_size));
        }
    }
    Ok(out)
}

pub(crate) fn read_indices(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
) -> Result<Vec<u32>, String> {
    let (count, ct, dims, accessor) = accessor_info(root, index)?;
    if dims != AccessorType::Scalar
        || !matches!(
            ct,
            ComponentType::U8 | ComponentType::U16 | ComponentType::U32
        )
    {
        return Err(tr("Invalid index accessor", "Некорректный аксессор индексов").into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let item_size = ct.size();
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
    match base_layout(root, buffers, accessor, count, item_size)? {
        Some((slice, offset, stride)) => {
            for i in 0..count {
                if i % 16384 == 0 {
                    model::checkpoint()?;
                }
                let p = offset + stride * i;
                out.push(decode_index(ct, &slice[p..p + item_size]));
            }
        }
        None => out.resize(count, 0),
    }
    if let Some(sparse) = accessor.sparse.as_ref() {
        let layout = sparse_layout(root, buffers, sparse, count, item_size)?;
        for k in 0..layout.count {
            let i = layout.index(k);
            if i >= count {
                return Err(tr(
                    "Sparse index out of accessor bounds",
                    "Индекс sparse вне аксессора",
                )
                .into());
            }
            out[i] = decode_index(ct, layout.value(k, item_size));
        }
    }
    Ok(out)
}

fn triangle_sources(kind: Kind, t: usize) -> [usize; 3] {
    match kind {
        Kind::Triangles => [t * 3, t * 3 + 1, t * 3 + 2],
        Kind::Strip => {
            if t % 2 == 0 {
                [t, t + 1, t + 2]
            } else {
                [t + 1, t, t + 2]
            }
        }
        Kind::Fan => [0, t + 1, t + 2],
    }
}

fn build_vertices(
    kind: Kind,
    positions: &[[f32; 3]],
    uvs: Option<&[[f32; 2]]>,
    indices: Option<&[u32]>,
    world: &World,
    tris: usize,
    out_verts: usize,
) -> Result<Vec<Vertex>, String> {
    let mut out = Vec::new();
    out.try_reserve_exact(out_verts)
        .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
    for t in 0..tris {
        if t % 4096 == 0 {
            model::checkpoint()?;
        }
        let sources = triangle_sources(kind, t);
        for i in sources {
            let src = match indices {
                Some(values) => *values.get(i).ok_or_else(|| {
                    tr("Vertex index out of range", "Индекс вершины вне диапазона").to_string()
                })?,
                None => u32::try_from(i).map_err(|_| {
                    tr(
                        "Too many source vertices",
                        "Слишком много вершин в источнике",
                    )
                    .to_string()
                })?,
            };
            emit_vertex(&mut out, src, positions, uvs, world)?;
        }
    }
    if out.len() != out_verts {
        return Err(tr(
            "Internal triangulation error",
            "Внутренняя ошибка триангуляции",
        )
        .into());
    }
    Ok(out)
}

fn emit_vertex(
    out: &mut Vec<Vertex>,
    src: u32,
    positions: &[[f32; 3]],
    uvs: Option<&[[f32; 2]]>,
    world: &World,
) -> Result<(), String> {
    let i = src as usize;
    let p = *positions.get(i).ok_or_else(|| {
        tr("Vertex index out of range", "Индекс вершины вне диапазона").to_string()
    })?;
    let uv = match uvs {
        Some(values) => *values.get(i).ok_or_else(|| {
            tr(
                "TEXCOORD index out of range",
                "Индекс TEXCOORD вне диапазона",
            )
            .to_string()
        })?,
        None => [0.0, 0.0],
    };
    let pos = transform(world, p);
    if !pos.iter().all(|v| v.is_finite()) || !uv.iter().all(|v| v.is_finite()) {
        return Err(tr(
            "Invalid vertex coordinates",
            "Некорректные координаты вершины",
        )
        .into());
    }
    out.push(Vertex { pos, uv, hidden: 0 });
    Ok(())
}

pub(crate) fn node_matrix(node: &json::scene::Node) -> World {
    if let Some(m) = &node.matrix {
        return [
            [m[0], m[1], m[2], m[3]],
            [m[4], m[5], m[6], m[7]],
            [m[8], m[9], m[10], m[11]],
            [m[12], m[13], m[14], m[15]],
        ];
    }
    let t = node.translation.unwrap_or([0.0; 3]);
    let s = node.scale.unwrap_or([1.0; 3]);
    let q = node.rotation.map(|q| q.0).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let [x, y, z, w] = q;
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        [
            (1.0 - 2.0 * (yy + zz)) * s[0],
            2.0 * (xy + wz) * s[0],
            2.0 * (xz - wy) * s[0],
            0.0,
        ],
        [
            2.0 * (xy - wz) * s[1],
            (1.0 - 2.0 * (xx + zz)) * s[1],
            2.0 * (yz + wx) * s[1],
            0.0,
        ],
        [
            2.0 * (xz + wy) * s[2],
            2.0 * (yz - wx) * s[2],
            (1.0 - 2.0 * (xx + yy)) * s[2],
            0.0,
        ],
        [t[0], t[1], t[2], 1.0],
    ]
}

fn identity() -> World {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn mul(a: &World, b: &World) -> World {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] =
                a[0][r] * b[c][0] + a[1][r] * b[c][1] + a[2][r] * b[c][2] + a[3][r] * b[c][3];
        }
    }
    out
}

fn transform(m: &World, p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

fn clamp01(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

fn f32_le(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u16_le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn decode_index(ct: ComponentType, b: &[u8]) -> u32 {
    match ct {
        ComponentType::U8 => b[0] as u32,
        ComponentType::U16 => u16_le(b, 0) as u32,
        ComponentType::U32 => u32_le(b, 0),
        _ => 0,
    }
}

fn is_data_uri(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
}

fn parse_data_uri(uri: &str, limit: usize) -> Result<Vec<u8>, String> {
    if !is_data_uri(uri) {
        return Err(tr("Invalid data URI", "Некорректный data URI").into());
    }
    let rest = &uri[5..];
    let comma = rest
        .find(',')
        .ok_or_else(|| tr("Invalid data URI", "Некорректный data URI").to_string())?;
    let meta = &rest[..comma];
    let payload = &rest[comma + 1..];
    let is_base64 = meta
        .split(';')
        .any(|part| part.eq_ignore_ascii_case("base64"));
    if is_base64 {
        decode_base64(payload.as_bytes(), limit)
    } else {
        percent_decode_bytes(payload.as_bytes(), limit)
    }
}

fn decode_base64(input: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.try_reserve((input.len() / 4 * 3).min(limit))
        .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut syms = 0usize;
    let mut pads = 0usize;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pads += 1;
            if pads > 2 {
                return Err(tr("Invalid base64", "Некорректный base64").into());
            }
            continue;
        }
        if pads > 0 {
            return Err(tr("Invalid base64", "Некорректный base64").into());
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(tr("Invalid base64", "Некорректный base64").into()),
        };
        syms += 1;
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= limit {
                return Err(tr("Total data limit exceeded", "Превышен общий лимит данных").into());
            }
            out.push(((acc >> bits) & 0xff) as u8);
            if bits == 0 {
                acc = 0;
            } else {
                acc &= (1u32 << bits) - 1;
            }
        }
    }
    if syms % 4 == 1 || (pads > 0 && !(syms + pads).is_multiple_of(4)) {
        return Err(tr("Invalid base64", "Некорректный base64").into());
    }
    Ok(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_bytes(input: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.try_reserve(input.len().min(limit))
        .map_err(|_| tr("Out of memory", "Недостаточно памяти").to_string())?;
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        let byte = if b == b'%' {
            if i + 2 >= input.len() {
                return Err(tr("Invalid percent-encoding", "Некорректный %-код").into());
            }
            let hi = hex_val(input[i + 1])
                .ok_or_else(|| tr("Invalid percent-encoding", "Некорректный %-код").to_string())?;
            let lo = hex_val(input[i + 2])
                .ok_or_else(|| tr("Invalid percent-encoding", "Некорректный %-код").to_string())?;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            b
        };
        if out.len() >= limit {
            return Err(tr("Total data limit exceeded", "Превышен общий лимит данных").into());
        }
        out.push(byte);
    }
    Ok(out)
}

fn percent_decode_str(uri: &str) -> Result<String, String> {
    let bytes = percent_decode_bytes(uri.as_bytes(), uri.len())?;
    String::from_utf8(bytes).map_err(|_| tr("Invalid URI", "Некорректный URI").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tmp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "stonemesh_gltf_{}_{}_{}",
            std::process::id(),
            tag,
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn le_f32(v: &mut Vec<u8>, x: f32) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    fn le_u16(v: &mut Vec<u8>, x: u16) {
        v.extend_from_slice(&x.to_le_bytes());
    }

    fn triangle_buffer() -> Vec<u8> {
        let mut b = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            le_f32(&mut b, p[0]);
            le_f32(&mut b, p[1]);
            le_f32(&mut b, p[2]);
        }
        for uv in [[0.25f32, 0.75], [0.5, 0.25], [0.75, 0.5]] {
            le_f32(&mut b, uv[0]);
            le_f32(&mut b, uv[1]);
        }
        for i in [0u16, 1, 2] {
            le_u16(&mut b, i);
        }
        b
    }

    fn b64(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut s = String::new();
        for c in data.chunks(3) {
            let b0 = c[0];
            let b1 = c.get(1).copied().unwrap_or(0);
            let b2 = c.get(2).copied().unwrap_or(0);
            s.push(T[(b0 >> 2) as usize] as char);
            s.push(T[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
            if c.len() > 1 {
                s.push(T[(((b1 & 15) << 2) | (b2 >> 6)) as usize] as char);
            } else {
                s.push('=');
            }
            if c.len() > 2 {
                s.push(T[(b2 & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
        s
    }

    fn make_glb(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut j = json.as_bytes().to_vec();
        while !j.len().is_multiple_of(4) {
            j.push(b' ');
        }
        let mut b = bin.to_vec();
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        let total = 12 + 8 + j.len() + 8 + b.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(j.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&j);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&b);
        out
    }

    #[test]
    fn material_variants_are_per_primitive_and_keep_original_with_invalid_mappings() {
        let json = r#"{
          "asset":{"version":"2.0"},"extensionsUsed":["KHR_materials_variants","KHR_texture_transform"],
          "extensions":{"KHR_materials_variants":{"variants":[{"name":"Alternate"},{"name":"Conflict"},{"name":"No mapping"}]}},
          "scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
          "meshes":[{"primitives":[
            {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":0,
             "extensions":{"KHR_materials_variants":{"mappings":[{"material":1,"variants":[0,1,99]},{"material":2,"variants":[1]},{"material":99,"variants":[2]}]}}},
            {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":0}]}],
          "materials":[{"pbrMetallicRoughness":{"baseColorFactor":[1,0,0,1]}},
                       {"pbrMetallicRoughness":{"baseColorFactor":[0,1,0,1],"baseColorTexture":{"index":0,"extensions":{"KHR_texture_transform":{"offset":[0.125,0.25]}}}}},
                       {"pbrMetallicRoughness":{"baseColorFactor":[0,0,1,1]}}],
          "images":[{"uri":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR42mP8z8AABYAB/54J1X4AAAAASUVORK5CYII="}],
          "textures":[{"source":0}],
          "buffers":[{"byteLength":66}],"bufferViews":[
          {"buffer":0,"byteOffset":0,"byteLength":36},
          {"buffer":0,"byteOffset":36,"byteLength":24},
          {"buffer":0,"byteOffset":60,"byteLength":6}],
          "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                       {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                       {"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}]
        }"#;
        let model = load(&make_glb(json, &triangle_buffer()), Path::new(".")).unwrap();
        assert_eq!(model.triangles, 2);
        assert_eq!(
            model.meta.material_variants,
            ["Alternate", "Conflict", "No mapping"]
        );
        assert_eq!(
            model.parts.len(),
            2,
            "mapped and unmapped primitives must not be merged"
        );
        assert_eq!(model.parts[0].color, [1., 0., 0.]);
        assert_eq!(model.parts[1].color, [1., 0., 0.]);
        let variant = &model.parts[0].variants[0];
        assert_eq!(model.parts[0].variants.len(), 1);
        assert_eq!(variant.ids, [0]);
        assert_eq!(variant.style.color, [0., 1., 0.]);
        assert!(variant.style.texture.is_some());
        assert_eq!(model.parts[0].vertices[0].uv, [0.25, 0.75]);
        assert_eq!(variant.uvs.as_ref().unwrap()[0], [0.375, 1.0]);
        assert!(model.parts[1].variants.is_empty());
    }
    #[test]
    fn external_percent_encoded_buffer_world_transform_and_counts() {
        let dir = tmp_dir("external");
        let bytes = triangle_buffer();
        std::fs::write(dir.join("buf data.bin"), &bytes).unwrap();
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[
                {"children":[1],"translation":[10,0,0]},
                {"mesh":0,"translation":[0,2,0]}
            ],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0,"TEXCOORD_0":1},
                "indices":2
            }]}],
            "buffers":[{"uri":"buf%20data.bin","byteLength":66}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24},
                {"buffer":0,"byteOffset":60,"byteLength":6}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}
            ]
        }"#;
        let model = load(json.as_bytes(), &dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(model.parts.len(), 1);
        let part = &model.parts[0];
        assert_eq!(part.color, [0.8; 3]);
        assert!(part.texture.is_none());
        assert_eq!(model.faces, 1);
        assert_eq!(model.triangles, 1);
        assert_eq!(model.quads, None);
        assert_eq!(part.vertices.len(), 3);
        assert_eq!(part.vertices[0].pos, [10.0, 2.0, 0.0]);
        assert_eq!(part.vertices[1].pos, [11.0, 2.0, 0.0]);
        assert_eq!(part.vertices[2].pos, [10.0, 3.0, 0.0]);
        assert_eq!(part.vertices[0].uv, [0.25, 0.75]);
        assert!(model.meta.has_uvs);
        assert_eq!(model.meta.uv_sets, 1);
    }

    #[test]
    fn embedded_base64_buffer_and_tinted_texture() {
        let bytes = triangle_buffer();
        let json = format!(
            r#"{{
                "asset":{{"version":"2.0"}},
                "scene":0,
                "scenes":[{{"nodes":[0]}}],
                "nodes":[{{"mesh":0}}],
                "materials":[{{"name":"paint","pbrMetallicRoughness":{{
                    "baseColorFactor":[0.5,0.25,1.0,1.0],
                    "baseColorTexture":{{"index":0}}
                }}}}],
                "textures":[{{"source":0}}],
                "images":[{{"uri":"data:image/png;base64,AAAA"}}],
                "meshes":[{{"primitives":[{{
                    "attributes":{{"POSITION":0,"TEXCOORD_0":1}},
                    "indices":2,
                    "material":0
                }}]}}],
                "buffers":[{{"uri":"data:application/octet-stream;base64,{}","byteLength":66}}],
                "bufferViews":[
                    {{"buffer":0,"byteOffset":0,"byteLength":36}},
                    {{"buffer":0,"byteOffset":36,"byteLength":24}},
                    {{"buffer":0,"byteOffset":60,"byteLength":6}}
                ],
                "accessors":[
                    {{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
                    {{"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}},
                    {{"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}}
                ]
            }}"#,
            b64(&bytes)
        );
        let model = load(json.as_bytes(), Path::new(".")).unwrap();
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].color, [0.5, 0.25, 1.0]);
        assert_eq!(model.parts[0].texture, Some(0));
        assert_eq!(model.images.len(), 1);
        match &model.images[0] {
            Image::Bytes(b) => assert_eq!(b, &[0, 0, 0]),
            _ => panic!("expected bytes"),
        }
        assert_eq!(model.parts[0].vertices[1].uv, [0.5, 0.25]);
        assert_eq!(model.meta.material_names, ["paint"]);
        assert_eq!(model.meta.textures.len(), 1);
        assert_eq!(model.meta.textures[0].source, "embedded");
        assert!(model.meta.missing_textures.is_empty());
    }

    #[test]
    fn glb_bin_buffer_and_missing_image_do_not_block_geometry() {
        let mut bin = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]] {
            le_f32(&mut bin, p[0]);
            le_f32(&mut bin, p[1]);
            le_f32(&mut bin, p[2]);
        }
        for i in [0u8, 1, 2] {
            bin.push(i);
        }
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
            "textures":[{"source":0}],
            "images":[{"uri":"missing.png"}],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0},
                "indices":1,
                "material":0
            }]}],
            "buffers":[{"byteLength":39}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":3}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5121,"count":3,"type":"SCALAR"}
            ]
        }"#;
        let glb = make_glb(json, &bin);
        let model = load(&glb, Path::new(".")).unwrap();
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].vertices.len(), 3);
        assert_eq!(model.parts[0].vertices[1].pos, [2.0, 0.0, 0.0]);
        assert_eq!(model.parts[0].texture, Some(0));
        assert!(matches!(model.images[0], Image::File(_)));
        assert_eq!(model.faces, 1);
        assert_eq!(model.triangles, 1);
        assert_eq!(model.quads, None);
        assert_eq!(model.meta.missing_textures, ["missing.png"]);
        assert_eq!(model.meta.textures[0].source, "missing");
        assert!(!model.meta.has_uvs);
    }

    #[test]
    fn malformed_inputs_and_cycles_are_rejected() {
        let cycle = r#"{
            "asset":{"version":"2.0"},
            "scenes":[{"nodes":[0]}],
            "nodes":[{"children":[0]}]
        }"#;
        assert!(load(cycle.as_bytes(), Path::new(".")).is_err());

        let huge = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "buffers":[{"uri":"data:application/octet-stream;base64,AAAA","byteLength":3}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":3}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":4000000000,"type":"VEC3"}]
        }"#;
        assert!(load(huge.as_bytes(), Path::new(".")).is_err());

        let network = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "buffers":[{"uri":"https://example.com/a.bin","byteLength":3}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":3}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}]
        }"#;
        assert!(load(network.as_bytes(), Path::new(".")).is_err());

        let bad_glb = [b'g', b'l', b'T', b'F', 2, 0, 0, 0, 4, 0, 0, 0];
        assert!(load(&bad_glb, Path::new(".")).is_err());
    }
    #[test]
    fn quantized_position_stride_and_world_transform() {
        let json = r#"{
          "asset":{"version":"2.0"},"extensionsRequired":["KHR_mesh_quantization"],
          "nodes":[{"mesh":0,"translation":[-1,2,0],"scale":[0.5,0.5,0.5]}],
          "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
          "buffers":[{"byteLength":24}],
          "bufferViews":[{"buffer":0,"byteLength":24,"byteStride":8}],
          "accessors":[{"bufferView":0,"componentType":5123,"count":3,"type":"VEC3"}]
        }"#;
        let bin: Vec<u8> = [0u16, 0, 0, 99, 16383, 0, 0, 99, 0, 6, 2, 99]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let m = load(&make_glb(json, &bin), Path::new(".")).unwrap();
        let v = &m.parts[0].vertices;
        assert_eq!(v[1].pos, [8190.5, 2., 0.]);
        assert_eq!(v[2].pos, [-1., 5., 1.]);
    }

    #[test]
    fn signed_normalized_sparse_position() {
        let json = r#"{
          "asset":{"version":"2.0"},"extensionsRequired":["KHR_mesh_quantization"],
          "nodes":[{"mesh":0}],"meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
          "buffers":[{"byteLength":8}],
          "bufferViews":[{"buffer":0,"byteLength":1},{"buffer":0,"byteOffset":4,"byteLength":4}],
          "accessors":[{"componentType":5120,"normalized":true,"count":3,"type":"VEC3",
              "sparse":{"count":1,"indices":{"bufferView":0,"componentType":5121},"values":{"bufferView":1}}}]
        }"#;
        let m = load(
            &make_glb(json, &[1, 0, 0, 0, 128, 127, 0, 0]),
            Path::new("."),
        )
        .unwrap();
        assert_eq!(m.parts[0].vertices[1].pos, [-1., 1., 0.]);
    }

    fn transformed_model() -> Model {
        let json = r#"{
          "asset":{"version":"2.0"},"extensionsRequired":["EXT_texture_webp"],
          "nodes":[{"mesh":0}],
          "meshes":[{"primitives":[{"attributes":{"POSITION":0,"TEXCOORD_1":1},"material":0}]}],
          "buffers":[{"byteLength":66}],
          "bufferViews":[{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":24}],
          "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                       {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}],
          "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0,
            "extensions":{"KHR_texture_transform":{"texCoord":1,"scale":[16,2],"offset":[1,2],"rotation":1.57079633}}}}}],
          "textures":[{"extensions":{"EXT_texture_webp":{"source":0}}}],
          "images":[{"uri":"albedo.webp"}]
        }"#;
        load(&make_glb(json, &triangle_buffer()), Path::new(".")).unwrap()
    }
    #[test]
    fn transformed_uv_set() {
        let m = transformed_model();
        let uv = m.parts[0].vertices[0].uv;
        assert!(
            (uv[0] + 0.5).abs() < 1e-5 && (uv[1] - 6.).abs() < 1e-5,
            "{uv:?}"
        );
    }
    #[test]
    fn webp_only_source() {
        let m = transformed_model();
        assert_eq!(m.parts[0].texture, Some(0));
        assert!(matches!(&m.images[0],Image::File(p) if p.ends_with("albedo.webp")));
    }

    #[test]
    fn alpha_modes_cutoff_and_factor() {
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[
                {"name":"plain"},
                {"name":"mask","alphaMode":"MASK","alphaCutoff":0.3,
                 "pbrMetallicRoughness":{"baseColorFactor":[0.5,0.25,1,0.4]}},
                {"name":"blend","alphaMode":"BLEND",
                 "pbrMetallicRoughness":{"baseColorFactor":[0.5,0.5,0.5,0.25]}},
                {"name":"opaque","alphaMode":"OPAQUE","alphaCutoff":0.9,
                 "pbrMetallicRoughness":{"baseColorFactor":[1,1,1,0]}}
            ],
            "meshes":[{"primitives":[
                {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":0},
                {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":1},
                {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":2},
                {"attributes":{"POSITION":0,"TEXCOORD_0":1},"indices":2,"material":3}
            ]}],
            "buffers":[{"byteLength":66}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24},
                {"buffer":0,"byteOffset":60,"byteLength":6}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}
            ]
        }"#;
        let m = load(&make_glb(json, &triangle_buffer()), Path::new(".")).unwrap();
        assert_eq!(m.parts.len(), 4);
        assert_eq!(m.parts[0].alpha_mode, AlphaMode::Opaque);
        assert_eq!(m.parts[0].alpha_cutoff, 0.5);
        assert_eq!(m.parts[0].alpha_factor, 1.0);
        assert_eq!(m.parts[1].alpha_mode, AlphaMode::Mask);
        assert_eq!(m.parts[1].alpha_cutoff, 0.3);
        assert_eq!(m.parts[1].alpha_factor, 0.4);
        assert_eq!(m.parts[2].alpha_mode, AlphaMode::Blend);
        assert_eq!(m.parts[2].alpha_factor, 0.25);
        assert_eq!(m.parts[3].alpha_mode, AlphaMode::Opaque);
        assert_eq!(m.parts[3].alpha_cutoff, 0.9);
        assert_eq!(m.parts[3].alpha_factor, 0.0);
        assert_eq!(m.parts[0].wrap_s, WrapMode::Repeat);
        assert_eq!(m.parts[0].wrap_t, WrapMode::Repeat);
    }

    #[test]
    fn sampler_wrap_modes_are_read_per_texture() {
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
            "textures":[{"source":0,"sampler":0}],
            "samplers":[{"wrapS":33071,"wrapT":33648}],
            "images":[{"uri":"data:image/png;base64,AAAA"}],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0,"TEXCOORD_0":1},
                "indices":2,
                "material":0
            }]}],
            "buffers":[{"byteLength":66}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24},
                {"buffer":0,"byteOffset":60,"byteLength":6}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"}
            ]
        }"#;
        let m = load(&make_glb(json, &triangle_buffer()), Path::new(".")).unwrap();
        assert_eq!(m.parts[0].alpha_mode, AlphaMode::Opaque);
        assert_eq!(m.parts[0].wrap_s, WrapMode::ClampToEdge);
        assert_eq!(m.parts[0].wrap_t, WrapMode::MirroredRepeat);
    }

    #[test]
    fn textured_missing_uv_is_rejected_but_untextured_without_uv_loads() {
        let untextured = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorFactor":[1,0,0,1]}}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],
            "buffers":[{"byteLength":66}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}]
        }"#;
        let m = load(&make_glb(untextured, &triangle_buffer()), Path::new(".")).unwrap();
        assert_eq!(m.parts.len(), 1);
        assert!(m.parts[0].texture.is_none());
        assert_eq!(m.parts[0].alpha_mode, AlphaMode::Opaque);

        let textured_no_uv = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
            "textures":[{"source":0}],
            "images":[{"uri":"data:image/png;base64,AAAA"}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"material":0}]}],
            "buffers":[{"byteLength":66}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36}],
            "accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}]
        }"#;
        let err = load(
            &make_glb(textured_no_uv, &triangle_buffer()),
            Path::new("."),
        )
        .unwrap_err();
        assert!(err.contains("TEXCOORD_0"), "{err}");

        let missing_selected = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0,"texCoord":1}}}],
            "textures":[{"source":0}],
            "images":[{"uri":"data:image/png;base64,AAAA"}],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0,"TEXCOORD_0":1},
                "material":0
            }]}],
            "buffers":[{"byteLength":66}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"}
            ]
        }"#;
        let err = load(
            &make_glb(missing_selected, &triangle_buffer()),
            Path::new("."),
        )
        .unwrap_err();
        assert!(err.contains("TEXCOORD_1"), "{err}");
    }

    #[test]
    fn missing_external_texture_keeps_geometry_without_uv_but_existing_file_requires_uv() {
        let template = |uri: &str| {
            format!(
                r#"{{
                    "asset":{{"version":"2.0"}},
                    "scene":0,
                    "scenes":[{{"nodes":[0]}}],
                    "nodes":[{{"mesh":0}}],
                    "materials":[{{"pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],
                    "textures":[{{"source":0}}],
                    "images":[{{"uri":"{uri}"}}],
                    "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"material":0}}]}}],
                    "buffers":[{{"byteLength":66}}],
                    "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":36}}],
                    "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}}]
                }}"#
            )
        };
        let dir = tmp_dir("uv-availability");
        let missing = template("missing.png");
        let m = load(&make_glb(&missing, &triangle_buffer()), &dir).unwrap();
        assert_eq!(m.parts.len(), 1);
        assert_eq!(m.parts[0].texture, Some(0));
        assert_eq!(m.meta.missing_textures, ["missing.png"]);
        assert!(matches!(&m.images[0], Image::File(p) if p.ends_with("missing.png")));

        std::fs::write(dir.join("present.png"), b"not-an-image").unwrap();
        let present = template("present.png");
        let err = load(&make_glb(&present, &triangle_buffer()), &dir).unwrap_err();
        assert!(err.contains("TEXCOORD_0"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mixed_skinned_and_static_primitives_partition_with_material_and_transform() {
        let mut buf = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for v in p {
                le_f32(&mut buf, v);
            }
        }
        for uv in [[0.25f32, 0.75], [0.5, 0.25], [0.75, 0.5]] {
            for v in uv {
                le_f32(&mut buf, v);
            }
        }
        while buf.len() < 64 {
            buf.push(0);
        }
        for i in [0u16, 1, 2] {
            le_u16(&mut buf, i);
        }
        while buf.len() < 72 {
            buf.push(0);
        }
        for _ in 0..3 {
            for j in [0u16, 0, 0, 0] {
                le_u16(&mut buf, j);
            }
        }
        for _ in 0..3 {
            for w in [1.0f32, 0.0, 0.0, 0.0] {
                le_f32(&mut buf, w);
            }
        }
        assert_eq!(buf.len(), 144);
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0,1]}],
            "nodes":[
                {"name":"prop","mesh":0,"translation":[10,0,0]},
                {"name":"rig","mesh":1,"translation":[0,5,0],"skin":0},
                {"name":"joint","translation":[0,0,1]}
            ],
            "skins":[{"joints":[2]}],
            "materials":[{
                "alphaMode":"MASK",
                "alphaCutoff":0.25,
                "pbrMetallicRoughness":{"baseColorFactor":[0.5,0.25,1.0,0.75]}
            }],
            "meshes":[
                {"name":"prop","primitives":[{
                    "attributes":{"POSITION":0,"TEXCOORD_0":1},
                    "indices":2,
                    "material":0
                }]},
                {"name":"rig","primitives":[{
                    "attributes":{"POSITION":0,"TEXCOORD_0":1,"JOINTS_0":3,"WEIGHTS_0":4},
                    "indices":2,
                    "material":0
                }]}
            ],
            "buffers":[{"byteLength":144}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24},
                {"buffer":0,"byteOffset":64,"byteLength":6},
                {"buffer":0,"byteOffset":72,"byteLength":24},
                {"buffer":0,"byteOffset":96,"byteLength":48}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":2,"componentType":5123,"count":3,"type":"SCALAR"},
                {"bufferView":3,"componentType":5123,"count":3,"type":"VEC4"},
                {"bufferView":4,"componentType":5126,"count":3,"type":"VEC4"}
            ]
        }"#;
        let model = load(&make_glb(json, &buf), Path::new(".")).unwrap();
        assert_eq!(model.parts.len(), 2);
        assert_eq!(model.faces, 2);
        assert_eq!(model.triangles, 2);
        let prop = model.parts.iter().find(|part| !part.skinned).unwrap();
        let rig = model.parts.iter().find(|part| part.skinned).unwrap();
        for part in [prop, rig] {
            assert_eq!(part.vertices.len(), 3);
            assert_eq!(part.color, [0.5, 0.25, 1.0]);
            assert_eq!(part.texture, None);
            assert_eq!(part.alpha_mode, AlphaMode::Mask);
            assert_eq!(part.alpha_cutoff, 0.25);
            assert_eq!(part.alpha_factor, 0.75);
            assert_eq!(part.vertices[0].uv, [0.25, 0.75]);
        }
        assert_eq!(prop.vertices[0].pos, [10.0, 0.0, 0.0]);
        assert_eq!(prop.vertices[1].pos, [11.0, 0.0, 0.0]);
        assert_eq!(rig.vertices[0].pos, [0.0, 5.0, 0.0]);
        assert_eq!(rig.vertices[2].pos, [0.0, 6.0, 0.0]);
    }

    #[test]
    fn texture_transform_override_selects_uv_set() {
        let mut buf = Vec::new();
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for v in p {
                le_f32(&mut buf, v);
            }
        }
        let uv0 = [[0.1f32, 0.2], [0.3, 0.4], [0.5, 0.6]];
        let uv1 = [[0.25f32, 0.75], [0.5, 0.25], [0.75, 0.5]];
        for uv in uv0.iter().chain(uv1.iter()) {
            for v in *uv {
                le_f32(&mut buf, v);
            }
        }
        for i in [0u16, 1, 2] {
            le_u16(&mut buf, i);
        }
        let json = r#"{
            "asset":{"version":"2.0"},
            "scene":0,
            "scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{
                "attributes":{"POSITION":0,"TEXCOORD_0":1,"TEXCOORD_1":2},
                "indices":3,
                "material":0
            }]}],
            "materials":[{"pbrMetallicRoughness":{"baseColorTexture":{"index":0,
                "texCoord":0,"extensions":{"KHR_texture_transform":{
                    "texCoord":1,"scale":[2,3],"offset":[0.1,0.2],"rotation":0.5}}}}}],
            "textures":[{"source":0}],
            "images":[{"uri":"data:image/png;base64,AAAA"}],
            "buffers":[{"byteLength":90}],
            "bufferViews":[
                {"buffer":0,"byteOffset":0,"byteLength":36},
                {"buffer":0,"byteOffset":36,"byteLength":24},
                {"buffer":0,"byteOffset":60,"byteLength":24},
                {"buffer":0,"byteOffset":84,"byteLength":6}
            ],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":2,"componentType":5126,"count":3,"type":"VEC2"},
                {"bufferView":3,"componentType":5123,"count":3,"type":"SCALAR"}
            ]
        }"#;
        let m = load(&make_glb(json, &buf), Path::new(".")).unwrap();
        let expected: Vec<[f32; 2]> = uv1
            .iter()
            .map(|&uv| model::apply_uv_affine(uv, model::uv_affine([2., 3.], 0.5, [0.1, 0.2])))
            .collect();
        for (i, vertex) in m.parts[0].vertices.iter().enumerate() {
            let uv = vertex.uv;
            assert!((uv[0] - expected[i][0]).abs() < 1e-5, "{uv:?}");
            assert!((uv[1] - expected[i][1]).abs() < 1e-5, "{uv:?}");
            assert!((uv[0] - uv0[i][0]).abs() > 1e-3 || (uv[1] - uv0[i][1]).abs() > 1e-3);
        }
    }
}
