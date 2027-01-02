use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Sort {
    #[default]
    Name,
    Type,
    Size,
    Date,
}
impl Sort {
    pub fn next(self) -> Self {
        match self {
            Self::Name => Self::Type,
            Self::Type => Self::Size,
            Self::Size => Self::Date,
            Self::Date => Self::Name,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edit {
    Address,
    Search,
    NewFolder,
}
#[derive(Default)]
pub struct Browser {
    pub meta: Vec<(u64, Option<SystemTime>)>,
    pub entries: Vec<usize>,
    pub search: String,
    pub format: usize,
    pub sort: Sort,
    pub descending: bool,
    pub list: bool,
    pub sidebar_scroll: usize,
    pub back: Vec<PathBuf>,
    pub forward: Vec<PathBuf>,
    pub history_move: bool,
    pub places: Vec<(PathBuf, String, usize)>,
}
pub const FORMATS: [&str; 5] = ["", "glb", "gltf", "fbx", "obj"];

fn label(p: &Path) -> String {
    p.file_name()
        .unwrap_or(p.as_os_str())
        .to_string_lossy()
        .into_owned()
}
fn ext(p: &Path) -> String {
    p.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}
impl Browser {
    pub fn refresh_meta(&mut self, files: &[PathBuf]) {
        self.meta = files
            .iter()
            .map(|p| std::fs::metadata(p).map_or((0, None), |m| (m.len(), m.modified().ok())))
            .collect();
    }
    pub fn rebuild(&mut self, files: &[PathBuf]) {
        let q = self.search.trim().to_lowercase();
        let kind = FORMATS[self.format];
        let mut entries: Vec<_> = (0..files.len())
            .filter(|&i| {
                (kind.is_empty() || ext(&files[i]) == kind)
                    && label(&files[i]).to_lowercase().contains(&q)
            })
            .collect();
        // Keep library identities; sorting is only presentation, so live loads retain the right paths.
        match self.sort {
            Sort::Name => entries.sort_by(|&a, &b| {
                crate::library::natural(
                    &label(&files[a]).to_lowercase(),
                    &label(&files[b]).to_lowercase(),
                )
            }),
            Sort::Type => entries.sort_by_cached_key(|&i| ext(&files[i])),
            Sort::Size => entries.sort_by_cached_key(|&i| self.meta.get(i).map_or(0, |m| m.0)),
            Sort::Date => entries.sort_by_cached_key(|&i| {
                self.meta
                    .get(i)
                    .and_then(|m| m.1)
                    .unwrap_or(SystemTime::UNIX_EPOCH)
            }),
        }
        if self.descending {
            entries.reverse();
        }
        self.entries = entries;
    }
    pub fn record_folder(&mut self, old: &Path, new: &Path) {
        if old != new && !old.as_os_str().is_empty() && !self.history_move {
            if self.back.last().is_none_or(|p| p != old) {
                self.back.push(old.to_owned());
                if self.back.len() > 64 {
                    self.back.remove(0);
                }
            }
            self.forward.clear();
        }
        self.history_move = false;
    }
    pub fn refresh_places(&mut self, dir: &Path, dirs: &[PathBuf]) {
        use windows::Win32::Storage::FileSystem::GetLogicalDrives;
        self.places.clear();
        use windows::Win32::{
            System::Com::CoTaskMemFree,
            UI::Shell::{
                FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Profile,
                SHGetKnownFolderPath, KF_FLAG_DEFAULT,
            },
        };
        for id in [
            FOLDERID_Profile,
            FOLDERID_Desktop,
            FOLDERID_Downloads,
            FOLDERID_Documents,
        ] {
            if let Ok(raw) = unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None) } {
                let value = unsafe { raw.to_string() };
                unsafe {
                    CoTaskMemFree(Some(raw.0.cast()));
                }
                if let Ok(value) = value {
                    let p = PathBuf::from(value);
                    if !self.places.iter().any(|(old, _, _)| old == &p) {
                        self.places.push((p.clone(), label(&p), 0));
                    }
                }
            }
        }
        let drives = unsafe { GetLogicalDrives() };
        for i in 0..26 {
            if drives & (1 << i) != 0 {
                let p = PathBuf::from(format!("{}:\\", (b'A' + i as u8) as char));
                self.places.push((p.clone(), p.display().to_string(), 0));
            }
        }
        // Only current path ancestors and its already-enumerated children, never a recursive disk walk.
        let mut ancestors: Vec<_> = dir
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        ancestors.reverse();
        for (i, p) in ancestors.into_iter().enumerate() {
            self.places.push((p.to_owned(), label(p), i.min(3)));
        }
        let depth = dir.ancestors().count().min(4);
        self.places
            .extend(dirs.iter().map(|p| (p.clone(), label(p), depth)));
        self.sidebar_scroll = self
            .places
            .iter()
            .position(|(p, _, d)| p == dir && *d > 0)
            .unwrap_or(0)
            .saturating_sub(3);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filter_sort_keep_library_identity() {
        let files = ["a.glb", "b.obj", "c.GLB", "d.fbx"].map(PathBuf::from);
        let mut b = Browser::default();
        b.format = 1;
        b.rebuild(&files);
        assert_eq!(b.entries, [0, 2]);
        b.descending = true;
        b.rebuild(&files);
        assert_eq!(b.entries, [2, 0]);
        b.search = "C".into();
        b.rebuild(&files);
        assert_eq!(b.entries, [2]);
        b.search = "none".into();
        b.rebuild(&files);
        assert!(b.entries.is_empty());
    }
    #[test]
    fn history_is_bounded_and_no_duplicate_on_traversal() {
        let mut b = Browser::default();
        b.record_folder(Path::new("a"), Path::new("b"));
        assert_eq!(b.back, [PathBuf::from("a")]);
        b.history_move = true;
        b.record_folder(Path::new("b"), Path::new("a"));
        assert_eq!(b.back.len(), 1);
    }
}

// Physical client coordinates from one compact 96-DPI design; every painting/hit-test
// dimension comes from this layout. Screen resolution changes density, DPI changes scale.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
    pub list: bool,
}
impl Layout {
    pub fn new(w: i32, h: i32, dpi: u32, list: bool) -> Self {
        Self {
            w: w.max(1),
            h: h.max(1),
            dpi: if dpi == 0 { 96 } else { dpi.clamp(72, 480) },
            list,
        }
    }
    pub fn px(self, n: i32) -> i32 {
        ((n as i64 * self.dpi as i64 + 48) / 96) as i32
    }
    pub fn left(self) -> i32 {
        (self.w * 17 / 100)
            .clamp(self.px(164).min(self.w / 3), self.px(286).min(self.w / 2))
            .max(1)
    }
    pub fn top(self) -> i32 {
        self.px(84)
    }
    pub fn status(self) -> i32 {
        self.px(23)
    }
    pub fn tile(self) -> i32 {
        self.px(128).min((self.w - self.left()).max(1))
    }
    pub fn row(self) -> i32 {
        if self.list {
            self.px(25)
        } else {
            self.px(136)
        }
    }
    pub fn sidebar_row(self) -> i32 {
        self.px(19)
    }
    pub fn preview_top(self) -> i32 {
        (self.h - self.status() - (self.h / 4).clamp(self.px(126), self.px(294))).max(self.top())
    }
    pub fn sidebar_rows(self) -> usize {
        ((self.preview_top() - self.top()) / self.sidebar_row()).max(0) as usize
    }
    pub fn dimensions(self) -> (usize, usize) {
        let cols = if self.list {
            1
        } else {
            ((self.w - self.left()) / self.tile()).clamp(1, 256) as usize
        };
        let rows = ((self.h - self.top() - self.status()) / self.row()).max(1) as usize;
        (cols, rows.min(256 / cols))
    }
    pub fn cell(self, x: i32, y: i32) -> Option<usize> {
        if x < self.left() || x >= self.w || y < self.top() || y >= self.h - self.status() {
            return None;
        }
        let (cols, rows) = self.dimensions();
        let col = if self.list {
            0
        } else {
            ((x - self.left()) / self.tile()) as usize
        };
        let row = ((y - self.top()) / self.row()) as usize;
        (col < cols && row < rows).then_some(row * cols + col)
    }
    fn rect(self, x: i32, y: i32, w: i32, h: i32) -> windows::Win32::Foundation::RECT {
        windows::Win32::Foundation::RECT {
            left: x,
            top: y,
            right: x + w.max(0),
            bottom: y + h.max(0),
        }
    }
    pub fn close(self) -> windows::Win32::Foundation::RECT {
        self.rect(
            (self.w - self.px(38)).max(0),
            0,
            self.px(38).min(self.w),
            self.px(30),
        )
    }
    pub fn gear(self) -> windows::Win32::Foundation::RECT {
        let right = self.close().left;
        let left = (right - self.px(34)).max(0);
        self.rect(left, 0, right - left, self.px(30))
    }
    pub fn button(self, i: i32) -> windows::Win32::Foundation::RECT {
        let margin = self.px(6);
        let width = ((self.gear().left - margin * 2) / 7).clamp(1, self.px(68));
        self.rect(
            margin + i * width,
            self.px(3),
            (width - self.px(3)).max(1),
            self.px(24),
        )
    }
    pub fn address(self) -> windows::Win32::Foundation::RECT {
        self.rect(
            self.px(6),
            self.px(32),
            (self.w * 2 / 3 - self.px(10)).max(1),
            self.px(24),
        )
    }
    pub fn search(self) -> windows::Win32::Foundation::RECT {
        let x = self.w * 2 / 3 + self.px(3);
        self.rect(
            x,
            self.px(32),
            (self.w - x - self.px(6)).max(1),
            self.px(24),
        )
    }
    pub fn filter(self, i: i32) -> windows::Win32::Foundation::RECT {
        let margin = self.px(6);
        let width = ((self.w - margin * 2) / 4).clamp(1, self.px(138));
        self.rect(
            margin + i * width,
            self.px(60),
            (width - self.px(3)).max(1),
            self.px(21),
        )
    }
}
#[cfg(test)]
mod layout_tests {
    use super::*;
    #[test]
    fn screen_sizes_do_not_zoom_controls_at_same_dpi() {
        let small = Layout::new(960, 540, 96, false);
        let full = Layout::new(1920, 1080, 96, false);
        let large = Layout::new(2560, 1440, 96, false);
        assert_eq!(small.top(), large.top());
        assert_eq!(small.tile(), large.tile());
        assert!(
            small.dimensions().0 < full.dimensions().0
                && full.dimensions().0 < large.dimensions().0
        );
        assert!((164..=286).contains(&full.left()));
        assert!(small.preview_top() > small.top());
    }
    #[test]
    fn dpi_scaled_controls_and_cells_share_bounds() {
        for (w, h, dpi) in [
            (960, 540, 96),
            (1280, 1024, 96),
            (1920, 1080, 96),
            (2560, 1440, 96),
            (1440, 810, 144),
            (1920, 1080, 192),
        ] {
            for list in [false, true] {
                let l = Layout::new(w, h, dpi, list);
                let (cols, rows) = l.dimensions();
                assert!(l.button(6).right <= l.gear().left);
                assert!(l.gear().right <= l.close().left);
                assert!(l.close().bottom <= l.address().top);
                assert!(l.address().right < l.search().left);
                assert!(l.filter(3).right <= w);
                assert!(l.filter(3).bottom <= l.top());
                assert_eq!(l.cell(l.left(), l.top()), Some(0));
                assert_eq!(l.cell(l.left(), h - l.status()), None);
                assert!(cols * rows <= 256);
                assert!(l.cell(l.left() - 1, l.top()).is_none());
                if !list && l.left() + cols as i32 * l.tile() < w {
                    assert!(l.cell(l.left() + cols as i32 * l.tile(), l.top()).is_none());
                }
            }
        }
        let a = Layout::new(960, 540, 96, false);
        let b = Layout::new(1440, 810, 144, false);
        assert_eq!(b.top(), a.top() * 3 / 2);
        assert_eq!(a.dimensions(), b.dimensions());
    }
}
