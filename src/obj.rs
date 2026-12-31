use std::collections::HashMap;
use std::path::Path;

use crate::{i18n::tr, model::*};

const MTL_LIMIT: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Material {
    color: Option<[f32; 3]>,
    map: Option<std::path::PathBuf>,
}

struct Builder {
    positions: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    materials: HashMap<String, Material>,
    parts: Vec<Part>,
    part_names: Vec<Option<String>>,
    part_index: HashMap<Option<String>, usize>,
    current_material: Option<String>,
    faces: usize,
    quads: usize,
    triangles: usize,
    total_vertices: usize,
    meta: ModelMeta,
}

pub fn load(data: &[u8], parent: &std::path::Path) -> Result<Model, String> {
    let text = String::from_utf8_lossy(data);
    let mut builder = Builder::new();
    let mut logical = String::new();
    for (i, raw) in text.lines().enumerate() {
        if i % 2048 == 0 {
            checkpoint()?;
        }
        let trimmed = raw.trim_end();
        if let Some(continued) = trimmed.strip_suffix('\\') {
            logical.push_str(continued);
            continue;
        }
        logical.push_str(raw);
        builder.obj_line(&logical, parent);
        logical.clear();
    }
    if !logical.trim().is_empty() {
        builder.obj_line(&logical, parent);
    }
    if builder.faces == 0 {
        return Err(tr(
            "OBJ contains no valid faces",
            "OBJ не содержит корректных граней",
        )
        .into());
    }
    Ok(builder.finish())
}

impl Builder {
    fn new() -> Self {
        Self {
            positions: Vec::new(),
            uvs: Vec::new(),
            materials: HashMap::new(),
            parts: Vec::new(),
            part_names: Vec::new(),
            part_index: HashMap::new(),
            current_material: None,
            faces: 0,
            quads: 0,
            triangles: 0,
            total_vertices: 0,
            meta: ModelMeta::default(),
        }
    }

    fn obj_line(&mut self, line: &str, parent: &Path) {
        let Some((cmd, rest)) = command(line) else {
            return;
        };
        match cmd {
            "v" => self.parse_vertex(rest),
            "vt" => self.parse_uv(rest),
            "f" => self.parse_face(rest),
            "mtllib" => self.load_mtl(rest, parent),
            "usemtl" => {
                let name = unquote(rest.trim());
                if !name.is_empty() {
                    push_unique(&mut self.meta.material_names, name);
                }
                self.current_material = (!name.is_empty()).then(|| name.to_string());
            }
            _ => {}
        }
    }

    fn parse_vertex(&mut self, rest: &str) {
        let mut it = rest.split_whitespace();
        let (Some(x), Some(y), Some(z)) = (
            it.next().and_then(parse_f32),
            it.next().and_then(parse_f32),
            it.next().and_then(parse_f32),
        ) else {
            return;
        };
        self.positions.push([x, y, z]);
    }

    fn parse_uv(&mut self, rest: &str) {
        let mut it = rest.split_whitespace();
        let Some(u) = it.next().and_then(parse_f32) else {
            return;
        };
        let v = match it.next() {
            Some(token) => match parse_f32(token) {
                Some(v) => v,
                None => return,
            },
            None => 0.0,
        };
        self.uvs.push([u, 1.0 - v]);
        self.meta.has_uvs = true;
    }

    fn parse_face(&mut self, rest: &str) {
        let mut face = Vec::new();
        for token in rest.split_whitespace() {
            let Some(vertex) = self.face_vertex(token) else {
                return;
            };
            if face.len() >= 1_000_000 {
                return;
            }
            face.push(vertex);
        }
        let n = face.len();
        if n < 3 {
            return;
        }
        self.faces += 1;
        if n == 3 {
            self.triangles += 1;
        } else if n == 4 {
            self.quads += 1;
        }
        let mut part_index = None;
        for i in 1..n - 1 {
            if self.total_vertices + 3 > MAX_VERTICES {
                break;
            }
            let index = match part_index {
                Some(index) => index,
                None => {
                    let key = self.current_material.clone();
                    let index = if let Some(&index) = self.part_index.get(&key) {
                        index
                    } else {
                        let index = self.parts.len();
                        self.parts.push(Part {
                            vertices: Vec::new(),
                            color: [0.8; 3],
                            texture: None,
                            ..Default::default()
                        });
                        self.part_names.push(key.clone());
                        self.part_index.insert(key, index);
                        index
                    };
                    part_index = Some(index);
                    index
                }
            };
            let vertices = &mut self.parts[index].vertices;
            vertices.extend(crate::model::polygon_triangle(
                [face[0], face[i], face[i + 1]],
                [0, i, i + 1],
                face.len(),
            ));
            self.total_vertices += 3;
        }
    }

