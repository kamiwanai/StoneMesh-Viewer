//! Bounded, streaming animated GIF writer. No desktop capture or intermediate frame files.
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, ErrorKind, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows::{
    core::PCWSTR,
    Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MOVE_FILE_FLAGS,
    },
};

pub const LONG_SIDE: u32 = 512;
const FPS: f64 = 12.0;
const MAX_FRAMES: u32 = 360;
const MAX_SECONDS: f32 = 600.0;
const QUANTIZATION_SPEED: i32 = 15;

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub size: (u32, u32),
    pub frames: u32,
    duration: f32,
    centiseconds: u32,
}
impl Plan {
    pub fn new(duration: f32, viewport: (u32, u32)) -> Option<Self> {
        let (w, h) = viewport;
        if w == 0 || h == 0 || !duration.is_finite() || duration <= 0.0 || duration > MAX_SECONDS {
            return None;
        }
        let scale = (LONG_SIDE as f64 / w.max(h) as f64).min(1.0);
        let size = (
            ((w as f64 * scale).round() as u32).max(1),
            ((h as f64 * scale).round() as u32).max(1),
        );
        let centiseconds = ((f64::from(duration) * 100.0).round() as u32).max(2);
        // Keep delays >= 2 cs (many GIF players clamp shorter delays) and
        // spread rounding over the whole animation instead of drifting per frame.
        let frames = ((f64::from(duration) * FPS).ceil() as u32)
            .clamp(1, MAX_FRAMES)
            .min(centiseconds / 2);
        Some(Self {
            size,
            frames,
            duration,
            centiseconds,
        })
    }
    pub fn sample(self, index: u32) -> (f32, u16) {
        debug_assert!(index < self.frames);
        let boundary = |i: u32| {
            (u64::from(i) * u64::from(self.centiseconds) + u64::from(self.frames) / 2)
                / u64::from(self.frames)
        };
        let delay = (boundary(index + 1) - boundary(index)) as u16;
        (self.duration * index as f32 / self.frames as f32, delay)
    }
}

