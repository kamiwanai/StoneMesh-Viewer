//! Pure UI state for the opt-in GLB/glTF rig overlay.
//!
//! No Win32 or graphics types here: layout, clip/time stepping, hierarchy text
//! and model-space mapping stay testable without the viewer window.
use crate::rig::{self, Pose, Rig, RigError};
use std::collections::HashSet;
use std::path::Path;

pub const MAX_OVERLAY_LINES: usize = 14;
pub const RIG_FRAME_MS: u32 = 16;
pub const MAX_STEP_SECONDS: f32 = 0.25;

pub fn supports_rig(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "glb" | "gltf"))
}

pub fn is_fbx(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("fbx"))
}

/// A rig worker result is accepted only while rig mode is still active for
/// the same generation and selected file, and was not cancelled.
pub fn accepts_completion(
    rig_mode: bool,
    cancelled: bool,
    loading: Option<(u64, &Path)>,
    current_path: Option<&Path>,
    generation: u64,
    path: &Path,
) -> bool {
    rig_mode && !cancelled && loading == Some((generation, path)) && current_path == Some(path)
}

pub fn selected_skin(rig: &Rig) -> Option<usize> {
    rig.meshes
        .first()
        .map(|mesh| mesh.skin)
        .filter(|skin| *skin < rig.skins.len())
        .or_else(|| (!rig.skins.is_empty()).then_some(0))
}

/// The static scene is normalized by `graphics::normalize` with the source
/// model bounds. Rig positions use the same source/world space, so this maps
/// them into that normalized space and keeps the same camera/scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigFrame {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub span: f32,
}

impl RigFrame {
    pub fn from_bounds(min: [f32; 3], max: [f32; 3], dimensions: [f32; 3]) -> Option<Self> {
        let finite = min
            .iter()
            .chain(max.iter())
            .chain(dimensions.iter())
            .all(|value| value.is_finite());
        let span = dimensions.iter().copied().fold(0.0f32, f32::max);
        (finite && span > 1e-30).then_some(Self { min, max, span })
    }

    pub fn normalize(&self, p: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0; 3];
        for i in 0..3 {
            out[i] = (2.0 * p[i] - self.min[i] - self.max[i]) / self.span;
        }
        out
    }
}

fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(48)
        .collect();
    if cleaned.trim().is_empty() {
        "(unnamed)".into()
    } else {
        cleaned
    }
}

/// Compact joint hierarchy (or node hierarchy when there is no skin).
pub fn hierarchy_lines(rig: &Rig, skin: Option<usize>, limit: usize) -> Vec<String> {
    let joints: Option<HashSet<usize>> = skin
        .and_then(|index| rig.skins.get(index))
        .map(|skin| skin.joints.iter().copied().collect());
    let mut out = Vec::new();
    let mut total = 0usize;
    for &node in &rig.order {
        if let Some(joints) = &joints {
            if !joints.contains(&node) {
                continue;
            }
        }
        total += 1;
        if out.len() >= limit {
            continue;
        }
        let mut depth = 0usize;
        let mut parent = rig.nodes.get(node).and_then(|n| n.parent);
        let mut guard = 0usize;
        while let Some(index) = parent {
            if joints.as_ref().map_or(true, |set| set.contains(&index)) {
                depth += 1;
            }
            parent = rig.nodes.get(index).and_then(|n| n.parent);
            guard += 1;
            if guard > rig::MAX_HIERARCHY_DEPTH {
                break;
            }
        }
        out.push(format!(
            "{}{}",
            "  ".repeat(depth.min(8)),
            clean_name(&rig.nodes[node].name)
        ));
    }
    if total > limit {
        out.push(format!("... +{} more", total - limit));
    }
    out
}

/// Precomputes `(joint, nearest joint ancestor)` links once per load.
pub fn skeleton_links(rig: &Rig, skin: usize) -> Vec<(usize, usize)> {
    let Some(skin) = rig.skins.get(skin) else {
        return Vec::new();
    };
    let joints: HashSet<usize> = skin.joints.iter().copied().collect();
    let mut links = Vec::with_capacity(skin.joints.len());
    for &joint in &skin.joints {
        let mut parent = rig.nodes.get(joint).and_then(|node| node.parent);
        let mut depth = 0usize;
        while let Some(candidate) = parent {
            if joints.contains(&candidate) {
                links.push((joint, candidate));
                break;
            }
            parent = rig.nodes.get(candidate).and_then(|node| node.parent);
            depth += 1;
            if depth > rig::MAX_HIERARCHY_DEPTH {
                break;
            }
        }
    }
    links
}

