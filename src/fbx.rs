use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use fbx_rs::{
    load_with_limits, Limits, LoadOptions, Material, Matrix, Mesh, Node, Scene, VertexAttribute,
};

use crate::model::{self, Image, Model, ModelMeta, Part, Vertex, MAX_VERTICES};

const MAX_INPUT: usize = 256 * 1024 * 1024;
const MAX_DECOMPRESSED: usize = 512 * 1024 * 1024;
const MAX_ALLOCATION: usize = 512 * 1024 * 1024;
const MAX_ARRAY_ELEMENTS: usize = 64 * 1024 * 1024;
const MAX_IMAGE: usize = 64 * 1024 * 1024;
const MAX_EMBEDDED_TOTAL: usize = 256 * 1024 * 1024;

fn limits() -> Limits {
    Limits {
        max_input_bytes: MAX_INPUT,
        max_decompressed_bytes: MAX_DECOMPRESSED,
        max_allocation: MAX_ALLOCATION,
        max_array_elements: MAX_ARRAY_ELEMENTS,
        max_nodes: 2_000_000,
        max_properties: 8_000_000,
        max_objects: 500_000,
        max_connections: 2_000_000,
        max_meshes: 200_000,
        max_layers: 8_000_000,
        max_string_length: 1024 * 1024,
        max_animation_keys: 2_000_000,
        max_deformer_work: 64 * 1024 * 1024,
        max_animation_work: 64 * 1024 * 1024,
        max_face_vertices: 1024 * 1024,
        max_triangulation_work: 64 * 1024 * 1024,
        ..Default::default()
    }
}

struct Builder<'a> {
    scene: &'a Scene,
    parent: &'a Path,
    images: Vec<Image>,
    tex_cache: Vec<Option<Option<usize>>>,
    styles: Vec<Option<([f32; 3], Option<usize>)>>,
    part_of: Vec<usize>,
    parts: Vec<Part>,
    embedded_bytes: usize,
    emitted: usize,
}

impl<'a> Builder<'a> {
    fn new(scene: &'a Scene, parent: &'a Path) -> Self {
        let keys = scene.materials().len().saturating_add(1);
        Self {
            scene,
            parent,
            images: Vec::new(),
            tex_cache: vec![None; scene.textures().len()],
            styles: vec![None; keys],
            part_of: vec![usize::MAX; keys],
            parts: Vec::new(),
            embedded_bytes: 0,
            emitted: 0,
        }
    }

    fn full(&self) -> bool {
        self.emitted.saturating_add(3) > MAX_VERTICES
    }

    fn part_for(&mut self, key: usize) -> Option<usize> {
        let existing = *self.part_of.get(key)?;
        if existing != usize::MAX {
            return Some(existing);
        }
        let (color, texture) = if key < self.scene.materials().len() {
            if let Some(style) = self.styles[key] {
                style
            } else {
                let style = material_style(
                    self.scene,
                    key,
                    self.parent,
                    &mut self.images,
                    &mut self.tex_cache,
                    &mut self.embedded_bytes,
                );
                self.styles[key] = Some(style);
                style
            }
        } else if key == self.scene.materials().len() {
            ([0.8; 3], None)
        } else {
            return None;
        };
        let index = self.parts.len();
        self.parts.push(Part {
            vertices: Vec::new(),
            color,
            texture,
            ..Default::default()
        });
        self.part_of[key] = index;
        Some(index)
    }

    fn emit_triangle(&mut self, key: usize, tri: [Vertex; 3]) {
        if self.full() {
            return;
        }
        if let Some(part) = self.part_for(key) {
            self.parts[part].vertices.extend_from_slice(&tri);
            self.emitted = self.emitted.saturating_add(3);
        }
    }
}

fn clamp_color(value: [f64; 3], fallback: [f32; 3]) -> [f32; 3] {
    let mut out = fallback;
    for i in 0..3 {
        let v = value[i];
        if v.is_finite() {
            out[i] = v.clamp(0.0, 1.0) as f32;
        }
    }
    out
}

fn material_value(m: &Material) -> Option<[f64; 3]> {
    [m.pbr_map("base_color"), m.fbx_map("diffuse_color")]
        .into_iter()
        .flatten()
        .find(|map| map.has_value)
        .map(|map| [map.value[0], map.value[1], map.value[2]])
}

fn material_texture(m: &Material) -> Option<usize> {
    [m.pbr_map("base_color"), m.fbx_map("diffuse_color")]
        .into_iter()
        .flatten()
        .find(|map| map.texture.is_some() && map.texture_enabled)
        .and_then(|map| map.texture)
}

