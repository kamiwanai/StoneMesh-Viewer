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
fn natural(mut a: &str, mut b: &str) -> Ordering {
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
pub struct Library {
    workers: Vec<Worker>,
    rx: mpsc::Receiver<Completion>,
    queue: VecDeque<(usize, bool)>,
    pub files: Vec<PathBuf>,
    cache: HashMap<usize, Loaded>,
    lru: VecDeque<usize>,
    priority: Vec<usize>,
    pub bytes: usize,
    pub thumbs: HashMap<usize, Vec<u32>>,
    thumb_order: VecDeque<usize>,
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
    }
    pub fn get(&self, idx: usize) -> Option<&Loaded> {
        self.cache.get(&idx)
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
        self.cache = std::mem::take(&mut self.cache)
            .into_iter()
            .filter_map(|(i, v)| remap(i).map(|j| (j, v)))
            .collect();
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
    pub fn clear_errors(&mut self) {
        self.cache.retain(|_, value| value.is_ok());
        self.lru.retain(|idx| self.cache.contains_key(idx));
    }
    pub fn plan(&mut self, current: usize, dir: isize, visible: std::ops::Range<usize>) {
        self.queue.clear();
        let n = self.files.len();
        if n == 0 {
            return;
        }
        let mut wanted = Vec::with_capacity(13);
        for offset in [0, 1, -1, 2, -2, 3, -3, 4, -4, 5, -5, 6, -6] {
            let i = (current as isize + dir * offset).rem_euclid(n as isize) as usize;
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
        for &i in near {
            if !self.cache.contains_key(&i) {
                self.queue.push_back((i, true))
            }
        }
        // Build visible previews before speculative full loads. If a visible model
        // is also in the prefetch range, decode it only once.
        let mut strip: Vec<_> = visible
            .take_while(|i| *i < n)
            .filter(|i| !self.thumbs.contains_key(i) && !near.contains(i))
            .collect();
        strip.sort_by_key(|i| (i.abs_diff(current), (*i > current) != (dir > 0)));
        for i in strip {
            self.queue
                .push_back((i, wanted.contains(&i) && !self.cache.contains_key(&i)));
        }
        for &i in wanted.iter().skip(near.len()) {
            if !self.cache.contains_key(&i) && !self.queue.contains(&(i, true)) {
                self.queue.push_back((i, true));
            }
        }
        self.priority = wanted;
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
    pub fn accept(&mut self, current: usize) -> Vec<(usize, f64, bool)> {
        let mut done = vec![];
        while let Ok(c) = self.rx.try_recv() {
            self.workers[c.worker].busy = None;
            if c.task.cancel.load(Relaxed) {
                continue;
            }
            let i = c.task.idx;
            let (scene, thumb) = match c.result {
                Ok((s, t)) => (s.map(Ok), t),
                Err(e) => (Some(Err(e)), vec![]),
            };
            if self.thumbs.insert(i, thumb).is_none() {
                self.thumb_order.push_back(i)
            }
            while self.thumb_order.len() > 256 {
                self.thumbs.remove(&self.thumb_order.pop_front().unwrap());
            }
            if let Some(scene) = scene {
                let bytes = |s: &Loaded| s.as_ref().map_or(0, |s| s.bytes);
                self.bytes += bytes(&scene);
                if let Some(old) = self.cache.insert(i, scene) {
                    self.bytes -= bytes(&old)
                }
                self.lru.retain(|j| *j != i);
                self.lru.push_back(i);
                while self.bytes > BUDGET || self.lru.len() > 32 {
                    // Evict old entries outside the prefetch range first. Large models
                    // must not evict both immediate neighbors to keep distant files.
                    let Some(pos) = self
                        .lru
                        .iter()
                        .position(|j| !self.priority.contains(j))
                        .or_else(|| {
                            self.priority
                                .iter()
                                .rev()
                                .filter(|j| **j != current)
                                .find_map(|j| self.lru.iter().position(|v| v == j))
                        })
                    else {
                        break;
                    };
                    let evict = self.lru.remove(pos).unwrap();
                    self.bytes -= bytes(&self.cache.remove(&evict).unwrap());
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
        lib.cache.insert(9, Err("cached".into()));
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
        lib.cache.insert(0, Err("zero".into()));
        lib.cache.insert(2, Err("deleted".into()));
        lib.cache.insert(3, Err("three".into()));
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
            lib.cache
                .get(&0)
                .and_then(|r| r.as_ref().err().map(String::as_str)),
            Some("zero")
        );
        assert_eq!(
            lib.cache
                .get(&2)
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
}
