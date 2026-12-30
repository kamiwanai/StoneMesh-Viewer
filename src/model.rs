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