fn material_style(
    scene: &Scene,
    index: usize,
    parent: &Path,
    images: &mut Vec<Image>,
    tex_cache: &mut [Option<Option<usize>>],
    embedded_bytes: &mut usize,
) -> ([f32; 3], Option<usize>) {
    let Some(m) = scene.materials().get(index) else {
        return ([0.8; 3], None);
    };
    let tex_index = material_texture(m);
    let value = material_value(m);
    let textured = tex_index.is_some();
    let fallback = if textured { [1.0; 3] } else { [0.8; 3] };
    let color = match value {
        Some(v) => clamp_color(v, fallback),
        None => fallback,
    };
    let texture = tex_index
        .and_then(|t| resolve_image(scene, t, parent, images, tex_cache, embedded_bytes, 0));
    (color, texture)
}

fn resolve_image(
    scene: &Scene,
    index: usize,
    parent: &Path,
    images: &mut Vec<Image>,
    cache: &mut [Option<Option<usize>>],
    embedded_bytes: &mut usize,
    depth: usize,
) -> Option<usize> {
    let slot = cache.get_mut(index)?;
    if let Some(done) = *slot {
        return done;
    }
    let result = if depth > 8 {
        None
    } else if let Some(tex) = scene.textures().get(index) {
        if tex.is_layered() {
            let children = tex
                .file_textures()
                .iter()
                .copied()
                .chain(tex.layers().iter().map(|l| l.texture));
            let mut found = None;
            for child in children {
                if let Some(i) = resolve_image(
                    scene,
                    child,
                    parent,
                    images,
                    cache,
                    embedded_bytes,
                    depth + 1,
                ) {
                    found = Some(i);
                    break;
                }
            }
            found
        } else if !tex.content().is_empty() {
            let content = tex.content();
            let total = embedded_bytes.checked_add(content.len());
            if content.len() > MAX_IMAGE
                || total.is_none()
                || total.unwrap_or(0) > MAX_EMBEDDED_TOTAL
            {
                None
            } else {
                *embedded_bytes += content.len();
                images.push(Image::Bytes(content.to_vec()));
                Some(images.len() - 1)
            }
        } else {
            let names = [
                tex.relative_filename(),
                tex.filename(),
                tex.absolute_filename(),
            ];
            let mut found = None;
            for i in 0..names.len() {
                let name = names[i];
                if name.is_empty() || names[..i].contains(&name) {
                    continue;
                }
                let Some(path) = model::resource(parent, name) else {
                    continue;
                };
                if path.is_file() {
                    images.push(Image::File(path));
                    found = Some(images.len() - 1);
                    break;
                }
            }
            found
        }
    } else {
        None
    };
    if let Some(slot) = cache.get_mut(index) {
        *slot = Some(result);
    }
    result
}

fn face_material(scene: &Scene, node: &Node, mesh: &Mesh, face: usize) -> Option<usize> {
    let slots = if mesh.materials().is_empty() {
        node.materials()
    } else {
        mesh.materials()
    };
    let fm = mesh.face_material();
    let slot = match fm.get(face) {
        Some(&s) => usize::try_from(s).ok()?,
        None if slots.len() == 1 => 0,
        None => return None,
    };
    let &material = slots.get(slot)?;
    (material < scene.materials().len()).then_some(material)
}

fn world_position(matrix: &Matrix, p: [f64; 3]) -> Option<[f32; 3]> {
    let q = matrix.transform_point(p);
    let out = [q[0] as f32, q[1] as f32, q[2] as f32];
    if out.iter().all(|v| v.is_finite()) {
        Some(out)
    } else {
        None
    }
}

fn corner_uv(uv: Option<&VertexAttribute<2>>, corner: usize) -> [f32; 2] {
    let Some([u, v]) = uv.and_then(|a| a.get(corner)) else {
        return [0.0, 0.0];
    };
    let u = if u.is_finite() { u as f32 } else { 0.0 };
    let v = if v.is_finite() { (1.0 - v) as f32 } else { 1.0 };
    [u, v]
}

fn make_vertex(
    matrix: &Matrix,
    positions: &VertexAttribute<3>,
    uv: Option<&VertexAttribute<2>>,
    corner: usize,
) -> Option<Vertex> {
    let p = positions.get(corner)?;
    let pos = world_position(matrix, p)?;
    Some(Vertex {
        pos,
        uv: corner_uv(uv, corner),
        hidden: 0,
    })
}

