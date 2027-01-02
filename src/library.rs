use crate::{
    graphics::{self, Scene},
    i18n::tr,
    model,
};
use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc, Arc,
    },
    time::Instant,
};
use windows::Win32::{
    Foundation::*, Graphics::Direct3D11::ID3D11Device, System::Com::*, UI::WindowsAndMessaging::*,
};
pub const DONE: u32 = WM_APP + 10;
const BUDGET: usize = 512 << 20;
// One active selection, a spare for a jump during parsing, and two neighbors.
const FOREGROUND: usize = 2;
const WORKERS: usize = FOREGROUND + 2;
pub type Loaded = Result<Scene, String>;
struct Cached {
    loaded: Loaded,
    bytes: usize,
}
impl Cached {
    fn new(loaded: Loaded) -> Self {
        let bytes = loaded.as_ref().map_or(0, |scene| scene.bytes);
        Self { loaded, bytes }
    }
}
pub(crate) fn natural(mut a: &str, mut b: &str) -> Ordering {
    while !a.is_empty() && !b.is_empty() {
        if a.as_bytes()[0].is_ascii_digit() && b.as_bytes()[0].is_ascii_digit() {
            let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let (na, nb) = (digits(a), digits(b));
            let (x, y) = (
                a[..na].trim_start_matches('0'),
                b[..nb].trim_start_matches('0'),
            );
            let order = x
                .len()
                .cmp(&y.len())
                .then_with(|| x.cmp(y))
                .then(na.cmp(&nb));
            if order != Ordering::Equal {
                return order;
            }
            a = &a[na..];
            b = &b[nb..];
        } else {
            let x = a.chars().next().unwrap();
            let y = b.chars().next().unwrap();
            if x != y {
                return x.cmp(&y);
            }
            a = &a[x.len_utf8()..];
            b = &b[y.len_utf8()..];
        }
    }
    a.len().cmp(&b.len())
}
fn extension_key(path: &Path) -> Option<String> {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
}
pub fn list(dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    for ent in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = ent.path();
        let name = ent.file_name().to_string_lossy().to_lowercase();
        let Ok(t) = ent.file_type() else { continue };
        if t.is_dir() {
            dirs.push((name, path))
        } else if t.is_file()
            && matches!(
                name.rsplit_once('.').map(|x| x.1),
                Some("obj" | "glb" | "gltf" | "fbx")
            )
        {
            files.push((name, path))
        }
    }
    let sorted = |mut v: Vec<(String, PathBuf)>| {
        v.sort_by(|a, b| natural(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
        v.into_iter().map(|x| x.1).collect()
    };
    (sorted(files), sorted(dirs))
}
fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in data {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
fn parse(path: &Path) -> Result<model::Model, String> {
    let data = model::read(path, 256 << 20)?;
    let dir = path.parent().unwrap();
    let mut loaded = match path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "obj" => crate::obj::load(&data, dir),
        "fbx" => crate::fbx::load(&data, dir),
        "glb" | "gltf" => crate::gltf_loader::load(&data, dir),
        _ => Err(tr("Unknown format", "Неизвестный формат").into()),
    }?;
    loaded.meta.content_hash = format!("fnv1a64:{:016x}", fnv1a64(&data));
    Ok(loaded)
}
struct Task {
    idx: usize,
    path: PathBuf,
    full: bool,
    cancel: Arc<AtomicBool>,
}
struct Completion {
    worker: usize,
    task: Task,
    result: Result<(Option<Scene>, Vec<u32>), String>,
    ms: f64,
}
struct Worker {
    tx: mpsc::Sender<Task>,
    busy: Option<(usize, bool, Arc<AtomicBool>)>,
}
/// Presence checks made while building one `Library::plan` request.
/// `scene_*` counts the prefetch window; `thumb_*` counts visible thumbnails
/// outside that window. Cached parse errors are counted separately from cached
/// scenes. These are plan-time lookups, not runtime LRU hit rates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CacheStats {
    scene_cached: u64,
    scene_errors: u64,
    scene_missing: u64,
    thumb_cached: u64,
    thumb_missing: u64,
}
pub struct Library {
    workers: Vec<Worker>,
    rx: mpsc::Receiver<Completion>,
    queue: VecDeque<(usize, bool)>,
    pub files: Vec<PathBuf>,
    cache: HashMap<usize, Cached>,
    lru: VecDeque<usize>,
    priority: Vec<usize>,
    pub bytes: usize,
    pub thumbs: HashMap<usize, Vec<u32>>,
    thumb_order: VecDeque<usize>,
    stats: CacheStats,
    evictions: u64,
}
impl Library {
    pub fn new(device: &ID3D11Device, window: HWND) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut workers = vec![];
        for worker in 0..WORKERS {
            let (request, receive) = mpsc::channel::<Task>();
            let (d, send, h) = (device.clone(), tx.clone(), window.0 as usize);
            std::thread::Builder::new()
                .stack_size(8 << 20)
                .spawn(move || unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    while let Ok(task) = receive.recv() {
                        let start = Instant::now();
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            model::with_cancel(task.cancel.clone(), || {
                                let stale = || task.cancel.load(Relaxed);
                                let mut m = parse(&task.path)?;
                                if stale() {
                                    return Err(tr("Cancelled", "Отменено").into());
                                }
                                let fit = graphics::normalize(&mut m)?;
                                model::checkpoint()?;
                                let preview = graphics::preview(&m, fit);
                                let scene = if task.full && !stale() {
                                    Some(graphics::upload(&d, m, fit, stale)?)
                                } else {
                                    None
                                };
                                Ok((scene, preview))
                            })
                        }))
                        .unwrap_or_else(|_| {
                            Err(tr("Model parsing failed", "Ошибка разбора модели").into())
                        });
                        let ms = start.elapsed().as_secs_f64() * 1000.;
                        if send
                            .send(Completion {
                                worker,
                                task,
                                result,
                                ms,
                            })
                            .is_err()
                        {
                            break;
                        }
                        let _ = PostMessageW(HWND(h as _), DONE, WPARAM(0), LPARAM(0));
                    }
                    CoUninitialize();
                })
                .unwrap();
            workers.push(Worker {
                tx: request,
                busy: None,
            });
        }
        Self {
            workers,
            rx,
            queue: Default::default(),
            files: vec![],
            cache: Default::default(),
            lru: Default::default(),
            priority: Vec::new(),
            bytes: 0,
            thumbs: Default::default(),
            thumb_order: Default::default(),
            stats: Default::default(),
            evictions: 0,
        }
    }
    pub fn reset(&mut self, files: Vec<PathBuf>) {
        for w in &self.workers {
            if let Some((_, _, c)) = &w.busy {
                c.store(true, Relaxed)
            }
        }
        self.priority.clear();
        self.files = files;
        self.cache.clear();
        self.thumbs.clear();
        self.lru.clear();
        self.thumb_order.clear();
        self.queue.clear();
        self.bytes = 0;
        self.stats = Default::default();
        self.evictions = 0;
    }
    pub fn get(&self, idx: usize) -> Option<&Loaded> {
        self.cache.get(&idx).map(|entry| &entry.loaded)
    }
    pub fn remove(&mut self, idx: usize) {
        if idx >= self.files.len() {
            return;
        }
        // Workers and queued work refer to indices, so stop all of them and remap
        // the cache after the list shrinks.
        for w in &self.workers {
            if let Some((_, _, cancel)) = &w.busy {
                cancel.store(true, Relaxed);
            }
        }
        self.files.remove(idx);
        let remap = |i: usize| -> Option<usize> {
            if i < idx {
                Some(i)
            } else if i > idx {
                Some(i - 1)
            } else {
                None
            }
        };
        let removed_bytes = self.cache.get(&idx).map_or(0, |entry| entry.bytes);
        self.cache = std::mem::take(&mut self.cache)
            .into_iter()
            .filter_map(|(i, v)| remap(i).map(|j| (j, v)))
            .collect();
        self.bytes -= removed_bytes;
        self.thumbs = std::mem::take(&mut self.thumbs)
            .into_iter()
            .filter_map(|(i, v)| remap(i).map(|j| (j, v)))
            .collect();
        self.lru = std::mem::take(&mut self.lru)
            .into_iter()
            .filter_map(remap)
            .collect();
        self.thumb_order = std::mem::take(&mut self.thumb_order)
            .into_iter()
            .filter_map(remap)
            .collect();
        self.queue.clear();
        self.priority.clear();
    }
    pub fn set_path(&mut self, idx: usize, path: PathBuf) {
        let Some(slot) = self.files.get_mut(idx) else {
            return;
        };
        let extension_changed = extension_key(slot) != extension_key(&path);
        *slot = path;
        // In-flight loads still carry the old path; restart them from the new one.
        for w in &self.workers {
            if let Some((i, _, cancel)) = &w.busy {
                if *i == idx {
                    cancel.store(true, Relaxed);
                }
            }
        }
        if extension_changed {
            // A different extension selects a different loader; drop old parsed/thumbnail data.
            if let Some(entry) = self.cache.remove(&idx) {
                self.bytes -= entry.bytes;
                self.lru.retain(|i| *i != idx);
            }
            if self.thumbs.remove(&idx).is_some() {
                self.thumb_order.retain(|i| *i != idx);
            }
        } else if self
            .cache
            .get(&idx)
            .is_some_and(|entry| entry.loaded.is_err())
        {
            // A successful same-format rename keeps valid cached content; only stale errors are dropped.
            if let Some(entry) = self.cache.remove(&idx) {
                self.bytes -= entry.bytes;
            }
            self.lru.retain(|i| *i != idx);
        }
    }
    pub fn clear_errors(&mut self) {
        let mut released = 0;
        self.cache.retain(|_, entry| {
            if entry.loaded.is_ok() {
                true
            } else {
                released += entry.bytes;
                false
            }
        });
        self.bytes -= released;
        self.lru.retain(|idx| self.cache.contains_key(idx));
    }
    fn count_scene_lookup(&self, stats: &mut CacheStats, idx: usize) -> bool {
        match self.cache.get(&idx) {
            Some(Cached { loaded: Ok(_), .. }) => {
                stats.scene_cached += 1;
                true
            }
            Some(Cached { loaded: Err(_), .. }) => {
                stats.scene_errors += 1;
                true
            }
            None => {
                stats.scene_missing += 1;
                false
            }
        }
    }
    fn touch_thumb(&mut self, idx: usize) {
        self.thumb_order.retain(|j| *j != idx);
        self.thumb_order.push_back(idx);
    }
    fn store_thumb(&mut self, idx: usize, thumb: Vec<u32>) {
        self.thumbs.insert(idx, thumb);
        self.touch_thumb(idx);
        while self.thumb_order.len() > 256 {
            if let Some(old) = self.thumb_order.pop_front() {
                self.thumbs.remove(&old);
            }
        }
    }
    fn store_cache(&mut self, idx: usize, entry: Cached, current: usize) {
        self.bytes += entry.bytes;
        if let Some(old) = self.cache.insert(idx, entry) {
            self.bytes -= old.bytes;
        }
        self.lru.retain(|j| *j != idx);
        self.lru.push_back(idx);
        self.trim_cache(current);
    }
    fn trim_cache(&mut self, current: usize) {
        let current = (current < self.files.len()).then_some(current);
        let anchor = self.priority.first().copied();
        while self.bytes > BUDGET || self.lru.len() > 32 {
            // Evict oldest entries outside the prefetch window first, then
            // farthest neighbors. Keep the active model even when it alone
            // exceeds BUDGET; stop once nothing else can be evicted.
            let pos = self
                .lru
                .iter()
                .position(|j| !self.priority.contains(j))
                .or_else(|| {
                    self.priority
                        .iter()
                        .rev()
                        .filter(|j| Some(**j) != current && Some(**j) != anchor)
                        .find_map(|j| self.lru.iter().position(|v| v == j))
                });
            let Some(pos) = pos else {
                break;
            };
            let evict = self.lru.remove(pos).unwrap();
            if let Some(entry) = self.cache.remove(&evict) {
                self.bytes -= entry.bytes;
                self.evictions += 1;
            }
        }
    }
    pub fn plan(&mut self, current: usize, dir: isize, visible: impl IntoIterator<Item = usize>) {
        let visible: Vec<_> = visible.into_iter().collect();
        self.queue.clear();
        self.stats = CacheStats::default();
        let n = self.files.len();
        if n == 0 {
            return;
        }
        let current = current % n;
        let mut wanted = Vec::with_capacity(13);
        for offset in [0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6] {
            let i = (current as i128 + dir as i128 * offset as i128).rem_euclid(n as i128) as usize;
            if !wanted.contains(&i) {
                wanted.push(i)
            }
        }
        let near = &wanted[..wanted.len().min(3)];
        let jumped = self.priority.first().is_some_and(|old| !near.contains(old));
        if self.cache.contains_key(&current) {
            self.lru.retain(|i| *i != current);
            self.lru.push_back(current);
        }
        // Keep any full load promoted to current/neighbor, but drop stale work on jumps.
        for w in &self.workers {
            if let Some((i, full, c)) = &w.busy {
                let keep = if *full {
                    near.contains(i) || (!jumped && wanted.contains(i))
                } else {
                    !near.contains(i) && visible.contains(i) && !jumped
                };
                if !keep {
                    c.store(true, Relaxed)
                }
            }
        }
        let mut lookups = CacheStats::default();
        for &i in near {
            let cached = self.count_scene_lookup(&mut lookups, i);
            if !cached {
                self.queue.push_back((i, true))
            }
        }
        // Build visible previews before speculative full loads. If a visible model
        // is also in the prefetch range, decode it only once.
        let mut strip = Vec::new();
        for i in visible
            .into_iter()
            .filter(|i| *i < n)
            .filter(|i| !near.contains(i))
        {
            if self.thumbs.contains_key(&i) {
                lookups.thumb_cached += 1;
                self.touch_thumb(i);
            } else {
                lookups.thumb_missing += 1;
                strip.push(i);
            }
        }
        strip.sort_by_key(|i| (i.abs_diff(current), (*i > current) != (dir > 0)));
        for i in strip {
            self.queue
                .push_back((i, wanted.contains(&i) && !self.cache.contains_key(&i)));
        }
        for &i in wanted.iter().skip(near.len()) {
            let cached = self.count_scene_lookup(&mut lookups, i);
            if !cached && !self.queue.contains(&(i, true)) {
                self.queue.push_back((i, true));
            }
        }
        self.priority = wanted;
        self.stats = lookups;
        if std::env::var_os("STONEMESH_TRACE").is_some() {
            eprintln!(
                "cache {current} {} {} {} {} {} {}",
                self.stats.scene_cached,
                self.stats.scene_errors,
                self.stats.scene_missing,
                self.stats.thumb_cached,
                self.stats.thumb_missing,
                self.evictions
            );
        }
        self.dispatch();
    }
    pub fn idle(&self) -> bool {
        self.queue.is_empty() && self.workers.iter().all(|w| w.busy.is_none())
    }
    fn dispatch(&mut self) {
        let Some(&current) = self.priority.first() else {
            return;
        };
        self.queue.retain(|(i, f)| {
            !self.workers.iter().any(
                |w| matches!(&w.busy,Some((j,full,c)) if i==j && (*full||!*f) && !c.load(Relaxed)),
            )
        });
        let missing = !self.cache.contains_key(&current);
        for (slot, w) in self.workers.iter_mut().enumerate() {
            if w.busy.is_some() {
                continue;
            }
            let Some(&(idx, full)) = self.queue.front() else {
                break;
            };
            let selected = idx == current && full;
            if !selected && slot < FOREGROUND {
                continue;
            }
            if missing && !self.priority.iter().take(3).any(|&i| i == idx) {
                break;
            }
            self.queue.pop_front();
            let cancel = Arc::new(AtomicBool::new(false));
            w.busy = Some((idx, full, cancel.clone()));
            if std::env::var_os("STONEMESH_TRACE").is_some() {
                eprintln!("dispatch {current} {idx} {full} {slot}");
            }
            let _ = w.tx.send(Task {
                idx,
                path: self.files[idx].clone(),
                full,
                cancel,
            });
        }
    }
    fn store_thumb_result(&mut self, idx: usize, thumb: Vec<u32>) {
        // Never replace a successful preview with a failed/empty one.
        if thumb.is_empty() && self.thumbs.get(&idx).is_some_and(|v| !v.is_empty()) {
            return;
        }
        self.store_thumb(idx, thumb);
    }
    pub fn accept(&mut self, current: usize) -> Vec<(usize, f64, bool)> {
        let mut done = vec![];
        while let Ok(c) = self.rx.try_recv() {
            let i = c.task.idx;
            let owns_worker = matches!(
                &self.workers[c.worker].busy,
                Some((idx, full, token))
                    if *idx == i && *full == c.task.full && Arc::ptr_eq(token, &c.task.cancel)
            );
            if !owns_worker {
                // The slot now belongs to newer work; never free or apply this completion.
                continue;
            }
            self.workers[c.worker].busy = None;
            if c.task.cancel.load(Relaxed) || self.files.get(i) != Some(&c.task.path) {
                continue;
            }
            match c.result {
                Ok((scene, thumb)) => {
                    self.store_thumb_result(i, thumb);
                    if let Some(scene) = scene {
                        self.store_cache(i, Cached::new(Ok(scene)), current);
                    }
                }
                Err(error) => {
                    // A thumb-only parse/failure must not touch the scene cache, and
                    // a full failure must never overwrite an already cached entry.
                    if c.task.full && !self.cache.contains_key(&i) {
                        self.store_cache(i, Cached::new(Err(error)), current);
                    }
                    self.store_thumb_result(i, Vec::new());
                }
            }
            done.push((i, c.ms, c.task.full));
        }
        self.dispatch();
        done
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbers() {
        let mut v = ["дом20", "дом001", "дом1", "дом2", "дом10"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["дом1", "дом001", "дом2", "дом10", "дом20"]);
    }

    // Hold each dispatched task until the test explicitly releases it.
    fn harness() -> (Library, Vec<mpsc::Receiver<Task>>, mpsc::Sender<Completion>) {
        let (send, rx) = mpsc::channel();
        let mut workers = vec![];
        let mut inbox = vec![];
        for _ in 0..WORKERS {
            let (tx, r) = mpsc::channel();
            workers.push(Worker { tx, busy: None });
            inbox.push(r);
        }
        let lib = Library {
            workers,
            rx,
            queue: Default::default(),
            files: (0..40).map(|i| PathBuf::from(format!("{i}.obj"))).collect(),
            cache: Default::default(),
            lru: Default::default(),
            priority: vec![],
            bytes: 0,
            thumbs: Default::default(),
            thumb_order: Default::default(),
            stats: Default::default(),
            evictions: 0,
        };
        (lib, inbox, send)
    }
    fn take(inbox: &[mpsc::Receiver<Task>]) -> Vec<(usize, Task)> {
        inbox
            .iter()
            .enumerate()
            .filter_map(|(id, r)| r.try_recv().ok().map(|t| (id, t)))
            .collect()
    }
    #[test]
    fn jump_starts_before_any_old_job_finishes() {
        let (mut lib, inbox, send) = harness();
        lib.plan(0, 1, 0..16);
        let old = take(&inbox);
        lib.plan(9, 1, 0..16);
        let now = take(&inbox);
        assert!(
            now.iter().any(|(_, t)| t.full && t.idx == 9),
            "selected model is blocked by old work"
        );
        assert!(old.iter().all(|(_, t)| t.cancel.load(Relaxed)));
        for (worker, task) in old {
            send.send(Completion {
                worker,
                task,
                result: Err("obsolete".into()),
                ms: 0.,
            })
            .unwrap();
        }
        assert!(lib.accept(9).is_empty());
        let next = take(&inbox);
        let mut indices: Vec<_> = next
            .iter()
            .map(|(_, t)| {
                assert!(t.full);
                t.idx
            })
            .collect();
        indices.sort();
        assert_eq!(indices, [8, 10]);
        assert!(lib.get(0).is_none());
    }
    #[test]
    fn nearest_pair_then_visible_before_offscreen() {
        let (mut lib, inbox, _) = harness();
        lib.cache.insert(9, Cached::new(Err("cached".into())));
        lib.plan(9, -1, 22..27);
        let jobs = take(&inbox);
        let indices: Vec<_> = jobs.iter().map(|(_, t)| t.idx).collect();
        assert_eq!(indices, [8, 10]);
        assert_eq!(lib.queue.front(), Some(&(22, false)));
        assert_eq!(&lib.priority[..7], &[9, 8, 10, 7, 11, 6, 12]);
        lib.plan(24, 1, 22..27);
        assert!(take(&inbox).iter().any(|(_, t)| t.idx == 24 && t.full));
    }
    #[test]
    fn no_duplicate_on_promotion_and_wrap() {
        let (mut lib, inbox, _) = harness();
        lib.plan(0, -1, 0..0);
        let in_flight = take(&inbox);
        assert!(in_flight.iter().any(|(_, t)| t.idx == 39 && t.full));
        lib.plan(39, -1, 0..0);
        assert!(!take(&inbox).iter().any(|(_, t)| t.idx == 39));
        assert_eq!(&lib.priority[..3], &[39, 38, 0]);
    }
    #[test]
    fn remove_cancels_work_and_remaps_caches() {
        let (mut lib, inbox, send) = harness();
        lib.cache.insert(0, Cached::new(Err("zero".into())));
        lib.cache.insert(2, Cached::new(Err("deleted".into())));
        lib.cache.insert(3, Cached::new(Err("three".into())));
        lib.thumbs.insert(1, vec![1]);
        lib.thumbs.insert(2, vec![2]);
        lib.thumbs.insert(3, vec![3]);
        lib.thumb_order = [1, 2, 3].into();
        lib.lru = [0, 2, 3].into();
        lib.plan(1, 1, 0..4);
        let old = take(&inbox);
        assert!(!old.is_empty());
        lib.remove(2);
        assert_eq!(lib.files.len(), 39);
        assert_eq!(lib.files[2], PathBuf::from("3.obj"));
        assert!(old.iter().all(|(_, t)| t.cancel.load(Relaxed)));
        assert_eq!(lib.cache.len(), 2);
        assert_eq!(
            lib.get(0)
                .and_then(|r| r.as_ref().err().map(String::as_str)),
            Some("zero")
        );
        assert_eq!(
            lib.get(2)
                .and_then(|r| r.as_ref().err().map(String::as_str)),
            Some("three")
        );
        assert_eq!(lib.thumbs.get(&1), Some(&vec![1]));
        assert_eq!(lib.thumbs.get(&2), Some(&vec![3]));
        assert_eq!(lib.thumbs.len(), 2);
        assert_eq!(lib.thumb_order, [1, 2]);
        assert_eq!(lib.lru, [0, 2]);
        assert!(lib.queue.is_empty());
        assert!(lib.priority.is_empty());
        lib.plan(1, 1, 0..4);
        assert!(take(&inbox).iter().any(|(_, t)| t.idx == 1 && t.full));
        for (worker, task) in old {
            send.send(Completion {
                worker,
                task,
                result: Err("obsolete".into()),
                ms: 0.,
            })
            .unwrap();
        }
        assert!(lib.accept(1).is_empty());
    }
    #[test]
    fn set_path_updates_file_and_drops_stale_error() {
        let (mut lib, _inbox, _) = harness();
        lib.cache.insert(
            0,
            Cached {
                loaded: Err("kept".into()),
                bytes: 40,
            },
        );
        lib.cache.insert(
            1,
            Cached {
                loaded: Err("old error".into()),
                bytes: 25,
            },
        );
        lib.lru = [0, 1].into();
        lib.bytes = 65;
        lib.set_path(1, PathBuf::from("renamed.obj"));
        assert_eq!(lib.files[1], PathBuf::from("renamed.obj"));
        assert!(lib.cache.contains_key(&0));
        assert!(!lib.cache.contains_key(&1));
        assert_eq!(lib.lru, [0]);
        assert_eq!(lib.bytes, 40);
        lib.set_path(99, PathBuf::from("missing.obj"));
    }

    #[test]
    fn set_path_extension_change_drops_preview_and_loader_cache() {
        let (mut lib, _inbox, _) = harness();
        lib.thumbs.insert(1, vec![7]);
        lib.thumb_order.push_back(1);
        lib.cache.insert(
            1,
            Cached {
                loaded: Err("cached".into()),
                bytes: 30,
            },
        );
        lib.bytes = 30;
        lib.lru.push_back(1);
        lib.set_path(1, PathBuf::from("renamed.obj"));
        assert_eq!(lib.files[1], PathBuf::from("renamed.obj"));
        assert!(lib.thumbs.contains_key(&1));
        assert_eq!(lib.thumb_order, [1]);
        lib.cache.insert(
            1,
            Cached {
                loaded: Err("cached".into()),
                bytes: 30,
            },
        );
        lib.bytes = 30;
        lib.lru.push_back(1);
        lib.set_path(1, PathBuf::from("renamed.fbx"));
        assert_eq!(lib.files[1], PathBuf::from("renamed.fbx"));
        assert!(!lib.cache.contains_key(&1));
        assert_eq!(lib.bytes, 0);
        assert!(lib.lru.is_empty());
        assert!(!lib.thumbs.contains_key(&1));
        assert!(lib.thumb_order.is_empty());
    }

    #[test]
    fn set_path_cancels_real_in_flight_worker_and_requeues_new_path() {
        let (mut lib, inbox, send) = harness();
        lib.cache.insert(
            0,
            Cached {
                loaded: Err("kept".into()),
                bytes: 40,
            },
        );
        lib.lru = [0].into();
        lib.bytes = 40;
        lib.plan(1, 1, 0..4);
        let old = take(&inbox);
        let (worker, task) = old
            .into_iter()
            .find(|(_, task)| task.idx == 1 && task.full)
            .expect("current model should be dispatched in-flight");
        lib.set_path(1, PathBuf::from("renamed.obj"));
        assert_eq!(lib.files[1], PathBuf::from("renamed.obj"));
        assert!(task.cancel.load(Relaxed));
        lib.plan(1, 1, 0..4);
        let mut renamed = take(&inbox)
            .into_iter()
            .any(|(_, task)| task.idx == 1 && task.path == PathBuf::from("renamed.obj"));
        send.send(Completion {
            worker,
            task,
            result: Err("obsolete".into()),
            ms: 0.,
        })
        .unwrap();
        assert!(lib.accept(1).is_empty());
        renamed |= take(&inbox)
            .into_iter()
            .any(|(_, task)| task.idx == 1 && task.path == PathBuf::from("renamed.obj"));
        assert!(
            renamed,
            "new path must be queued or dispatched after cancellation"
        );
        assert!(
            !lib.cache.contains_key(&1),
            "stale completion must not be cached"
        );
    }
    #[test]
    fn scroll_cancels_hidden_previews_and_prefetches_new_visible() {
        let (mut lib, inbox, send) = harness();
        for i in [0, 1, 39] {
            lib.cache.insert(i, Cached::new(Err("cached".into())));
            lib.lru.push_back(i);
        }
        lib.plan(0, 1, 10..14);
        let old = take(&inbox);
        let mut ids: Vec<_> = old.iter().map(|(_, t)| t.idx).collect();
        ids.sort();
        assert_eq!(ids, [10, 11]);
        assert!(old.iter().all(|(_, t)| !t.full));
        lib.plan(0, 1, 20..24);
        assert!(old.iter().all(|(_, t)| t.cancel.load(Relaxed)));
        let previews: Vec<_> = lib
            .queue
            .iter()
            .filter(|(_, full)| !*full)
            .map(|(i, _)| *i)
            .collect();
        assert_eq!(previews, [20, 21, 22, 23]);
        for (worker, task) in old {
            send.send(Completion {
                worker,
                task,
                result: Err("obsolete".into()),
                ms: 0.,
            })
            .unwrap();
        }
        assert!(lib.accept(0).is_empty());
        let next = take(&inbox);
        let mut ids: Vec<_> = next.iter().map(|(_, t)| t.idx).collect();
        ids.sort();
        assert_eq!(ids, [20, 21]);
        assert!(next.iter().all(|(_, t)| !t.full));
        assert!(lib.thumbs.is_empty());
    }
    #[test]
    fn planning_counts_lookup_metrics_per_plan_and_cached_errors() {
        let (mut lib, _inbox, _) = harness();
        lib.cache.insert(0, Cached::new(Err("cached".into())));
        lib.plan(0, 1, 2..5);
        assert_eq!(
            lib.stats,
            CacheStats {
                scene_cached: 0,
                scene_errors: 1,
                scene_missing: 12,
                thumb_cached: 0,
                thumb_missing: 3,
            }
        );
        assert_eq!(lib.evictions, 0);
        lib.store_thumb(2, vec![0]);
        lib.store_thumb(3, vec![0]);
        lib.plan(0, 1, 2..5);
        assert_eq!(
            lib.stats,
            CacheStats {
                scene_cached: 0,
                scene_errors: 1,
                scene_missing: 12,
                thumb_cached: 2,
                thumb_missing: 1,
            }
        );
        assert_eq!(lib.evictions, 0);
        lib.reset(vec![PathBuf::from("a.obj")]);
        assert_eq!(lib.stats, CacheStats::default());
        assert_eq!(lib.evictions, 0);
    }
    #[test]
    fn lru_evicts_oldest_outside_priority_and_keeps_bounds() {
        let (mut lib, _inbox, send) = harness();
        for i in 0..32 {
            lib.cache.insert(i, Cached::new(Err(format!("cached {i}"))));
            lib.lru.push_back(i);
        }
        lib.priority = vec![32, 0, 1];
        let task = Task {
            idx: 32,
            path: PathBuf::from("32.obj"),
            full: true,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        lib.workers[0].busy = Some((task.idx, task.full, task.cancel.clone()));
        send.send(Completion {
            worker: 0,
            task,
            result: Err("new".into()),
            ms: 0.,
        })
        .unwrap();
        assert_eq!(lib.accept(32).len(), 1);
        assert_eq!((lib.cache.len(), lib.lru.len()), (32, 32));
        assert!(lib.cache.contains_key(&0));
        assert!(lib.cache.contains_key(&1));
        assert!(lib.cache.contains_key(&10));
        assert!(lib.cache.contains_key(&32));
        assert!(!lib.cache.contains_key(&2));
        assert_eq!(lib.evictions, 1);
        lib.thumbs.clear();
        lib.thumb_order.clear();
        lib.files = (0..300)
            .map(|i| PathBuf::from(format!("{i}.obj")))
            .collect();
        for i in 20..277 {
            let task = Task {
                idx: i,
                path: PathBuf::from(format!("{i}.obj")),
                full: false,
                cancel: Arc::new(AtomicBool::new(false)),
            };
            lib.workers[0].busy = Some((task.idx, task.full, task.cancel.clone()));
            send.send(Completion {
                worker: 0,
                task,
                result: Ok((None, vec![i as u32])),
                ms: 0.,
            })
            .unwrap();
            let _ = lib.accept(i);
        }
        assert_eq!(lib.thumbs.len(), 256);
        assert_eq!(lib.thumb_order.len(), 256);
        assert!(!lib.thumbs.contains_key(&20));
        assert!(lib.thumbs.contains_key(&21));
        assert!(lib.thumbs.contains_key(&276));
    }
    #[test]
    fn cache_replacement_updates_bytes_and_lru_order() {
        let (mut lib, _inbox, _) = harness();
        lib.priority = vec![1, 0, 2];
        lib.store_cache(
            0,
            Cached {
                loaded: Err("zero".into()),
                bytes: 100,
            },
            1,
        );
        lib.store_cache(
            1,
            Cached {
                loaded: Err("one".into()),
                bytes: 200,
            },
            1,
        );
        assert_eq!(lib.bytes, 300);
        assert_eq!(lib.lru, [0, 1]);
        lib.store_cache(
            0,
            Cached {
                loaded: Err("zero updated".into()),
                bytes: 40,
            },
            1,
        );
        assert_eq!(lib.bytes, 240);
        assert_eq!(lib.lru, [1, 0]);
        assert_eq!(lib.cache.get(&0).map(|entry| entry.bytes), Some(40));
        assert_eq!(lib.cache.len(), 2);
        lib.store_cache(
            1,
            Cached {
                loaded: Err("one updated".into()),
                bytes: 500,
            },
            1,
        );
        assert_eq!(lib.bytes, 540);
        assert_eq!(lib.lru, [0, 1]);
        assert_eq!(lib.cache.len(), 2);
        assert_eq!(lib.evictions, 0);
    }
    #[test]
    fn remove_and_clear_errors_release_cached_bytes() {
        let (mut lib, _inbox, _) = harness();
        lib.cache.insert(
            0,
            Cached {
                loaded: Err("kept".into()),
                bytes: 50,
            },
        );
        lib.cache.insert(
            2,
            Cached {
                loaded: Err("removed".into()),
                bytes: 150,
            },
        );
        lib.cache.insert(
            1,
            Cached {
                loaded: Err("error".into()),
                bytes: 30,
            },
        );
        lib.lru = [0, 1, 2].into();
        lib.bytes = 230;
        lib.remove(2);
        assert_eq!(lib.bytes, 80);
        assert_eq!(lib.cache.len(), 2);
        assert_eq!(
            lib.get(1)
                .and_then(|v| v.as_ref().err().map(String::as_str)),
            Some("error")
        );
        assert!(lib.get(2).is_none());
        lib.clear_errors();
        assert_eq!(lib.bytes, 0);
        assert!(lib.cache.is_empty());
        assert!(lib.lru.is_empty());
    }
    #[test]
    fn lru_budget_evicts_non_priority_then_farthest_and_keeps_active() {
        let (mut lib, _inbox, _) = harness();
        lib.priority = vec![2, 1, 3, 5, 6];
        let each = BUDGET / 4;
        for i in [0, 1, 2, 3, 5, 6] {
            lib.cache.insert(
                i,
                Cached {
                    loaded: Err(format!("cached {i}")),
                    bytes: each,
                },
            );
            lib.lru.push_back(i);
            lib.bytes += each;
        }
        assert!(lib.bytes > BUDGET);
        lib.trim_cache(2);
        assert_eq!(lib.bytes, BUDGET);
        assert_eq!(lib.lru, [1, 2, 3, 5]);
        assert_eq!(lib.cache.len(), 4);
        assert!(!lib.cache.contains_key(&0));
        assert!(!lib.cache.contains_key(&6));
        assert!(lib.cache.contains_key(&2));
        assert_eq!(lib.evictions, 2);
    }
    #[test]
    fn lru_keeps_active_over_budget_and_handles_invalid_current() {
        let (mut lib, _inbox, _) = harness();
        lib.priority = vec![2];
        lib.cache.insert(
            2,
            Cached {
                loaded: Err("active".into()),
                bytes: BUDGET + 5,
            },
        );
        lib.lru.push_back(2);
        lib.bytes = BUDGET + 5;
        lib.trim_cache(2);
        assert_eq!(lib.bytes, BUDGET + 5);
        assert!(lib.cache.contains_key(&2));
        assert_eq!(lib.evictions, 0);

        let (mut lib, _inbox, _) = harness();
        lib.priority = vec![2, 3];
        let each = BUDGET * 3 / 5;
        for i in [2, 3] {
            lib.cache.insert(
                i,
                Cached {
                    loaded: Err(format!("cached {i}")),
                    bytes: each,
                },
            );
            lib.lru.push_back(i);
            lib.bytes += each;
        }
        lib.trim_cache(usize::MAX);
        assert!(lib.cache.contains_key(&2));
        assert!(!lib.cache.contains_key(&3));
        assert_eq!(lib.bytes, each);
        assert_eq!(lib.evictions, 1);

        lib.plan(usize::MAX, 1, 0..0);
        assert_eq!(lib.priority[0], usize::MAX % 40);
        lib.plan(40, -1, 0..0);
        assert_eq!(lib.priority[0], 0);
    }
    #[test]
    fn stale_path_completion_is_ignored_and_worker_queue_progresses() {
        let (mut lib, inbox, send) = harness();
        lib.plan(0, 1, 0..4);
        let (worker, task) = take(&inbox)
            .into_iter()
            .find(|(_, task)| task.idx == 0 && task.full)
            .expect("current task dispatched");
        lib.set_path(0, PathBuf::from("renamed.obj"));
        lib.plan(0, 1, 0..4);
        let old_token = task.cancel.clone();
        let mut next = take(&inbox);
        // Even if cancellation were missed, the old path must reject the completion.
        task.cancel.store(false, Relaxed);
        send.send(Completion {
            worker,
            task,
            result: Ok((None, vec![9])),
            ms: 0.,
        })
        .unwrap();
        assert!(lib.accept(0).is_empty());
        assert!(lib.thumbs.is_empty());
        assert!(lib.cache.is_empty());
        assert!(!matches!(
            &lib.workers[worker].busy,
            Some((_, _, token)) if Arc::ptr_eq(token, &old_token)
        ));
        next.extend(take(&inbox));
        assert!(
            next.iter().any(|(_, task)| {
                task.idx == 0 && task.full && task.path == PathBuf::from("renamed.obj")
            }),
            "worker queue must dispatch the renamed path after a stale completion"
        );
    }
    #[test]
    fn stale_completion_cannot_clear_a_different_active_worker() {
        let (mut lib, _inbox, send) = harness();
        let old = Task {
            idx: 0,
            path: PathBuf::from("0.obj"),
            full: true,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let active_token = Arc::new(AtomicBool::new(false));
        lib.workers[0].busy = Some((1, true, active_token.clone()));
        send.send(Completion {
            worker: 0,
            task: old,
            result: Ok((None, vec![3])),
            ms: 0.,
        })
        .unwrap();
        assert!(lib.accept(0).is_empty());
        assert!(Arc::ptr_eq(
            &lib.workers[0].busy.as_ref().unwrap().2,
            &active_token
        ));
        assert!(lib.thumbs.is_empty());
    }
    #[test]
    fn thumbnail_only_failure_keeps_cache_and_good_thumbnail() {
        let (mut lib, _inbox, send) = harness();
        lib.store_thumb(5, vec![7]);
        let token = Arc::new(AtomicBool::new(false));
        lib.workers[0].busy = Some((5, false, token.clone()));
        send.send(Completion {
            worker: 0,
            task: Task {
                idx: 5,
                path: PathBuf::from("5.obj"),
                full: false,
                cancel: token,
            },
            result: Err("thumb failed".into()),
            ms: 0.,
        })
        .unwrap();
        assert_eq!(lib.accept(5).len(), 1);
        assert_eq!(lib.thumbs.get(&5), Some(&vec![7]));
        assert!(!lib.cache.contains_key(&5));

        let token = Arc::new(AtomicBool::new(false));
        lib.workers[0].busy = Some((6, false, token.clone()));
        send.send(Completion {
            worker: 0,
            task: Task {
                idx: 6,
                path: PathBuf::from("6.obj"),
                full: false,
                cancel: token,
            },
            result: Err("thumb failed".into()),
            ms: 0.,
        })
        .unwrap();
        assert_eq!(lib.accept(6).len(), 1);
        assert!(!lib.cache.contains_key(&6));
        assert_eq!(lib.thumbs.get(&6), Some(&Vec::new()));

        lib.store_thumb(7, vec![8]);
        let token = Arc::new(AtomicBool::new(false));
        lib.workers[0].busy = Some((7, true, token.clone()));
        send.send(Completion {
            worker: 0,
            task: Task {
                idx: 7,
                path: PathBuf::from("7.obj"),
                full: true,
                cancel: token,
            },
            result: Err("full failed".into()),
            ms: 0.,
        })
        .unwrap();
        assert_eq!(lib.accept(7).len(), 1);
        assert_eq!(lib.thumbs.get(&7), Some(&vec![8]));
        assert_eq!(
            lib.get(7)
                .and_then(|result| result.as_ref().err().map(String::as_str)),
            Some("full failed")
        );

        lib.cache.insert(8, Cached::new(Err("existing".into())));
        let token = Arc::new(AtomicBool::new(false));
        lib.workers[0].busy = Some((8, true, token.clone()));
        send.send(Completion {
            worker: 0,
            task: Task {
                idx: 8,
                path: PathBuf::from("8.obj"),
                full: true,
                cancel: token,
            },
            result: Err("late error".into()),
            ms: 0.,
        })
        .unwrap();
        assert_eq!(lib.accept(8).len(), 1);
        assert_eq!(
            lib.get(8)
                .and_then(|result| result.as_ref().err().map(String::as_str)),
            Some("existing"),
            "late full failure must not replace existing cached data"
        );
    }
    #[test]
    fn thumbnails_refresh_lru_on_reuse_and_replacement() {
        let (mut lib, _inbox, _) = harness();
        for i in [20, 21, 22] {
            lib.store_thumb(i, vec![i as u32]);
        }
        lib.thumb_order = [20, 22, 21].into();
        lib.plan(10, 1, 20..23);
        assert_eq!(lib.thumb_order, [20, 21, 22]);
        assert_eq!(lib.stats.thumb_cached, 3);
        assert_eq!(lib.stats.thumb_missing, 0);

        lib.thumbs.clear();
        lib.thumb_order.clear();
        for i in 0..256 {
            lib.store_thumb(i, vec![i as u32]);
        }
        assert_eq!(lib.thumb_order.len(), 256);
        lib.store_thumb(0, vec![99]);
        assert_eq!(lib.thumb_order.len(), 256);
        assert_eq!(lib.thumb_order.front(), Some(&1));
        assert_eq!(lib.thumb_order.back(), Some(&0));
        assert_eq!(lib.thumbs.get(&0), Some(&vec![99]));
        lib.store_thumb(256, vec![256]);
        assert_eq!(lib.thumbs.len(), 256);
        assert_eq!(lib.thumb_order.len(), 256);
        assert!(!lib.thumbs.contains_key(&1));
        assert!(lib.thumbs.contains_key(&0));
        assert!(lib.thumbs.contains_key(&256));
    }
}