    fn face_vertex(&self, token: &str) -> Option<Vertex> {
        let mut parts = token.split('/');
        let vertex = parse_index(parts.next()?, self.positions.len())?;
        let mut uv = [0.0; 2];
        if let Some(token) = parts.next() {
            if !token.is_empty() {
                let index = parse_index(token, self.uvs.len())?;
                uv = self.uvs[index];
            }
        }
        if parts.next().is_some() && parts.next().is_some() {
            return None;
        }
        Some(Vertex {
            pos: self.positions[vertex],
            hidden: 0,
            uv,
        })
    }

    fn load_mtl(&mut self, rest: &str, parent: &Path) {
        let name = unquote(rest.trim());
        if name.is_empty() {
            return;
        }
        let mut candidates = vec![name];
        let tokens: Vec<&str> = name.split_whitespace().take(64).collect();
        if tokens.len() > 1 {
            candidates.extend(tokens.iter().copied());
        }
        for candidate in candidates {
            let Some(path) = resource(parent, candidate) else {
                continue;
            };
            if let Ok(bytes) = read(&path, MTL_LIMIT) {
                self.parse_mtl(
                    &String::from_utf8_lossy(&bytes),
                    path.parent().unwrap_or(parent),
                );
                if candidate == name {
                    return;
                }
            }
        }
    }

