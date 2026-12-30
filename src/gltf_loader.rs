use crate::model::{self, Image, Model, Part, Vertex, MAX_VERTICES};
use gltf::json;
use gltf::json::accessor::{ComponentType, Type as AccessorType};
use gltf::json::validation::Checked;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_TOTAL_BYTES: usize = 512 * 1024 * 1024;
const MAX_DEPTH: usize = 128;
const MAX_NODE_VISITS: usize = 1_000_000;

type World = [[f32; 4]; 4];

#[derive(Clone, Copy)]
struct MatInfo {
    color: [f32; 3],
    texture: Option<usize>,
    uv_set: u32,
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
    part_map: HashMap<Option<usize>, usize>,
    mat_cache: HashMap<Option<usize>, MatInfo>,
    image_cache: HashMap<usize, Option<usize>>,
    image_bytes: usize,
    total_vertices: usize,
    node_visits: usize,
}

pub fn load(data: &[u8], parent: &Path) -> Result<Model, String> {
    let gltf = parse(data)?;
    let root = gltf.document.as_json();
    if !root.asset.version.starts_with("2.") {
        return Err("Поддерживается glTF 2.0".into());
    }
    if root.buffers.len() > 2048 {
        return Err("Слишком много буферов".into());
    }
    let buffers = load_buffers(root, gltf.blob.as_deref(), parent);
    let mut loader = Loader {
        root,
        buffers: &buffers,
        parent,
        model: Model {
            quads: None,
            ..Default::default()
        },
        part_map: HashMap::new(),
        mat_cache: HashMap::new(),
        image_cache: HashMap::new(),
        image_bytes: 0,
        total_vertices: 0,
        node_visits: 0,
    };
    loader.traverse()?;
    Ok(loader.model)
}

fn parse(data: &[u8]) -> Result<gltf::Gltf, String> {
    if data.starts_with(b"glTF") {
        if data.len() < 12 {
            return Err("Повреждённый GLB".into());
        }
        let len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
        if len < 12 || len > data.len() {
            return Err("Повреждённый GLB".into());
        }
    }
    gltf::Gltf::from_slice_without_validation(data).map_err(|e| format!("Ошибка glTF: {e}"))
}

fn load_buffers(
    root: &json::Root,
    blob: Option<&[u8]>,
    parent: &Path,
) -> Vec<Result<Vec<u8>, String>> {
    let mut remaining = MAX_TOTAL_BYTES;
    let mut out = Vec::with_capacity(root.buffers.len());
    for buffer in &root.buffers {
        match load_buffer(buffer, blob, parent, remaining) {
            Ok((data, used)) => match remaining.checked_sub(used) {
                Some(left) => {
                    remaining = left;
                    out.push(Ok(data));
                }
                None => out.push(Err("Превышен общий лимит данных".into())),
            },
            Err(e) => out.push(Err(e)),
        }
    }
    out
}

