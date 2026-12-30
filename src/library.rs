use crate::{
    graphics::{self, Scene},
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
fn parse(path: &Path) -> Result<model::Model, String> {
    let data = model::read(path, 256 << 20)?;
    let dir = path.parent().unwrap();
    match path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
        .as_str()
    {
        "obj" => crate::obj::load(&data, dir),
        "fbx" => crate::fbx::load(&data, dir),
        "glb" | "gltf" => crate::gltf_loader::load(&data, dir),
        _ => Err("Неизвестный формат".into()),
    }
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
        for worker in 0..3 {
            let (request, receive) = mpsc::channel::<Task>();
            let (d, send, h) = (device.clone(), tx.clone(), window.0 as usize);
            std::thread::Builder::new()
                .stack_size(8 << 20)
                .spawn(move || unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    while let Ok(task) = receive.recv() {
                        let start = Instant::now();
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let stale = || task.cancel.load(Relaxed);
                            let mut m = parse(&task.path)?;
                            if stale() {
                                return Err("Отменено".into());
                            }
                            let fit = graphics::normalize(&mut m)?;
                            let preview = graphics::preview(&m, fit);
                            let scene = if task.full && !stale() {
                                Some(graphics::upload(&d, m, fit, stale)?)
                            } else {
                                None
                            };
                            Ok((scene, preview))
                        }))
                        .unwrap_or_else(|_| Err("Ошибка разбора модели".into()));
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
    pub fn plan(&mut self, current: usize, dir: isize, visible: std::ops::Range<usize>) {
        self.queue.clear();
        let n = self.files.len();
        if n == 0 {
            return;
        }
        let mut wanted = vec![];
        for offset in [0, 1, -1, 2, 3, -2, 4, 5, -3, 6, 7, -4] {
            let i = (current as isize + dir * offset).rem_euclid(n as isize) as usize;
            if !wanted.contains(&i) {
                wanted.push(i)
            }
        }
        if self.cache.contains_key(&current) {
            self.lru.retain(|i| *i != current);
            self.lru.push_back(current);
        }
        for w in &self.workers {
            if let Some((i, full, c)) = &w.busy {
                if !wanted.contains(i) && (*full || !visible.contains(i)) {
                    c.store(true, Relaxed)
                }
            }
        }
        for i in wanted.iter().copied() {
            if !self.cache.contains_key(&i) {
                self.queue.push_back((i, true))
            }
        }
        for i in visible.take_while(|i| *i < n) {
            if !self.thumbs.contains_key(&i) && !self.queue.contains(&(i, true)) {
                self.queue.push_back((i, false))
            }
        }
        self.priority = wanted;
        self.dispatch();
    }
    pub fn idle(&self) -> bool {
        self.queue.is_empty() && self.workers.iter().all(|w| w.busy.is_none())
    }
    fn dispatch(&mut self) {
        self.queue.retain(|(i, f)| {
            !self
                .workers
                .iter()
                .any(|w| matches!(&w.busy,Some((j,full,c)) if i==j&&(*full||!*f)&&!c.load(Relaxed)))
        });
        for w in &mut self.workers {
            if w.busy.is_some() {
                continue;
            }
            let Some((idx, full)) = self.queue.pop_front() else {
                break;
            };
            let cancel = Arc::new(AtomicBool::new(false));
            w.busy = Some((idx, full, cancel.clone()));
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
}