fn count_polygons(scene: &Scene) -> (usize, usize, usize) {
    let mut faces = 0usize;
    let mut triangles = 0usize;
    let mut quads = 0usize;
    for node in scene.nodes() {
        let Some(mesh_index) = node.mesh() else {
            continue;
        };
        let Some(mesh) = scene.meshes().get(mesh_index) else {
            continue;
        };
        for face in mesh.faces() {
            faces = faces.saturating_add(1);
            match face.count {
                3 => triangles = triangles.saturating_add(1),
                4 => quads = quads.saturating_add(1),
                _ => {}
            }
        }
    }
    (faces, triangles, quads)
}

fn emit_node(builder: &mut Builder<'_>, node: &Node, mesh: &Mesh) {
    let matrix = node.geometry_to_world();
    let positions = mesh.positions();
    let uv = mesh.uv_sets().first().map(|set| set.uv());
    let triangles = mesh.triangles();
    let max_triangles = triangles.len() / 3;
    let default_key = builder.scene.materials().len();
    let mut tri_cursor = 0usize;

    for (face_index, face) in mesh.faces().iter().enumerate() {
        if face_index % 4096 == 0 && model::checkpoint().is_err() {
            return;
        }
        let tri_count = (face.count as usize).saturating_sub(2);
        let key = face_material(builder.scene, node, mesh, face_index).unwrap_or(default_key);
        for _ in 0..tri_count {
            if tri_cursor >= max_triangles {
                return;
            }
            let base = tri_cursor * 3;
            tri_cursor += 1;
            if builder.full() {
                return;
            }
            let mut tri = [Vertex::default(); 3];
            let mut valid = true;
            for k in 0..3 {
                let corner = triangles[base + k] as usize;
                match make_vertex(matrix, positions, uv, corner) {
                    Some(v) => tri[k] = v,
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                let corners = std::array::from_fn(|k| triangles[base + k] as usize);
                builder.emit_triangle(
                    key,
                    model::polygon_triangle(tri, corners, face.count as usize),
                );
            }
        }
    }
}

fn collect_meta(scene: &Scene, parent: &Path) -> ModelMeta {
    let mut meta = ModelMeta::default();
    for material in scene.materials() {
        model::push_unique(&mut meta.material_names, material.name());
    }
    for (index, tex) in scene.textures().iter().enumerate() {
        let candidates = [
            tex.relative_filename(),
            tex.filename(),
            tex.absolute_filename(),
        ];
        let name = candidates
            .iter()
            .map(|name| name.trim())
            .find(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("texture_{}", index + 1));
        if !tex.content().is_empty() {
            model::record_texture(&mut meta, &name, "embedded", None);
            continue;
        }
        let mut resolved = None;
        for (i, candidate) in candidates.iter().enumerate() {
            let candidate = candidate.trim();
            if candidate.is_empty() || candidates[..i].iter().any(|seen| seen.trim() == candidate) {
                continue;
            }
            if let Some(path) = model::resource(parent, candidate).filter(|path| path.is_file()) {
                resolved = Some(path);
                break;
            }
        }
        match resolved {
            Some(path) => model::record_texture(
                &mut meta,
                &name,
                "file",
                Some(path.to_string_lossy().into_owned()),
            ),
            None => model::record_texture(&mut meta, &name, "missing", None),
        }
    }
    for stack in scene.animation_stacks() {
        model::push_unique(&mut meta.animations, &stack.name);
    }
    meta.bones = scene.bones().len();
    meta.skins = scene.skin_deformers().len();
    meta.skinned = scene
        .meshes()
        .iter()
        .any(|mesh| !mesh.skin_deformers().is_empty());
    for mesh in scene.meshes() {
        if model::is_lod_name(mesh.name()) {
            model::push_unique(&mut meta.lods, mesh.name());
        }
        meta.uv_sets = meta.uv_sets.max(mesh.uv_sets().len() as u32);
    }
    for node in scene.nodes() {
        if model::is_lod_name(node.name()) {
            model::push_unique(&mut meta.lods, node.name());
        }
    }
    meta.has_uvs = meta.uv_sets > 0;
    meta.nodes = scene.nodes().len();
    meta.meshes = scene.meshes().len();
    meta
}

pub fn load(data: &[u8], parent: &Path) -> Result<Model, String> {
    let scene = load_with_limits(data, &LoadOptions::default(), &limits())
        .or_else(|e| {
            if e.to_string().contains("UnsupportedString") {
                if let Some(clean) = crate::fbx_compat::retry_bytes(data) {
                    return load_with_limits(&clean, &LoadOptions::default(), &limits());
                }
            }
            Err(e)
        })
        .map_err(|e| e.to_string())?;
    model::checkpoint()?;
    let (faces, triangles, quads) = count_polygons(&scene);
    let meta = collect_meta(&scene, parent);
    let mut builder = Builder::new(&scene, parent);
    for node in scene.nodes() {
        let Some(mesh_index) = node.mesh() else {
            continue;
        };
        let Some(mesh) = scene.meshes().get(mesh_index) else {
            continue;
        };
        emit_node(&mut builder, node, mesh);
        model::checkpoint()?;
        if builder.full() {
            break;
        }
    }
    Ok(Model {
        parts: builder.parts,
        images: builder.images,
        faces,
        quads: Some(quads),
        triangles,
        meta,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "stonemesh_fbx_{}_{}_{}",
            tag,
            std::process::id(),
            n
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    const QUAD_FBX: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension: {
    FBXVersion: 7400
}
Objects: {
    Geometry: 1, "Geometry::Quad", "Mesh" {
        Vertices: *12 { a: 0,0,0, 2,0,0, 2,2,0, 0,2,0 }
        PolygonVertexIndex: *4 { a: 0,1,2,-4 }
        LayerElementUV: 0 {
            Name: "UV0"
            MappingInformationType: "ByPolygonVertex"
            ReferenceInformationType: "Direct"
            UV: *8 { a: 0,0, 1,0, 1,1, 0,1 }
        }
        LayerElementMaterial: 0 {
            Name: ""
            MappingInformationType: "ByPolygon"
            ReferenceInformationType: "IndexToDirect"
            Materials: *1 { a: 0 }
        }
        Layer: 0 {
            LayerElement: { Type: "LayerElementUV"
                TypedIndex: 0 }
            LayerElement: { Type: "LayerElementMaterial"
                TypedIndex: 0 }
        }
    }
    Model: 2, "Model::Quad", "Mesh" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "", "A", 10,0,0
        }
    }
    Material: 3, "Material::Mat", "" {
        ShadingModel: "Phong"
        Properties70: {
            P: "DiffuseColor", "Color", "", "A", 1,0.5,0.25
        }
    }
    Texture: 4, "Texture::Tex", "" {
        FileName: "tex.png"
        RelativeFileName: "tex.png"
    }
}
Connections: {
    C: "OO",1,2
    C: "OO",2,0
    C: "OO",3,2
    C: "OP",4,3,"DiffuseColor"
}
"#;

    const TRI_FBX: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension: {
    FBXVersion: 7400
}
Objects: {
    Geometry: 1, "Geometry::Tri", "Mesh" {
        Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }
        PolygonVertexIndex: *3 { a: 0,1,-3 }
    }
    Model: 2, "Model::Tri", "Mesh" {
    }
}
Connections: {
    C: "OO",1,2
    C: "OO",2,0
}
"#;

    #[test]
    fn quad_ascii_transform_counts_and_uv() {
        let dir = temp_dir("quad");
        let model = load(QUAD_FBX.as_bytes(), &dir).unwrap();
        assert_eq!(model.faces, 1);
        assert_eq!(model.quads, Some(1));
        assert_eq!(model.triangles, 0);
        assert_eq!(model.parts.len(), 1);
        let part = &model.parts[0];
        assert_eq!(part.vertices.len(), 6);
        assert_eq!(part.color, [1.0, 0.5, 0.25]);
        assert_eq!(part.vertices[0].pos, [0.1, 0.0, 0.0]);
        assert!(part.vertices.iter().all(|v| v.hidden.count_ones() == 1));
        assert_eq!(part.vertices[0].uv, [0.0, 1.0]);
        assert_eq!(part.vertices[1].pos, [0.12, 0.0, 0.0]);
        assert_eq!(part.vertices[2].pos, [0.12, 0.02, 0.0]);
        assert_eq!(part.vertices[2].uv, [1.0, 0.0]);
        assert!(model.images.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_and_embedded_textures_do_not_duplicate() {
        let dir = temp_dir("tex");
        fs::write(dir.join("tex.png"), b"png").unwrap();
        let model = load(QUAD_FBX.as_bytes(), &dir).unwrap();
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].texture, Some(0));
        assert_eq!(model.parts[0].color, [1.0, 0.5, 0.25]);
        match &model.images[0] {
            Image::File(p) => assert_eq!(p, &dir.join("tex.png")),
            other => panic!("unexpected image {other:?}"),
        }
        assert!(model
            .meta
            .material_names
            .iter()
            .any(|name| name.contains("Mat")));
        assert_eq!(model.meta.textures.len(), 1);
        assert_eq!(model.meta.textures[0].source, "file");
        assert!(model.meta.missing_textures.is_empty());
        assert!(model.meta.has_uvs);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_material_and_triangle_counts() {
        let model = load(TRI_FBX.as_bytes(), Path::new(".")).unwrap();
        assert_eq!(model.faces, 1);
        assert_eq!(model.quads, Some(0));
        assert_eq!(model.triangles, 1);
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].color, [0.8; 3]);
        assert_eq!(model.parts[0].texture, None);
        assert_eq!(model.parts[0].vertices.len(), 3);
        assert_eq!(model.parts[0].vertices[0].pos, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn missing_texture_keeps_geometry() {
        let dir = temp_dir("missing");
        let model = load(QUAD_FBX.as_bytes(), &dir).unwrap();
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].vertices.len(), 6);
        assert_eq!(model.parts[0].texture, None);
        assert_eq!(model.meta.missing_textures, ["tex.png"]);
        assert_eq!(model.meta.textures[0].source, "missing");
        fs::remove_dir_all(dir).unwrap();
    }

    const INSTANCED_FBX: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension: {
    FBXVersion: 7400
}
Objects: {
    Geometry: 1, "Geometry::Tri", "Mesh" {
        Vertices: *9 { a: 0,0,0, 1,0,0, 0,1,0 }
        PolygonVertexIndex: *3 { a: 0,1,-3 }
    }
    Model: 2, "Model::A", "Mesh" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "", "A", 100,0,0
        }
    }
    Model: 3, "Model::B", "Mesh" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "", "A", 0,0,100
        }
    }
}
Connections: {
    C: "OO",1,2
    C: "OO",2,0
    C: "OO",1,3
    C: "OO",3,0
}
"#;

    #[test]
    fn instances_have_distinct_world_transforms() {
        let model = load(INSTANCED_FBX.as_bytes(), Path::new(".")).unwrap();
        assert_eq!(model.faces, 2);
        assert_eq!(model.quads, Some(0));
        assert_eq!(model.triangles, 2);
        assert_eq!(model.parts.len(), 1);
        let v = &model.parts[0].vertices;
        assert_eq!(v.len(), 6);
        assert_eq!(v[0].pos, [1.0, 0.0, 0.0]);
        assert_eq!(v[3].pos, [0.0, 0.0, 1.0]);
    }

    const TWO_MATERIAL_FBX: &str = r#"; FBX 7.4.0 project file