/// Reuses `out` so playback does not allocate a new mapped buffer per frame.
pub fn skeleton_vertices(
    rig: &Rig,
    links: &[(usize, usize)],
    pose: &Pose,
    frame: &RigFrame,
    out: &mut Vec<[f32; 3]>,
) -> Result<(), RigError> {
    if pose.global.len() != rig.nodes.len() {
        return Err(RigError::InvalidPose);
    }
    out.clear();
    let needed = links.len().saturating_mul(2);
    if out.capacity() < needed {
        out.try_reserve_exact(needed)
            .map_err(|_| RigError::InvalidNumericData)?;
    }
    for &(joint, parent) in links {
        let from = rig::origin(pose.global.get(joint).ok_or(RigError::InvalidPose)?);
        let to = rig::origin(pose.global.get(parent).ok_or(RigError::InvalidPose)?);
        out.push(frame.normalize(from));
        out.push(frame.normalize(to));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigPlayback {
    pub clip: usize,
    pub time: f32,
    pub playing: bool,
}

impl RigPlayback {
    pub fn new(clip_count: usize, duration: f32) -> Self {
        Self {
            clip: 0,
            time: 0.0,
            playing: clip_count > 0 && duration.is_finite() && duration > 0.0,
        }
    }

    pub fn duration(rig: &Rig, clip: usize) -> f32 {
        rig.clips
            .get(clip)
            .map(|clip| clip.duration)
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .unwrap_or(0.0)
    }

    /// Returns true when the sampled time changed.
    pub fn advance(&mut self, dt: f32, duration: f32) -> bool {
        if !self.playing || !duration.is_finite() || duration <= 0.0 {
            return false;
        }
        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        let dt = dt.min(MAX_STEP_SECONDS);
        let next = (self.time.clamp(0.0, duration) + dt) % duration;
        if (next - self.time).abs() <= f32::EPSILON {
            return false;
        }
        self.time = next;
        true
    }

    pub fn seek(&mut self, fraction: f32, duration: f32) -> bool {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let next = if duration.is_finite() && duration > 0.0 {
            (fraction * duration).clamp(0.0, duration)
        } else {
            0.0
        };
        if (next - self.time).abs() <= f32::EPSILON {
            return false;
        }
        self.time = next;
        true
    }

    pub fn toggle(&mut self, duration: f32) -> bool {
        if !duration.is_finite() || duration <= 0.0 {
            self.playing = false;
            return false;
        }
        self.playing = !self.playing;
        self.playing
    }
}

pub fn step_clip(current: usize, count: usize, delta: isize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(((current as isize + delta).rem_euclid(count as isize)) as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn right(self) -> i32 {
        self.left + self.width
    }

    pub fn bottom(self) -> i32 {
        self.top + self.height
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right() && y >= self.top && y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RigLayout {
    pub panel: Rect,
    pub bar: Rect,
    pub prev: Rect,
    pub next: Rect,
    pub play: Rect,
    pub timeline: Rect,
    pub gif: Rect,
    pub gif_base: Rect,
    pub gif_status: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RigHit {
    None,
    Panel,
    PrevClip,
    NextClip,
    PlayPause,
    Timeline,
    ExportGif,
    GifBase,
}

pub fn layout(w: i32, h: i32, line_count: usize) -> RigLayout {
    // Leave the GIF row above the existing bottom model statistics.
    let bar_top = (h - 99).max(42);
    let panel = Rect {
        left: 10,
        top: 42,
        width: (w - 20).clamp(0, 320),
        height: (34 + line_count as i32 * 18)
            .clamp(34, 420)
            .min((bar_top - 42 - 26).max(34)),
    };
    let bar = Rect {
        left: 10,
        top: bar_top,
        width: (w - 20).clamp(0, 560),
        height: 34,
    };
    let left = bar.left + 4;
    let right = (bar.right() - 4).max(left);
    let play_w = 64.min(right - left);
    let play = Rect {
        left,
        top: bar.top + 3,
        width: play_w,
        height: 28,
    };
    let prev_left = (play.right() + 4).min(right);
    let prev = Rect {
        left: prev_left,
        top: bar.top + 3,
        width: (prev_left + 28).min(right) - prev_left,
        height: 28,
    };
    let next_left = (prev.right() + 4).min(right);
    let next = Rect {
        left: next_left,
        top: bar.top + 3,
        width: (next_left + 28).min(right) - next_left,
        height: 28,
    };
    let timeline_left = next.right() + 8;
    let timeline = Rect {
        left: timeline_left.min(right),
        top: bar.top + 10,
        width: (right - timeline_left).max(0),
        height: 14,
    };
    let gif_top = bar.bottom() + 2;
    let gif_h = (h - 28 - gif_top).clamp(0, 26);
    let gif = Rect {
        left,
        top: gif_top,
        width: ((right - left) / 2).clamp(0, 116),
        height: gif_h,
    };
    let base_left = (gif.right() + 4).min(right);
    let gif_base = Rect {
        left: base_left,
        top: gif_top,
        width: (right - base_left).clamp(0, 180),
        height: gif_h,
    };
    let status_left = (gif_base.right() + 4).min(right);
    let gif_status = Rect {
        left: status_left,
        top: gif_top,
        width: (right - status_left).max(0),
        height: gif_h,
    };
    RigLayout {
        panel,
        bar,
        prev,
        next,
        play,
        timeline,
        gif,
        gif_base,
        gif_status,
    }
}

pub fn hit_test(layout: &RigLayout, x: i32, y: i32) -> RigHit {
    if layout.play.contains(x, y) {
        return RigHit::PlayPause;
    }
    if layout.prev.contains(x, y) {
        return RigHit::PrevClip;
    }
    if layout.next.contains(x, y) {
        return RigHit::NextClip;
    }
    if layout.timeline.width > 0 && layout.timeline.contains(x, y) {
        return RigHit::Timeline;
    }
    if layout.gif.contains(x, y) {
        return RigHit::ExportGif;
    }
    if layout.gif_base.contains(x, y) {
        return RigHit::GifBase;
    }
    if layout.panel.contains(x, y) {
        return RigHit::Panel;
    }
    RigHit::None
}

pub fn timeline_fraction(timeline: Rect, x: i32) -> f32 {
    if timeline.width <= 0 {
        return 0.0;
    }
    ((x - timeline.left) as f32 / timeline.width as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::{Channel, ChannelValues, Clip, Interpolation, Node, Property, Skin, TRS};

    fn node(name: &str, children: Vec<usize>, translation: [f32; 3]) -> Node {
        Node::new(
            name,
            children,
            TRS {
                translation,
                ..TRS::default()
            },
        )
    }

    fn sample_rig() -> Rig {
        let nodes = vec![
            node("root", vec![2], [0.0, 0.0, 0.0]),
            node("helper", vec![], [1.0, 0.0, 0.0]),
            node("arm", vec![1], [0.0, 2.0, 0.0]),
        ];
        let skin = Skin {
            name: "skin".into(),
            joints: vec![0, 2, 1],
            inverse_bind: vec![rig::IDENTITY, rig::IDENTITY, rig::IDENTITY],
            skeleton: Some(0),
        };
        let clip = Clip {
            name: "wave".into(),
            channels: vec![Channel {
                node: 1,
                property: Property::Translation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 2.0],
                values: ChannelValues::Vec3(vec![[1.0, 0.0, 0.0], [3.0, 0.0, 0.0]]),
            }],
            duration: 0.0,
        };
        Rig::new(nodes, vec![skin], vec![clip], vec![]).unwrap()
    }

    #[test]
    fn supports_only_gltf_and_reports_fbx_separately() {
        for path in ["a.glb", "A.GLTF", r"dir\b.Glb"] {
            assert!(supports_rig(Path::new(path)), "{path}");
        }
        for path in ["a.fbx", "a.obj", "a", "a.gltf.bak"] {
            assert!(!supports_rig(Path::new(path)), "{path}");
        }
        assert!(is_fbx(Path::new("A.FBX")));
        assert!(!is_fbx(Path::new("a.glb")));
    }

    #[test]
    fn completion_requires_active_mode_current_file_and_generation() {
        let a = Path::new("a.glb");
        let b = Path::new("b.glb");
        assert!(accepts_completion(true, false, Some((7, a)), Some(a), 7, a));
        assert!(!accepts_completion(
            false,
            false,
            Some((7, a)),
            Some(a),
            7,
            a
        ));
        assert!(!accepts_completion(true, true, Some((7, a)), Some(a), 7, a));
        assert!(!accepts_completion(
            true,
            false,
            Some((6, a)),
            Some(a),
            7,
            a
        ));
        assert!(!accepts_completion(
            true,
            false,
            Some((7, a)),
            Some(b),
            7,
            a
        ));
        assert!(!accepts_completion(true, false, None, Some(a), 7, a));
    }

    #[test]
    fn frame_mapping_matches_model_normalization_and_reuses_buffer() {
        let frame =
            RigFrame::from_bounds([-2.0, 0.0, 1.0], [4.0, 6.0, 5.0], [6.0, 6.0, 4.0]).unwrap();
        assert_eq!(frame.normalize([1.0, 3.0, 3.0]), [0.0, 0.0, 0.0]);
        let corner = frame.normalize([4.0, 6.0, 5.0]);
        assert!((corner[0] - 1.0).abs() < 1e-5 && (corner[1] - 1.0).abs() < 1e-5);
        assert!((corner[2] - 2.0 / 3.0).abs() < 1e-5);
        assert!(RigFrame::from_bounds([0.0; 3], [0.0; 3], [0.0; 3]).is_none());
        assert!(RigFrame::from_bounds([f32::NAN; 3], [1.0; 3], [1.0; 3]).is_none());

        let rig = sample_rig();
        let skin = selected_skin(&rig);
        assert_eq!(skin, Some(0));
        let pose = rig.pose(0, 1.0).unwrap();
        let links = skeleton_links(&rig, 0);
        assert_eq!(links.len(), 2);
        let mut points = vec![[9.0; 3]; 32];
        let capacity = points.capacity();
        skeleton_vertices(&rig, &links, &pose, &frame, &mut points).unwrap();
        assert_eq!(capacity, points.capacity(), "mapped buffer must be reused");
        assert_eq!(points.len(), 4);
        let expected = frame.normalize([2.0, 2.0, 0.0]);
        assert!(points.iter().any(|p| {
            (p[0] - expected[0]).abs() < 1e-5
                && (p[1] - expected[1]).abs() < 1e-5
                && (p[2] - expected[2]).abs() < 1e-5
        }));
        let core_lines = rig.skeleton_lines(0, &pose).unwrap();
        let mut mapped = Vec::new();
        for (from, to) in core_lines {
            mapped.push(frame.normalize(from));
            mapped.push(frame.normalize(to));
        }
        assert_eq!(points.len(), mapped.len());
        for (a, b) in points.iter().zip(&mapped) {
            for i in 0..3 {
                assert!((a[i] - b[i]).abs() < 1e-5, "{a:?} != {b:?}");
            }
        }
    }

    #[test]
    fn hierarchy_lists_only_joints_with_indent_depth_and_cap() {
        let rig = sample_rig();
        let lines = hierarchy_lines(&rig, Some(0), 10);
        assert_eq!(lines, ["root", "  arm", "    helper"]);
        let lines = hierarchy_lines(&rig, Some(0), 2);
        assert_eq!(lines, ["root", "  arm", "... +1 more"]);
        let nodes = hierarchy_lines(&rig, None, 10);
        assert_eq!(nodes, ["root", "  arm", "    helper"]);
    }

    #[test]
    fn playback_wraps_clamps_seeks_and_toggles() {
        let mut playback = RigPlayback::new(1, 2.0);
        assert!(playback.playing);
        assert!(playback.advance(2.5, 2.0));
        assert!((playback.time - MAX_STEP_SECONDS).abs() < 1e-5);
        assert!(playback.seek(0.9, 1.0));
        assert!(playback.advance(0.2, 1.0));
        assert!((playback.time - 0.1).abs() < 1e-5);
        assert!(!playback.advance(f32::NAN, 2.0));
        assert!(!playback.advance(0.0, 2.0));
        assert!(playback.seek(-0.5, 2.0));
        assert_eq!(playback.time, 0.0);
        assert!(playback.seek(2.0, 2.0));
        assert_eq!(playback.time, 2.0);
        assert!(playback.seek(1.0, 0.0));
        assert_eq!(playback.time, 0.0);
        assert!(!playback.seek(1.0, 0.0));
        assert!(!playback.toggle(2.0));
        assert!(playback.toggle(2.0));
        assert!(!playback.toggle(2.0));
        assert!(!playback.advance(0.01, 0.0));
        assert!(!playback.toggle(0.0));
        assert!(!playback.playing);
        assert_eq!(RigPlayback::new(0, 2.0).playing, false);
        assert_eq!(step_clip(0, 3, -1), Some(2));
        assert_eq!(step_clip(2, 3, 1), Some(0));
        assert_eq!(step_clip(0, 0, 1), None);
    }

    #[test]
    fn layout_keeps_controls_inside_bar_and_hit_tests_them() {
        for w in [320, 480, 800, 1000, 1440] {
            for h in [360, 700, 1080] {
                let l = layout(w, h, 8);
                for r in [
                    l.bar,
                    l.prev,
                    l.next,
                    l.play,
                    l.timeline,
                    l.panel,
                    l.gif,
                    l.gif_base,
                    l.gif_status,
                ] {
                    assert!(r.left >= 0 && r.right() <= w, "w={w} h={h} {r:?}");
                    assert!(r.top >= 0 && r.bottom() <= h, "w={w} h={h} {r:?}");
                }
                assert!(l.play.width > 0 && l.prev.width > 0 && l.next.width > 0);
                assert!(l.timeline.width > 0);
                assert!(l.panel.bottom() <= l.bar.top - 24);
                assert!(l.gif.bottom() <= h - 28);
                let buttons = [
                    l.play,
                    l.prev,
                    l.next,
                    l.timeline,
                    l.gif,
                    l.gif_base,
                    l.gif_status,
                ];
                for (i, a) in buttons.iter().enumerate() {
                    for b in buttons.iter().skip(i + 1) {
                        assert!(
                            a.right() <= b.left
                                || b.right() <= a.left
                                || a.bottom() <= b.top
                                || b.bottom() <= a.top,
                            "overlap {a:?} {b:?}"
                        );
                    }
                }
                assert_eq!(
                    hit_test(&l, l.play.left + 1, l.play.top + 1),
                    RigHit::PlayPause
                );
                assert_eq!(
                    hit_test(&l, l.prev.left + 1, l.prev.top + 1),
                    RigHit::PrevClip
                );
                assert_eq!(
                    hit_test(&l, l.next.left + 1, l.next.top + 1),
                    RigHit::NextClip
                );
                assert_eq!(
                    hit_test(&l, l.timeline.left + 1, l.timeline.top + 1),
                    RigHit::Timeline
                );
                assert_eq!(
                    hit_test(&l, l.panel.left + 1, l.panel.top + 1),
                    RigHit::Panel
                );
                assert_eq!(
                    hit_test(&l, l.gif.left + 1, l.gif.top + 1),
                    RigHit::ExportGif
                );
                assert_eq!(
                    hit_test(&l, l.gif_base.left + 1, l.gif_base.top + 1),
                    RigHit::GifBase
                );
                assert_eq!(hit_test(&l, w - 1, h - 1), RigHit::None);
            }
        }
        let l = layout(600, 500, 0);
        assert_eq!(timeline_fraction(l.timeline, l.timeline.left), 0.0);
        assert_eq!(timeline_fraction(l.timeline, l.timeline.right()), 1.0);
        assert!(
            (timeline_fraction(l.timeline, l.timeline.left + l.timeline.width / 2) - 0.5).abs()
                < 0.02
        );
        let narrow = layout(120, 200, 4);
        assert!(narrow.bar.right() <= 120 && narrow.panel.right() <= 120);
    }
}
