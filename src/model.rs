use std::{
    io::Read,
    path::{Path, PathBuf},
};
pub const MAX_VERTICES: usize = 12_000_000;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
}
#[derive(Debug, Default)]
pub struct Part {
    pub vertices: Vec<Vertex>,
    pub color: [f32; 3],
    pub texture: Option<usize>,
}
#[derive(Debug)]
pub enum Image {
    File(PathBuf),
    Bytes(Vec<u8>),
}
#[derive(Debug, Default)]
pub struct Model {
    pub parts: Vec<Part>,
    pub images: Vec<Image>,
    pub faces: usize,
    pub quads: Option<usize>,
    pub triangles: usize,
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
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if f.metadata().map_err(|e| e.to_string())?.len() > limit as u64 {
        return Err("Слишком большой файл".into());
    }
    let mut v = Vec::new();
    (&mut f)
        .take(limit as u64 + 1)
        .read_to_end(&mut v)
        .map_err(|e| e.to_string())?;
    if v.len() > limit {
        return Err("Слишком большой файл".into());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_nonlocal_and_special_resources() {
        let base = Path::new(r"E:\projects\QuickMesh");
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
}
