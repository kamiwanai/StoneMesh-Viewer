// External reference checks for OBJ/MTL, glTF/GLB, and FBX model files.
use crate::{json::Json, model};
use std::path::{Path, PathBuf};

const MAX_INPUT: u64 = 256 << 20;

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .len();
    if len > MAX_INPUT {
        return Err(format!("file is too large: {}", path.display()));
    }
    std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn resolve_reference(parent: &Path, name: &str) -> (&'static str, Option<PathBuf>) {
    match model::resource(parent, name) {
        None => ("invalid", None),
        Some(path) if path.is_file() => ("ok", Some(path)),
        Some(_) => ("missing", None),
    }
}

fn reference(
    kind: &str,
    name: &str,
    referenced_by: &str,
    status: &str,
    resolved: Option<&Path>,
) -> Json {
    Json::Obj(vec![
        ("kind".into(), Json::Str(kind.into())),
        ("name".into(), Json::Str(name.into())),
        ("referenced_by".into(), Json::Str(referenced_by.into())),
        ("status".into(), Json::Str(status.into())),
        (
            "resolved".into(),
            resolved
                .map(|path| Json::Str(path.to_string_lossy().into_owned()))
                .unwrap_or(Json::Null),
        ),
    ])
}

pub fn check(path: &Path) -> Result<Json, String> {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut references = match ext.as_str() {
        "obj" => check_obj(path, parent)?,
        "gltf" | "glb" => check_gltf(path, parent)?,
        "fbx" => check_fbx(path, parent)?,
        _ => return Err(format!("unsupported file type: {}", path.display())),
    };
    let mut missing = 0i64;
    let mut invalid = 0i64;
    for item in &references {
        match item.get("status").and_then(Json::as_str) {
            Some("missing") => missing += 1,
            Some("invalid") => invalid += 1,
            _ => {}
        }
    }
    let ok = missing == 0 && invalid == 0;
    let compact = std::mem::take(&mut references);
    Ok(Json::Obj(vec![
        (
            "file".into(),
            Json::Str(path.to_string_lossy().into_owned()),
        ),
        ("format".into(), Json::Str(ext)),
        ("ok".into(), Json::Bool(ok)),
        ("missing".into(), Json::Num(missing as f64)),
        ("invalid".into(), Json::Num(invalid as f64)),
        ("reference_count".into(), Json::Num(compact.len() as f64)),
        ("references".into(), Json::Arr(compact)),
    ]))
}

fn command(line: &str) -> Option<(&str, &str)> {
    let line = line.split('#').next()?.trim();
    if line.is_empty() {
        return None;
    }
    next_token(line).map(|(cmd, rest)| (cmd, rest.trim()))
}

fn next_token(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    match text.find(char::is_whitespace) {
        Some(index) => Some((&text[..index], &text[index..])),
        None => Some((text, "")),
    }
}