FBXHeaderExtension: {
    FBXVersion: 7400
}
Objects: {
    Geometry: 1, "Geometry::Two", "Mesh" {
        Vertices: *12 { a: 0,0,0, 1,0,0, 0,1,0, 1,1,0 }
        PolygonVertexIndex: *6 { a: 0,1,-3, 0,2,-4 }
        LayerElementMaterial: 0 {
            Name: ""
            MappingInformationType: "ByPolygon"
            ReferenceInformationType: "IndexToDirect"
            Materials: *2 { a: 0,1 }
        }
        Layer: 0 {
            LayerElement: { Type: "LayerElementMaterial"
                TypedIndex: 0 }
        }
    }
    Model: 2, "Model::Two", "Mesh" {
    }
    Material: 3, "Material::Red", "" {
        ShadingModel: "Phong"
        Properties70: {
            P: "DiffuseColor", "Color", "", "A", 1,0,0
        }
    }
    Material: 4, "Material::Green", "" {
        ShadingModel: "Phong"
        Properties70: {
            P: "DiffuseColor", "Color", "", "A", 0,1,0
        }
    }
}
Connections: {
    C: "OO",1,2
    C: "OO",2,0
    C: "OO",3,2
    C: "OO",4,2
}
"#;

    #[test]
    fn per_face_materials_split_parts() {
        let model = load(TWO_MATERIAL_FBX.as_bytes(), Path::new(".")).unwrap();
        assert_eq!(model.faces, 2);
        assert_eq!(model.triangles, 2);
        assert_eq!(model.parts.len(), 2);
        assert_eq!(model.parts[0].color, [1.0, 0.0, 0.0]);
        assert_eq!(model.parts[1].color, [0.0, 1.0, 0.0]);
        assert_eq!(model.parts[0].vertices.len(), 3);
        assert_eq!(model.parts[1].vertices.len(), 3);
    }

    #[test]
    fn malformed_input_is_error() {
        assert!(load(b"not an fbx", Path::new(".")).is_err());
        assert!(load(b"Kaydara FBX Binary  \x00\x1a\x00truncated", Path::new(".")).is_err());
    }
}