pub fn default_name(model: &Path, clip: &str) -> String {
    let stem = model.file_stem().unwrap_or_default().to_string_lossy();
    let safe = |s: &str| {
        s.chars()
            .take(90)
            .map(|c| {
                if c.is_control() || "<>:\"/\\|?*".contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect::<String>()
            .trim_end_matches(['.', ' '])
            .to_owned()
    };
    format!(
        "{} - {}.gif",
        safe(&stem),
        safe(if clip.trim().is_empty() {
            "Animation"
        } else {
            clip
        })
    )
}

pub struct Writer {
    encoder: Option<Encoder<BufWriter<File>>>,
    temp: PathBuf,
    destination: PathBuf,
    replace: bool,
    size: (u32, u32),
}
impl Writer {
    pub fn new(destination: PathBuf, size: (u32, u32), replace: bool) -> Result<Self, String> {
        if destination
            .extension()
            .and_then(|x| x.to_str())
            .is_none_or(|x| !x.eq_ignore_ascii_case("gif"))
            || size.0 == 0
            || size.1 == 0
            || size.0.max(size.1) > LONG_SIDE
        {
            return Err("Invalid GIF output".into());
        }
        let parent = destination.parent().ok_or("Missing destination folder")?;
        for i in 0..64 {
            let temp = parent.join(format!(".stonemesh-gif-{}-{i}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => {
                    let mut out = Self {
                        encoder: None,
                        temp,
                        destination,
                        replace,
                        size,
                    };
                    let mut encoder =
                        Encoder::new(BufWriter::new(file), size.0 as u16, size.1 as u16, &[])
                            .map_err(|e| e.to_string())?;
                    encoder
                        .set_repeat(Repeat::Infinite)
                        .map_err(|e| e.to_string())?;
                    out.encoder = Some(encoder);
                    return Ok(out);
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("Could not reserve temporary GIF file".into())
    }
    pub fn write(&mut self, pixels: &mut [u8], delay: u16) -> Result<(), String> {
        if pixels.len() != self.size.0 as usize * self.size.1 as usize * 4 || delay == 0 {
            return Err("Invalid GIF frame".into());
        }
        // The viewport has a black background, not a transparent canvas.
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        let mut frame = Frame::from_rgba_speed(
            self.size.0 as u16,
            self.size.1 as u16,
            pixels,
            QUANTIZATION_SPEED,
        );
        frame.delay = delay;
        frame.dispose = DisposalMethod::Keep;
        self.encoder
            .as_mut()
            .ok_or("GIF encoder is closed")?
            .write_frame(&frame)
            .map_err(|e| e.to_string())
    }
    pub fn finish(mut self) -> Result<(), String> {
        let mut file = self
            .encoder
            .take()
            .ok_or("GIF encoder is closed")?
            .into_inner()
            .map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.get_ref().sync_all().map_err(|e| e.to_string())?;
        drop(file);
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let source = wide(&self.temp);
        let dest = wide(&self.destination);
        // Only replace an output that already existed after the overwrite-confirming dialog.
        // A new file created by another process during export must not be overwritten.
        let flags = MOVEFILE_WRITE_THROUGH
            | if self.replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                MOVE_FILE_FLAGS(0)
            };
        unsafe { MoveFileExW(PCWSTR(source.as_ptr()), PCWSTR(dest.as_ptr()), flags) }
            .map_err(|e| e.to_string())?;
        self.temp.clear();
        Ok(())
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.encoder.take());
        if !self.temp.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.temp);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_duration_and_aspect_with_bounds() {
        for duration in [0.01, 0.12, 1.237, 24.32, 600.0] {
            let p = Plan::new(duration, (1920, 1080)).unwrap();
            assert_eq!(p.size, (512, 288));
            assert!(p.frames <= MAX_FRAMES && p.frames >= 1);
            let sum = (0..p.frames)
                .map(|i| {
                    let (time, d) = p.sample(i);
                    assert!(time < duration && d >= 2);
                    u32::from(d)
                })
                .sum::<u32>();
            assert_eq!(sum, p.centiseconds);
        }
        assert!(Plan::new(f32::NAN, (100, 100)).is_none());
        assert!(Plan::new(0.0, (100, 100)).is_none());
        assert!(Plan::new(601.0, (100, 100)).is_none());
        assert!(Plan::new(1.0, (0, 100)).is_none());
    }
    #[test]
    fn filename_is_safe_and_named() {
        assert_eq!(
            default_name(Path::new("Hero.glb"), "Run:/1"),
            "Hero - Run__1.gif"
        );
    }
    #[test]
    fn writer_is_looping_multiframe_and_abort_preserves_existing() {
        let root = std::env::temp_dir().join(format!("stonemesh-gif-test-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("test.gif");
        let mut writer = Writer::new(destination.clone(), (4, 4), false).unwrap();
        writer.write(&mut [255, 0, 0, 255].repeat(16), 8).unwrap();
        writer.write(&mut [0, 255, 0, 255].repeat(16), 9).unwrap();
        assert!(!destination.exists());
        writer.finish().unwrap();
        let saved = std::fs::read(&destination).unwrap();
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        let mut decoded = options.read_info(std::io::Cursor::new(&saved)).unwrap();
        assert_eq!(decoded.repeat(), Repeat::Infinite);
        let first = decoded.read_next_frame().unwrap().unwrap().clone();
        let second = decoded.read_next_frame().unwrap().unwrap().clone();
        assert_eq!((first.delay, second.delay), (8, 9));
        assert_ne!(first.buffer, second.buffer);
        assert!(decoded.read_next_frame().unwrap().is_none());
        let mut abandoned = Writer::new(destination.clone(), (4, 4), true).unwrap();
        abandoned
            .write(&mut [0, 0, 255, 255].repeat(16), 10)
            .unwrap();
        drop(abandoned);
        assert_eq!(std::fs::read(&destination).unwrap(), saved);
        let mut raced = Writer::new(destination.clone(), (4, 4), false).unwrap();
        raced.write(&mut [0, 0, 255, 255].repeat(16), 10).unwrap();
        assert!(raced.finish().is_err());
        assert_eq!(std::fs::read(&destination).unwrap(), saved);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_file(destination).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