fn load_buffer(
    buffer: &json::buffer::Buffer,
    blob: Option<&[u8]>,
    parent: &Path,
    remaining: usize,
) -> Result<(Vec<u8>, usize), String> {
    let byte_len = usize::try_from(buffer.byte_length.0)
        .map_err(|_| "Некорректная длина буфера".to_string())?;
    if byte_len > remaining {
        return Err("Превышен общий лимит данных".into());
    }
    let (mut data, used) = if let Some(uri) = buffer.uri.as_deref() {
        read_uri(uri, parent, remaining)?
    } else {
        let blob = blob.ok_or_else(|| "Отсутствуют BIN-данные".to_string())?;
        if blob.len() < byte_len {
            return Err("Некорректный размер буфера".into());
        }
        let mut data = Vec::new();
        data.try_reserve_exact(byte_len)
            .map_err(|_| "Недостаточно памяти".to_string())?;
        data.extend_from_slice(&blob[..byte_len]);
        (data, byte_len)
    };
    if data.len() < byte_len {
        return Err("Буфер меньше заявленной длины".into());
    }
    if used > remaining {
        return Err("Превышен общий лимит данных".into());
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
            .ok_or_else(|| "Недопустимый путь ресурса".to_string())?;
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
                .ok_or_else(|| "Неверный индекс сцены".to_string())?;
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
            return Err("Слишком глубокая иерархия узлов".into());
        }
        if !path.insert(node_index) {
            return Err("Цикл в иерархии узлов".into());
        }
        self.node_visits += 1;
        if self.node_visits > MAX_NODE_VISITS {
            return Err("Слишком много узлов сцены".into());
        }
        let root: &'a json::Root = self.root;
        let node = root
            .nodes
            .get(node_index)
            .ok_or_else(|| "Неверный индекс узла".to_string())?;
        let local = node_matrix(node);
        let world = mul(parent, &local);
        if let Some(mesh_idx) = node.mesh.as_ref() {
            let mesh = root
                .meshes
                .get(mesh_idx.value())
                .ok_or_else(|| "Неверный индекс меша".to_string())?;
            for prim in &mesh.primitives {
                self.add_primitive(prim, &world)?;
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
    ) -> Result<(), String> {
        let kind = match &prim.mode {
            Checked::Valid(json::mesh::Mode::Triangles) => Kind::Triangles,
            Checked::Valid(json::mesh::Mode::TriangleStrip) => Kind::Strip,
            Checked::Valid(json::mesh::Mode::TriangleFan) => Kind::Fan,
            Checked::Valid(_) => return Ok(()),
            Checked::Invalid => return Err("Некорректный режим примитива".into()),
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
        let pos_idx = pos_idx.ok_or_else(|| "У примитива нет POSITION".to_string())?;
        let pos_count = accessor_count(self.root, pos_idx)?;
        if pos_count == 0 {
            return Ok(());
        }
        if pos_count > MAX_VERTICES.saturating_add(2) {
            return Err("Слишком много вершин в источнике".into());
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
            .ok_or_else(|| "Слишком много вершин".to_string())?;
        if out_verts > MAX_VERTICES.saturating_sub(self.total_vertices) {
            return Err("Слишком много вершин".into());
        }
        let positions = read_positions(self.root, self.buffers, pos_idx)?;
        if positions.len() != pos_count {
            return Err("Некорректный аксессор POSITION".into());
        }
        let uvs = if let Some(idx) = uv_idx {
            if accessor_count(self.root, idx)? != pos_count {
                return Err("Неверное количество UV".into());
            }
            let uv = read_uv(self.root, self.buffers, idx)?;
            if uv.len() != pos_count {
                return Err("Несогласованный аксессор TEXCOORD".into());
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
        let part_index = match self.part_map.get(&mat_key) {
            Some(&i) => i,
            None => {
                let i = self.model.parts.len();
                self.model.parts.push(Part {
                    vertices: Vec::new(),
                    color: mat.color,
                    texture: mat.texture,
                });
                self.part_map.insert(mat_key, i);
                i
            }
        };
        let part = &mut self.model.parts[part_index];
        part.vertices
            .try_reserve(vertices.len())
            .map_err(|_| "Недостаточно памяти".to_string())?;
        part.vertices.extend(vertices);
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
                uv_set: 0,
            },
            Some(index) => {
                let root = self.root;
                let material = root
                    .materials
                    .get(index)
                    .ok_or_else(|| "Неверный индекс материала".to_string())?;
                let pbr = &material.pbr_metallic_roughness;
                let factor = pbr.base_color_factor.0;
                let tint = [clamp01(factor[0]), clamp01(factor[1]), clamp01(factor[2])];
                let tex = pbr
                    .base_color_texture
                    .as_ref()
                    .map(|t| (t.tex_coord, t.index.value()));
                let uv_set = tex.map_or(0, |t| t.0);
                let texture = if let Some((_, tex_index)) = tex {
                    let source = root.textures.get(tex_index).map(|t| t.source.value());
                    match source {
                        Some(image_index) if image_index != u32::MAX as usize => {
                            self.resolve_image(image_index)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let color = if texture.is_some() || tint != [1.0; 3] {
                    tint
                } else {
                    [0.8; 3]
                };
                MatInfo {
                    color,
                    texture,
                    uv_set,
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

fn accessor_count(root: &json::Root, index: usize) -> Result<usize, String> {
    let accessor = root
        .accessors
        .get(index)
        .ok_or_else(|| "Неверный индекс аксессора".to_string())?;
    usize::try_from(accessor.count.0).map_err(|_| "Слишком большой аксессор".into())
}

fn accessor_info(
    root: &json::Root,
    index: usize,
) -> Result<(usize, ComponentType, AccessorType, &json::Accessor), String> {
    let accessor = root
        .accessors
        .get(index)
        .ok_or_else(|| "Неверный индекс аксессора".to_string())?;
    let count =
        usize::try_from(accessor.count.0).map_err(|_| "Слишком большой аксессор".to_string())?;
    let ct = match &accessor.component_type {
        Checked::Valid(g) => g.0,
        Checked::Invalid => return Err("Некорректный тип компонента".into()),
    };
    let dims = match &accessor.type_ {
        Checked::Valid(t) => *t,
        Checked::Invalid => return Err("Некорректный тип аксессора".into()),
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
        .ok_or_else(|| "Неверный индекс bufferView".to_string())?;
    let data = match buffers.get(view.buffer.value()) {
        Some(Ok(v)) => v,
        Some(Err(e)) => return Err(e.clone()),
        None => return Err("Неверный индекс буфера".into()),
    };
    let offset = usize::try_from(view.byte_offset.map_or(0, |o| o.0))
        .map_err(|_| "Слишком большой offset".to_string())?;
    let len = usize::try_from(view.byte_length.0)
        .map_err(|_| "Слишком большая длина bufferView".to_string())?;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| "Слишком большой bufferView".to_string())?;
    let slice = data
        .get(offset..end)
        .ok_or_else(|| "bufferView выходит за пределы буфера".to_string())?;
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
        return Err("Некорректный шаг данных".into());
    }
    let span = stride
        .checked_mul(count - 1)
        .and_then(|x| x.checked_add(item_size))
        .ok_or_else(|| "Слишком большой аксессор".to_string())?;
    let end = offset
        .checked_add(span)
        .ok_or_else(|| "Слишком большой аксессор".to_string())?;
    if end > view_len {
        return Err("Аксессор выходит за пределы bufferView".into());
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
            .map_err(|_| "Слишком большой offset".to_string())?;
        let stride = meta.stride.unwrap_or(item_size);
        check_item_range(offset, stride, count, item_size, meta.len)?;
        Ok(Some((slice, offset, stride)))
    } else if accessor.sparse.is_none() {
        Err("У аксессора нет bufferView".into())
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
    let count =
        usize::try_from(sparse.count.0).map_err(|_| "Слишком большой sparse".to_string())?;
    if count > accessor_count {
        return Err("Некорректный sparse".into());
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
        Checked::Invalid => return Err("Некорректный тип индексов sparse".into()),
    };
    let idx_size = match idx_ct {
        ComponentType::U8 => 1,
        ComponentType::U16 => 2,
        ComponentType::U32 => 4,
        _ => return Err("Некорректный тип индексов sparse".into()),
    };
    let (idx_data, idx_meta) = view_slice(root, buffers, sparse.indices.buffer_view.value())?;
    let idx_offset = usize::try_from(sparse.indices.byte_offset.0)
        .map_err(|_| "Слишком большой offset".to_string())?;
    let idx_stride = idx_meta.stride.unwrap_or(idx_size);
    check_item_range(idx_offset, idx_stride, count, idx_size, idx_meta.len)?;
    let (val_data, val_meta) = view_slice(root, buffers, sparse.values.buffer_view.value())?;
    let val_offset = usize::try_from(sparse.values.byte_offset.0)
        .map_err(|_| "Слишком большой offset".to_string())?;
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
    let (count, ct, dims, accessor) = accessor_info(root, index)?;
    if dims != AccessorType::Vec3 || ct != ComponentType::F32 {
        return Err("POSITION должен быть FLOAT VEC3".into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let item_size = 12;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| "Недостаточно памяти".to_string())?;
    match base_layout(root, buffers, accessor, count, item_size)? {
        Some((slice, offset, stride)) => {
            for i in 0..count {
                let p = offset + stride * i;
                out.push([f32_le(slice, p), f32_le(slice, p + 4), f32_le(slice, p + 8)]);
            }
        }
        None => out.resize(count, [0.0; 3]),
    }
    if let Some(sparse) = accessor.sparse.as_ref() {
        let layout = sparse_layout(root, buffers, sparse, count, item_size)?;
        for k in 0..layout.count {
            let i = layout.index(k);
            if i >= count {
                return Err("Индекс sparse вне аксессора".into());
            }
            let b = layout.value(k, item_size);
            out[i] = [f32_le(b, 0), f32_le(b, 4), f32_le(b, 8)];
        }
    }
    Ok(out)
}

fn read_uv(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
) -> Result<Vec<[f32; 2]>, String> {
    let (count, ct, dims, accessor) = accessor_info(root, index)?;
    if dims != AccessorType::Vec2
        || !matches!(
            ct,
            ComponentType::U8 | ComponentType::U16 | ComponentType::F32
        )
    {
        return Err("Некорректный аксессор TEXCOORD".into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let item_size = ct.size() * 2;
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| "Недостаточно памяти".to_string())?;
    match base_layout(root, buffers, accessor, count, item_size)? {
        Some((slice, offset, stride)) => {
            for i in 0..count {
                let p = offset + stride * i;
                out.push(decode_uv(ct, &slice[p..p + item_size]));
            }
        }
        None => out.resize(count, [0.0; 2]),
    }
    if let Some(sparse) = accessor.sparse.as_ref() {
        let layout = sparse_layout(root, buffers, sparse, count, item_size)?;
        for k in 0..layout.count {
            let i = layout.index(k);
            if i >= count {
                return Err("Индекс sparse вне аксессора".into());
            }
            out[i] = decode_uv(ct, layout.value(k, item_size));
        }
    }
    Ok(out)
}

fn read_indices(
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
        return Err("Некорректный аксессор индексов".into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let item_size = ct.size();
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| "Недостаточно памяти".to_string())?;
    match base_layout(root, buffers, accessor, count, item_size)? {
        Some((slice, offset, stride)) => {
            for i in 0..count {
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
                return Err("Индекс sparse вне аксессора".into());
            }
            out[i] = decode_index(ct, layout.value(k, item_size));
        }
    }
    Ok(out)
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
        .map_err(|_| "Недостаточно памяти".to_string())?;
    for t in 0..tris {
        let sources: [usize; 3] = match kind {
            Kind::Triangles => [t * 3, t * 3 + 1, t * 3 + 2],
            Kind::Strip => {
                if t % 2 == 0 {
                    [t, t + 1, t + 2]
                } else {
                    [t + 1, t, t + 2]
                }
            }
            Kind::Fan => [0, t + 1, t + 2],
        };
        for i in sources {
            let src = match indices {
                Some(values) => *values
                    .get(i)
                    .ok_or_else(|| "Индекс вершины вне диапазона".to_string())?,
                None => {
                    u32::try_from(i).map_err(|_| "Слишком много вершин в источнике".to_string())?
                }
            };
            emit_vertex(&mut out, src, positions, uvs, world)?;
        }
    }
    if out.len() != out_verts {
        return Err("Внутренняя ошибка триангуляции".into());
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
    let p = *positions
        .get(i)
        .ok_or_else(|| "Индекс вершины вне диапазона".to_string())?;
    let uv = match uvs {
        Some(values) => *values
            .get(i)
            .ok_or_else(|| "Индекс TEXCOORD вне диапазона".to_string())?,
        None => [0.0, 0.0],
    };
    let pos = transform(world, p);
    if !pos.iter().all(|v| v.is_finite()) || !uv.iter().all(|v| v.is_finite()) {
        return Err("Некорректные координаты вершины".into());
    }
    out.push(Vertex { pos, uv });
    Ok(())
}

fn node_matrix(node: &json::scene::Node) -> World {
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

fn decode_uv(ct: ComponentType, b: &[u8]) -> [f32; 2] {
    match ct {
        ComponentType::U8 => [b[0] as f32 / 255.0, b[1] as f32 / 255.0],
        ComponentType::U16 => [u16_le(b, 0) as f32 / 65535.0, u16_le(b, 2) as f32 / 65535.0],
        ComponentType::F32 => [f32_le(b, 0), f32_le(b, 4)],
        _ => [0.0; 2],
    }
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
        return Err("Некорректный data URI".into());
    }
    let rest = &uri[5..];
    let comma = rest
        .find(',')
        .ok_or_else(|| "Некорректный data URI".to_string())?;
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
        .map_err(|_| "Недостаточно памяти".to_string())?;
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
                return Err("Некорректный base64".into());
            }
            continue;
        }
        if pads > 0 {
            return Err("Некорректный base64".into());
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("Некорректный base64".into()),
        };
        syms += 1;
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if out.len() >= limit {
                return Err("Превышен общий лимит данных".into());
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
        return Err("Некорректный base64".into());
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
        .map_err(|_| "Недостаточно памяти".to_string())?;
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        let byte = if b == b'%' {
            if i + 2 >= input.len() {
                return Err("Некорректный %-код".into());
            }
            let hi = hex_val(input[i + 1]).ok_or_else(|| "Некорректный %-код".to_string())?;
            let lo = hex_val(input[i + 2]).ok_or_else(|| "Некорректный %-код".to_string())?;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            b
        };
        if out.len() >= limit {
            return Err("Превышен общий лимит данных".into());
        }
        out.push(byte);
    }
    Ok(out)
}

fn percent_decode_str(uri: &str) -> Result<String, String> {
    let bytes = percent_decode_bytes(uri.as_bytes(), uri.len())?;
    String::from_utf8(bytes).map_err(|_| "Некорректный URI".into())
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
            "quickmesh_gltf_{}_{}_{}",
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
                "materials":[{{"pbrMetallicRoughness":{{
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
}