fn unquote(text: &str) -> &str {
    text.strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(text)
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

fn check_obj(path: &Path, parent: &Path) -> Result<Vec<Json>, String> {
    let data = read_limited(path)?;
    let text = String::from_utf8_lossy(&data);
    let by = file_name(path);
    let mut references = Vec::new();
    let mut logical = String::new();
    let mut mtllibs = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim_end();
        if let Some(continued) = trimmed.strip_suffix('\\') {
            logical.push_str(continued);
            continue;
        }
        logical.push_str(raw);
        if let Some((cmd, rest)) = command(&logical) {
            if cmd == "mtllib" {
                mtllibs.push(unquote(rest.trim()).to_owned());
            }
        }
        logical.clear();
    }
    if let Some((cmd, rest)) = command(&logical) {
        if cmd == "mtllib" {
            mtllibs.push(unquote(rest.trim()).to_owned());
        }
    }
    for raw_name in mtllibs {
        if raw_name.trim().is_empty() {
            continue;
        }
        let mut candidates = vec![raw_name.as_str()];
        let tokens: Vec<&str> = raw_name.split_whitespace().take(64).collect();
        if tokens.len() > 1 {
            candidates.extend(tokens.iter().copied());
        }
        let mut chosen: Option<(String, &'static str, Option<PathBuf>)> = None;
        for candidate in candidates {
            let (status, resolved) = resolve_reference(parent, candidate);
            if status == "ok" {
                chosen = Some((candidate.to_owned(), status, resolved));
                break;
            }
            if chosen.is_none() {
                chosen = Some((candidate.to_owned(), status, resolved));
            }
        }
        let Some((chosen_name, status, resolved)) = chosen else {
            continue;
        };
        references.push(reference(
            "mtllib",
            &chosen_name,
            &by,
            status,
            resolved.as_deref(),
        ));
        let Some(mtl_path) = resolved else {
            continue;
        };
        let Ok(mtl_data) = read_limited(&mtl_path) else {
            continue;
        };
        let mtl_text = String::from_utf8_lossy(&mtl_data);
        let mtl_by = file_name(&mtl_path);
        let mtl_parent = mtl_path.parent().unwrap_or(parent);
        for line in mtl_text.lines() {
            let Some((cmd, rest)) = command(line) else {
                continue;
            };
            if cmd != "map_Kd" {
                continue;
            }
            let Some(name) = parse_map(rest) else {
                continue;
            };
            let (status, resolved) = resolve_reference(mtl_parent, &name);
            references.push(reference(
                "texture",
                &name,
                &mtl_by,
                status,
                resolved.as_deref(),
            ));
        }
    }
    Ok(references)
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let input = text.as_bytes();
    let mut index = 0;
    while index < input.len() {
        if input[index] == b'%' {
            let high = input.get(index + 1).copied().and_then(hex_digit)?;
            let low = input.get(index + 2).copied().and_then(hex_digit)?;
            bytes.push(high * 16 + low);
            index += 3;
        } else {
            bytes.push(input[index]);
            index += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_data_uri(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
}

fn check_external(
    name: &str,
    kind: &str,
    by: &str,
    parent: &Path,
    references: &mut Vec<Json>,
) -> Option<PathBuf> {
    let Some(decoded) = percent_decode(name) else {
        references.push(reference(kind, name, by, "invalid", None));
        return None;
    };
    let (status, resolved) = resolve_reference(parent, &decoded);
    references.push(reference(kind, name, by, status, resolved.as_deref()));
    resolved.filter(|_| status == "ok")
}

fn check_gltf(path: &Path, parent: &Path) -> Result<Vec<Json>, String> {
    let data = read_limited(path)?;
    let json_text = if data.starts_with(b"glTF") {
        if data.len() < 20 || &data[16..20] != b"JSON" {
            return Err("corrupt GLB: missing JSON chunk".into());
        }
        let length = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;
        let end = 20usize
            .checked_add(length)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "corrupt GLB: JSON chunk is out of range".to_string())?;
        String::from_utf8_lossy(&data[20..end]).into_owned()
    } else {
        String::from_utf8(data).map_err(|_| "glTF JSON is not UTF-8".to_string())?
    };
    let root = crate::json::parse(&json_text)?;
    let by = file_name(path);
    let mut references = Vec::new();
    if let Some(Json::Arr(buffers)) = root.get("buffers") {
        for buffer in buffers {
            let Some(uri) = buffer.get("uri").and_then(Json::as_str) else {
                continue;
            };
            if is_data_uri(uri) {
                continue;
            }
            let resolved = check_external(uri, "buffer", &by, parent, &mut references);
            if let (Some(resolved), Some(expected)) = (
                resolved,
                buffer.get("byteLength").and_then(Json::as_i64),
            ) {
                let actual = std::fs::metadata(&resolved).map(|meta| meta.len()).unwrap_or(0);
                if expected >= 0 && actual < expected as u64 {
                    if let Some(Json::Obj(fields)) = references.last_mut() {
                        for (key, value) in fields.iter_mut() {
                            if key == "status" {
                                *value = Json::Str("invalid".into());
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(Json::Arr(images)) = root.get("images") {
        for image in images {
            let Some(uri) = image.get("uri").and_then(Json::as_str) else {
                continue;
            };
            if is_data_uri(uri) {
                continue;
            }
            check_external(uri, "image", &by, parent, &mut references);
        }
    }
    Ok(references)
}

fn check_fbx(path: &Path, parent: &Path) -> Result<Vec<Json>, String> {
    let data = read_limited(path)?;
    let scene = fbx_rs::load(&data, &fbx_rs::LoadOptions::default())
        .map_err(|error| error.to_string())?;
    let by = file_name(path);
    let mut references = Vec::new();
    for texture in scene.textures() {
        if !texture.content().is_empty() {
            continue;
        }
        let candidates = [
            texture.relative_filename(),
            texture.filename(),
            texture.absolute_filename(),
        ];
        let name = candidates
            .iter()
            .map(|name| name.trim())
            .find(|name| !name.is_empty())
            .unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let mut resolved: Option<PathBuf> = None;
        let mut missing = false;
        let mut invalid = false;
        for (index, candidate) in candidates.iter().enumerate() {
            let candidate = candidate.trim();
            if candidate.is_empty()
                || candidates[..index]
                    .iter()
                    .any(|seen| seen.trim() == candidate)
            {
                continue;
            }
            match model::resource(parent, candidate) {
                Some(found) if found.is_file() => {
                    resolved = Some(found);
                    break;
                }
                Some(_) => missing = true,
                None => invalid = true,
            }
        }
        let status = if resolved.is_some() {
            "ok"
        } else if missing {
            "missing"
        } else if invalid {
            "invalid"
        } else {
            "invalid"
        };
        references.push(reference(
            "texture",
            name,
            &by,
            status,
            resolved.as_deref(),
        ));
    }
    Ok(references)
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
                "stonemesh_refs_{}_{}_{}",
                std::process::id(),
                tag,
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn write(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&path, data).unwrap();
            path
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn refs(value: &Json) -> &[Json] {
        match value.get("references") {
            Some(Json::Arr(items)) => items,
            _ => panic!("missing references array"),
        }
    }
    fn status(item: &Json) -> &str {
        item.get("status").and_then(Json::as_str).unwrap()
    }

    #[test]
    fn obj_reports_mtl_and_texture_status() {
        let dir = TempDir::new("obj");
        dir.write("tex.png", b"png");
        dir.write(
            "m.mtl",
            b"newmtl wood\nmap_Kd tex.png\nnewmtl gone\nmap_Kd absent.png\nmap_Kd C:\\remote\\x.png\n",
        );
        let model = dir.write("model.obj", b"mtllib m.mtl\nf 1 2 3\n");
        let value = check(&model).unwrap();
        assert_eq!(value.get("format").and_then(Json::as_str), Some("obj"));
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
        assert_eq!(value.get("missing").and_then(Json::as_i64), Some(1));
        assert_eq!(value.get("invalid").and_then(Json::as_i64), Some(1));
        let items = refs(&value);
        assert_eq!(items.len(), 4);
        assert_eq!(status(&items[0]), "ok");
        assert_eq!(status(&items[1]), "ok");
        assert_eq!(status(&items[2]), "missing");
        assert_eq!(status(&items[3]), "invalid");
        assert_eq!(items[2].get("name").and_then(Json::as_str), Some("absent.png"));
    }

    #[test]
    fn obj_missing_mtllib_is_reported() {
        let dir = TempDir::new("mtl");
        let model = dir.write("model.obj", b"mtllib nope.mtl\nf 1 2 3\n");
        let value = check(&model).unwrap();
        assert_eq!(value.get("missing").and_then(Json::as_i64), Some(1));
        assert_eq!(status(&refs(&value)[0]), "missing");
    }

    #[test]
    fn gltf_checks_buffers_and_images() {
        let dir = TempDir::new("gltf");
        dir.write("data.bin", &[0u8; 16]);
        let path = dir.write(
            "model.gltf",
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data.bin","byteLength":16},{"uri":"data:application/octet-stream;base64,AAAA","byteLength":3}],"images":[{"uri":"absent.png"},{"uri":"data:image/png;base64,AAAA"},{"bufferView":0,"mimeType":"image/png"}]}"#,
        );
        let value = check(&path).unwrap();
        let items = refs(&value);
        assert_eq!(items.len(), 2);
        assert_eq!(status(&items[0]), "ok");
        assert_eq!(status(&items[1]), "missing");
        assert_eq!(value.get("missing").and_then(Json::as_i64), Some(1));
        assert_eq!(value.get("ok").and_then(Json::as_bool), Some(false));
    }

    #[test]
    fn gltf_short_buffer_is_invalid() {
        let dir = TempDir::new("short");
        dir.write("data.bin", &[0u8; 4]);
        let path = dir.write(
            "model.gltf",
            br#"{"asset":{"version":"2.0"},"buffers":[{"uri":"data.bin","byteLength":16}]}"#,
        );
        let value = check(&path).unwrap();
        assert_eq!(status(&refs(&value)[0]), "invalid");
        assert_eq!(value.get("invalid").and_then(Json::as_i64), Some(1));
    }

    #[test]
    fn fbx_external_texture_is_checked() {
        let dir = TempDir::new("fbx");
        let path = dir.write(
            "model.fbx",
            br#"; FBX 7.4.0 project file
FBXHeaderExtension: {
    FBXVersion: 7400
}
Objects: {
    Texture: 4, "Texture::Tex", "" {
        FileName: "absent.png"
        RelativeFileName: "absent.png"
    }
}
"#,
        );
        let value = check(&path).unwrap();
        let items = refs(&value);
        assert_eq!(items.len(), 1);
        assert_eq!(status(&items[0]), "missing");
        assert_eq!(value.get("missing").and_then(Json::as_i64), Some(1));
    }
}