    fn parse_mtl(&mut self, data: &str, base: &Path) {
        let mut current: Option<String> = None;
        for raw in data.lines() {
            let Some((cmd, rest)) = command(raw) else {
                continue;
            };
            match cmd {
                "newmtl" => {
                    let name = rest.trim();
                    if name.is_empty() {
                        current = None;
                    } else {
                        push_unique(&mut self.meta.material_names, name);
                        self.materials.insert(name.to_string(), Material::default());
                        current = Some(name.to_string());
                    }
                }
                "Kd" => {
                    if let (Some(name), Some(color)) = (&current, parse_kd(rest)) {
                        if let Some(material) = self.materials.get_mut(name) {
                            material.color = Some(color);
                        }
                    }
                }
                "map_Kd" => {
                    if let (Some(name), Some(path)) = (&current, parse_map(rest)) {
                        let resolved = resource(base, &path);
                        match &resolved {
                            Some(file) if file.is_file() => record_texture(
                                &mut self.meta,
                                &path,
                                "file",
                                Some(file.to_string_lossy().into_owned()),
                            ),
                            _ => record_texture(&mut self.meta, &path, "missing", None),
                        }
                        if let Some(material) = self.materials.get_mut(name) {
                            material.map = resolved;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn finish(mut self) -> Model {
        let mut images: Vec<Image> = Vec::new();
        let mut image_index: HashMap<std::path::PathBuf, usize> = HashMap::new();
        let mut parts = Vec::with_capacity(self.parts.len());
        for (mut part, name) in self.parts.drain(..).zip(self.part_names.drain(..)) {
            let material = name.as_deref().and_then(|name| self.materials.get(name));
            let mut color = [0.8; 3];
            if let Some(material) = material {
                if let Some(path) = material.map.clone() {
                    if path.is_file() {
                        let index = *image_index.entry(path.clone()).or_insert_with(|| {
                            let index = images.len();
                            images.push(Image::File(path));
                            index
                        });
                        part.texture = Some(index);
                        color = material.color.unwrap_or([1.0; 3]);
                    }
                }
                if part.texture.is_none() {
                    if let Some(tint) = material.color {
                        color = tint;
                    }
                }
            }
            part.color = color;
            parts.push(part);
        }
        let mut meta = self.meta;
        meta.uv_sets = u32::from(meta.has_uvs);
        Model {
            parts,
            images,
            faces: self.faces,
            quads: Some(self.quads),
            triangles: self.triangles,
            meta,
        }
    }
}

fn command(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next()?.trim();
    if line.is_empty() {
        return None;
    }
    let (cmd, rest) = next_token(line)?;
    Some((cmd, rest.trim()))
}

fn next_token(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    match s.find(char::is_whitespace) {
        Some(index) => Some((&s[..index], &s[index..])),
        None => Some((s, "")),
    }
}

fn parse_f32(token: &str) -> Option<f32> {
    let value: f32 = token.parse().ok()?;
    value.is_finite().then_some(value)
}

fn parse_index(token: &str, count: usize) -> Option<usize> {
    if token.is_empty() {
        return None;
    }
    let index: i64 = token.parse().ok()?;
    if index > 0 {
        let index = usize::try_from(index - 1).ok()?;
        (index < count).then_some(index)
    } else if index < 0 {
        let index = (count as i64).checked_add(index)?;
        (index >= 0 && (index as usize) < count).then_some(index as usize)
    } else {
        None
    }
}

fn parse_kd(rest: &str) -> Option<[f32; 3]> {
    let mut it = rest.split_whitespace();
    let mut color = [0.0; 3];
    for value in &mut color {
        *value = parse_f32(it.next()?)?.clamp(0.0, 1.0);
    }
    Some(color)
}

fn parse_map(rest: &str) -> Option<String> {
    let mut rest = rest.trim();
    loop {
        let (token, after) = next_token(rest)?;
        match token {
            "-blendu" | "-blendv" | "-boost" | "-texres" | "-clamp" | "-bm" | "-imfchan"
            | "-type" | "-cc" => {
                let (_, next) = next_token(after)?;
                rest = next;
            }
            "-mm" => {
                let (_, next) = next_token(after)?;
                let (_, next) = next_token(next)?;
                rest = next;
            }
            "-o" | "-s" | "-t" => {
                let mut next = after;
                let mut count = 0;
                while count < 3 {
                    let Some((arg, after_arg)) = next_token(next) else {
                        break;
                    };
                    if arg.parse::<f32>().is_ok() {
                        next = after_arg;
                        count += 1;
                    } else {
                        break;
                    }
                }
                if count == 0 {
                    return None;
                }
                rest = next;
            }
            _ => break,
        }
    }
    let name = unquote(rest.trim());
    (!name.is_empty()).then(|| name.to_string())
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "stonemesh_obj_{}_{}_{}",
                std::process::id(),
                tag,
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, data: &[u8]) {
            std::fs::write(self.0.join(name), data).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn quad_negative_indices_and_uv_flip() {
        let data = b"# quad\r\n\
v 0 0 0\r\n\
v 1 0 0\r\n\
v 1 1 0\r\n\
v 0 1 0\r\n\
vt 0 0\r\n\
vt 1 0\r\n\
vt 1 1\r\n\
vt 0 1\r\n\
f -4/-4 -3/-3 -2/-2 -1/-1\r\n";
        let parent = TempDir::new("absent");
        let model = load(data, &parent.0).unwrap();
        assert_eq!(model.faces, 1);
        assert_eq!(model.quads, Some(1));
        assert_eq!(model.triangles, 0);
        assert_eq!(model.parts.len(), 1);
        assert!(model.images.is_empty());
        let part = &model.parts[0];
        assert_eq!(part.color, [0.8; 3]);
        assert_eq!(part.texture, None);
        assert_eq!(part.vertices.len(), 6);
        assert_eq!(part.vertices[0].pos, [0.0, 0.0, 0.0]);
        assert_eq!(part.vertices[1].pos, [1.0, 0.0, 0.0]);
        assert_eq!(part.vertices[2].pos, [1.0, 1.0, 0.0]);
        assert_eq!(part.vertices[3].pos, [0.0, 0.0, 0.0]);
        assert_eq!(part.vertices[4].pos, [1.0, 1.0, 0.0]);
        assert_eq!(part.vertices[5].pos, [0.0, 1.0, 0.0]);
        assert_eq!(part.vertices[0].hidden, 2);
        assert_eq!(part.vertices[3].hidden, 4);
        assert_eq!(part.vertices[0].uv, [0.0, 1.0]);
        assert_eq!(part.vertices[1].uv, [1.0, 1.0]);
        assert_eq!(part.vertices[2].uv, [1.0, 0.0]);
        assert_eq!(part.vertices[4].uv, [1.0, 0.0]);
        assert_eq!(part.vertices[5].uv, [0.0, 0.0]);
    }

    #[test]
    fn ngon_and_face_counts() {
        let data = b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv -1 0 0\n\
f 1 2 3\nf 1 2 3 4\nf 1 2 3 4 5\n";
        let parent = TempDir::new("ngon");
        let model = load(data, &parent.0).unwrap();
        assert_eq!(model.faces, 3);
        assert_eq!(model.quads, Some(1));
        assert_eq!(model.triangles, 1);
        assert_eq!(model.parts[0].vertices.len(), 3 + 6 + 9);
        assert!(model.parts[0].vertices.iter().all(|v| v.uv == [0.0, 0.0]));
    }

    #[test]
    fn materials_groups_textures_and_tints() {
        let dir = TempDir::new("materials");
        dir.write("my texture.png", b"png");
        dir.write("plain.png", b"png");
        dir.write(
            "mats file.mtl",
            b"# materials\n\
newmtl red\n\
Kd 0.5 0.25 0.125\n\
newmtl wood\n\
Kd 0.2 0.4 0.6\n\
map_Kd -o 0 0 -s 1 1 -clamp on my texture.png\n\
newmtl texonly\n\
map_Kd -blendu on \"plain.png\"\n\
newmtl gone\n\
Kd 0.1 0.2 0.3\n\
map_Kd missing.png\n\
",
        );
        let data = b"mtllib mats file.mtl\n\
v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\n\
g first\nusemtl red\nf 1 2 3\n\
g second\nusemtl red\nf 2 3 4\n\
usemtl wood\nf 1/1 2/1 3/1 4/1\n\
usemtl texonly\nf 1 2 3\n\
usemtl gone\nf 1 2 3\n\
usemtl unknown\nf 1 2 3\n\
usemtl\nf 1 2 3\n";
        let model = load(data, &dir.0).unwrap();
        assert_eq!(model.faces, 7);
        assert_eq!(model.quads, Some(1));
        assert_eq!(model.triangles, 6);
        assert_eq!(model.parts.len(), 6);
        assert_eq!(model.images.len(), 2);

        let red = &model.parts[0];
        assert_eq!(red.vertices.len(), 6);
        assert_eq!(red.texture, None);
        assert_eq!(red.color, [0.5, 0.25, 0.125]);

        let wood = &model.parts[1];
        assert_eq!(wood.texture, Some(0));
        assert_eq!(wood.color, [0.2, 0.4, 0.6]);

        let texonly = &model.parts[2];
        assert_eq!(texonly.texture, Some(1));
        assert_eq!(texonly.color, [1.0; 3]);

        let gone = &model.parts[3];
        assert_eq!(gone.texture, None);
        assert_eq!(gone.color, [0.1, 0.2, 0.3]);

        assert_eq!(model.parts[4].texture, None);
        assert_eq!(model.parts[4].color, [0.8; 3]);
        assert_eq!(model.parts[5].texture, None);
        assert_eq!(model.parts[5].color, [0.8; 3]);

        match &model.images[0] {
            Image::File(path) => {
                assert_eq!(path.file_name().unwrap(), "my texture.png");
                assert_eq!(path.parent().unwrap(), dir.0.as_path());
            }
            _ => panic!("expected file image"),
        }
        match &model.images[1] {
            Image::File(path) => assert_eq!(path.file_name().unwrap(), "plain.png"),
            _ => panic!("expected file image"),
        }
    }

    #[test]
    fn missing_mtllib_and_network_paths_do_not_block_geometry() {
        let dir = TempDir::new("network");
        dir.write(
            "m.mtl",
            b"newmtl bad\nKd 0.3 0.4 0.5\nmap_Kd C:\\textures\\a.png\n\
newmtl unc\nmap_Kd \\\\server\\share\\a.png\n\
newmtl url\nmap_Kd http://example.com/a.png\n",
        );
        let data = b"mtllib missing.mtl\nmtllib m.mtl\n\
v 0 0 0\nv 1 0 0\nv 0 1 0\n\
usemtl bad\nf 1 2 3\nusemtl unc\nf 1 2 3\nusemtl url\nf 1 2 3\n";
        let model = load(data, &dir.0).unwrap();
        assert_eq!(model.parts.len(), 3);
        assert!(model.images.is_empty());
        assert!(model.parts.iter().all(|part| part.texture.is_none()));
        assert_eq!(model.parts[0].color, [0.3, 0.4, 0.5]);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let dir = TempDir::new("malformed");
        let data = b"v 0 0 0\nv 1 0 0\nv 0 1 0\nv nan 0 0\nv 1 2\nvt 0 0\n\
f 1 2 99\nf 1 2\nf 1/x 2 3\nf 0 1 2\nf 1//7 2//7 3//7\n";
        let model = load(data, &dir.0).unwrap();
        assert_eq!(model.faces, 1);
        assert_eq!(model.triangles, 1);
        assert_eq!(model.quads, Some(0));
        assert_eq!(model.parts.len(), 1);
        assert_eq!(model.parts[0].vertices.len(), 3);
        assert!(model.parts[0].vertices.iter().all(|v| v.uv == [0.0, 0.0]));
    }

    #[test]
    fn garbage_or_empty_input_fails() {
        let dir = TempDir::new("garbage");
        assert!(load(b"", &dir.0).is_err());
        assert!(load(b"not an obj\nv 1 2\nf 1 2\n", &dir.0).is_err());
    }
    #[test]
    fn metadata_lists_materials_textures_missing_and_uv() {
        let dir = TempDir::new("metadata");
        dir.write("tex.png", b"png");
        dir.write(
            "m.mtl",
            b"newmtl wood\nmap_Kd tex.png\nnewmtl gone\nmap_Kd absent.png\n",
        );
        let data = b"mtllib m.mtl\n\
v 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\n\
usemtl wood\nf 1/1 2/1 3/1\n\
usemtl loose\nf 1 2 3\n";
        let model = load(data, &dir.0).unwrap();
        assert_eq!(model.meta.material_names, ["wood", "gone", "loose"]);
        assert!(model.meta.has_uvs);
        assert_eq!(model.meta.uv_sets, 1);
        let file = model
            .meta
            .textures
            .iter()
            .find(|tex| tex.name == "tex.png")
            .unwrap();
        assert_eq!(file.source, "file");
        assert_eq!(
            file.path.as_deref(),
            Some(dir.0.join("tex.png").to_string_lossy().as_ref())
        );
        assert_eq!(model.meta.missing_textures, ["absent.png"]);
        let missing = model
            .meta
            .textures
            .iter()
            .find(|tex| tex.name == "absent.png")
            .unwrap();
        assert_eq!(missing.source, "missing");
        assert!(missing.path.is_none());
    }

    #[test]
    fn map_relative_to_nested_mtl() {
        let temp = TempDir::new("nested");
        std::fs::create_dir(temp.0.join("sub")).unwrap();
        temp.write("sub/blue.png", b"png");
        temp.write("sub/test.mtl", b"newmtl blue\nmap_Kd blue.png");
        let m = load(
            b"mtllib sub/test.mtl\nusemtl blue\nv 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 3",
            &temp.0,
        )
        .unwrap();
        assert_eq!(m.parts[0].texture, Some(0));
    }
}
