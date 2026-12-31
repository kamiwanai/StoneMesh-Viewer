#![allow(dead_code)]
//! On-demand CPU skeleton, animation sampling and skinning.
//!
//! This module has no glTF or Win32 dependency so it can be tested standalone.
//! `gltf_rig` is the adapter for GLB/glTF bytes; UI/renderer integration is
//! intentionally separate from loading and pose evaluation.
//!
//! Integration contract (not yet wired to UI/renderer):
//! 1. Only when the user enables rig/animation inspection, read source bytes
//!    and call `gltf_rig::load_gltf_rig(data, parent)`; never call it during
//!    ordinary static browsing.
//! 2. Keep `Rig` separate from the static `Model`; clip names and durations
//!    come from `rig.clips`, and `rig.pose(clip, time)` clamps `time`.
//! 3. `skeleton_lines(skin, &pose)` gives joint segments,
//!    `joint_matrices(skin, &pose)` gives skinning matrices, and
//!    `deform(mesh, &pose)` gives world-space deformed positions with
//!    `SkinnedMesh::indices` as triangles and `material` as the material hint.
//!    `new_checked`, `deform_checked` and `deform_mesh_checked` take a
//!    cancellation callback for long validation/deform work.
//! 4. Per glTF, a skinned mesh node's own transform is not applied; render
//!    deformed positions directly. Static loader/compare/preview paths stay
//!    unchanged.
//! 5. Unsupported inputs are explicit errors: CUBICSPLINE, morph weights,
//!    JOINTS_n/WEIGHTS_n beyond set 0, matrix-targeted animation, non-triangle
//!    skinned primitives, and FBX. Total channels, skin joints, keyframes,
//!    vertices and triangles have checked caps.
//!
//! Matrices are column-major `[[column][row]]`, matching `gltf_loader::World`.
use std::collections::HashSet;

pub const MAX_NODES: usize = 65_536;
pub const MAX_SKINS: usize = 4_096;
pub const MAX_MESHES: usize = 65_536;
pub const MAX_CLIPS: usize = 4_096;
pub const MAX_CHANNELS_PER_CLIP: usize = 65_536;
pub const MAX_CHANNELS_TOTAL: usize = 65_536;
pub const MAX_KEYS_PER_CHANNEL: usize = 1_000_000;
pub const MAX_KEYS_TOTAL: usize = 2_000_000;
pub const MAX_RIG_VERTICES: usize = 2_000_000;
pub const MAX_RIG_TRIANGLES: usize = 2_000_000;
pub const MAX_SKIN_JOINTS_TOTAL: usize = 131_072;
pub const MAX_HIERARCHY_DEPTH: usize = 128;
const CHECKPOINT_STRIDE: usize = 16_384;

pub type Mat4 = [[f32; 4]; 4];

pub const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RigError {
    TooManyNodes,
    TooManySkins,
    TooManyJoints,
    TooManyMeshes,
    TooManyClips,
    TooManyChannels,
    TooManyKeys,
    TooManyVertices,
    TooManyTriangles,
    InvalidHierarchy,
    InvalidSkin,
    InvalidClip,
    InvalidMesh,
    InvalidPose,
    InvalidNumericData,
    AnimatedMatrixNode,
    Cancelled,
    ClipOutOfRange,
    SkinOutOfRange,
    MeshOutOfRange,
}

impl std::fmt::Display for RigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for RigError {}

pub fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            out[c][r] =
                a[0][r] * b[c][0] + a[1][r] * b[c][1] + a[2][r] * b[c][2] + a[3][r] * b[c][3];
        }
    }
    out
}

pub fn transform_point(m: &Mat4, p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

pub fn origin(m: &Mat4) -> [f32; 3] {
    [m[3][0], m[3][1], m[3][2]]
}

fn finite3(v: [f32; 3]) -> bool {
    v.iter().all(|x| x.is_finite())
}

fn finite4(v: [f32; 4]) -> bool {
    v.iter().all(|x| x.is_finite())
}

fn finite_mat(m: &Mat4) -> bool {
    m.iter().all(|column| column.iter().all(|x| x.is_finite()))
}

fn tick(
    counter: &mut usize,
    checkpoint: &mut impl FnMut() -> Result<(), RigError>,
) -> Result<(), RigError> {
    *counter += 1;
    if *counter >= CHECKPOINT_STRIDE {
        *counter = 0;
        checkpoint()?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TRS {
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

impl Default for TRS {
    fn default() -> Self {
        Self {
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
        }
    }
}

pub fn trs_matrix(trs: &TRS) -> Mat4 {
    let t = trs.translation;
    let s = trs.scale;
    let [x, y, z, w] = trs.rotation;
    let (xx, yy, zz) = (x * x, y * y, z * z);
    let (xy, xz, yz) = (x * y, x * z, y * z);
    let (wx, wy, wz) = (w * x, w * y, w * z);
    [
        [
            (1.0 - 2.0 * (yy + zz)) * s[0],
            2.0 * (xy + wz) * s[0],
            2.0 * (xz - wy) * s[0],
            0.0,
        ],
        [
            2.0 * (xy - wz) * s[1],
            (1.0 - 2.0 * (xx + zz)) * s[1],
            2.0 * (yz + wx) * s[1],
            0.0,
        ],
        [
            2.0 * (xz + wy) * s[2],
            2.0 * (yz - wx) * s[2],
            (1.0 - 2.0 * (xx + yy)) * s[2],
            0.0,
        ],
        [t[0], t[1], t[2], 1.0],
    ]
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub children: Vec<usize>,
    /// Filled and validated by `Rig::new`.
    pub parent: Option<usize>,
    pub rest: TRS,
    /// glTF nodes that use an explicit matrix cannot be animation targets.
    pub matrix: Option<Mat4>,
}

impl Node {
    pub fn new(name: impl Into<String>, children: Vec<usize>, rest: TRS) -> Self {
        Self {
            name: name.into(),
            children,
            parent: None,
            rest,
            matrix: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Translation,
    Rotation,
    Scale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interpolation {
    Linear,
    Step,
}

#[derive(Clone, Debug)]
pub enum ChannelValues {
    Vec3(Vec<[f32; 3]>),
    Rotation(Vec<[f32; 4]>),
}

#[derive(Clone, Debug)]
pub struct Channel {
    pub node: usize,
    pub property: Property,
    pub interpolation: Interpolation,
    pub times: Vec<f32>,
    pub values: ChannelValues,
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub name: String,
    pub channels: Vec<Channel>,
    /// Recomputed as `max(last key time)` by `Rig::new`.
    pub duration: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sampled {
    Vec3([f32; 3]),
    Rotation([f32; 4]),
}

#[derive(Clone, Debug)]
pub struct Skin {
    pub name: String,
    pub joints: Vec<usize>,
    /// One inverse-bind matrix per joint; identity when the source omits them.
    pub inverse_bind: Vec<Mat4>,
    pub skeleton: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct SkinnedMesh {
    pub name: String,
    /// Node that references this mesh and skin.
    pub node: usize,
    pub skin: usize,
    pub material: Option<usize>,
    pub positions: Vec<[f32; 3]>,
    pub joints: Vec<[u32; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    /// Optional per-vertex UVs matching `positions`, in the same material UV space.
    pub uvs: Option<Vec<[f32; 2]>>,
}

#[derive(Clone, Debug)]
pub struct Pose {
    pub trs: Vec<TRS>,
    pub local: Vec<Mat4>,
    pub global: Vec<Mat4>,
}

#[derive(Clone, Debug)]
pub struct Rig {
    pub nodes: Vec<Node>,
    /// Parent-before-child traversal order, validated by `Rig::new`.
    pub order: Vec<usize>,
    pub skins: Vec<Skin>,
    pub clips: Vec<Clip>,
    pub meshes: Vec<SkinnedMesh>,
}

fn normalize_quat(q: [f32; 4]) -> Option<[f32; 4]> {
    if !finite4(q) {
        return None;
    }
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return None;
    }
    Some([q[0] / len, q[1] / len, q[2] / len, q[3] / len])
}

fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> Result<[f32; 4], RigError> {
    let a = normalize_quat(a).ok_or(RigError::InvalidNumericData)?;
    let mut b = normalize_quat(b).ok_or(RigError::InvalidNumericData)?;
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        dot = -dot;
    }
    let t = t.clamp(0.0, 1.0);
    if dot > 0.9995 {
        return normalize_quat([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ])
        .ok_or(RigError::InvalidNumericData);
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let sin_theta = theta.sin();
    if sin_theta.abs() < 1e-6 {
        return normalize_quat(a).ok_or(RigError::InvalidNumericData);
    }
    let wa = ((1.0 - t) * theta).sin() / sin_theta;
    let wb = (t * theta).sin() / sin_theta;
    normalize_quat([
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ])
    .ok_or(RigError::InvalidNumericData)
}

fn sample_vec3(values: &[[f32; 3]], idx: usize, next: Option<usize>, f: f32) -> [f32; 3] {
    let a = values[idx];
    match next {
        Some(j) => {
            let b = values[j];
            [
                a[0] + (b[0] - a[0]) * f,
                a[1] + (b[1] - a[1]) * f,
                a[2] + (b[2] - a[2]) * f,
            ]
        }
        None => a,
    }
}

/// Samples one channel at `time`, clamped to the channel's key range.
pub fn sample_channel(channel: &Channel, time: f32) -> Result<Sampled, RigError> {
    let times = &channel.times;
    if times.is_empty() {
        return Err(RigError::InvalidClip);
    }
    let value_len = match &channel.values {
        ChannelValues::Vec3(v) => v.len(),
        ChannelValues::Rotation(v) => v.len(),
    };
    if value_len != times.len() {
        return Err(RigError::InvalidClip);
    }
    let t = if time.is_finite() {
        time
    } else if time.is_nan() {
        0.0
    } else if time > 0.0 {
        times[times.len() - 1]
    } else {
        times[0]
    };
    let upper = times.partition_point(|&key| key <= t);
    let idx = upper.saturating_sub(1);
    let next = if idx + 1 < times.len() {
        Some(idx + 1)
    } else {
        None
    };
    let fraction = match (channel.interpolation, next) {
        (Interpolation::Step, _) | (_, None) => 0.0,
        (Interpolation::Linear, Some(j)) => {
            let t0 = times[idx];
            let t1 = times[j];
            if t1 > t0 {
                ((t - t0) / (t1 - t0)).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
    };
    match (&channel.values, channel.property) {
        (ChannelValues::Vec3(values), Property::Translation | Property::Scale) => {
            Ok(Sampled::Vec3(sample_vec3(values, idx, next, fraction)))
        }
        (ChannelValues::Rotation(values), Property::Rotation) => {
            let q = match next {
                Some(j) if channel.interpolation == Interpolation::Linear => {
                    slerp(values[idx], values[j], fraction)?
                }
                _ => normalize_quat(values[idx]).ok_or(RigError::InvalidNumericData)?,
            };
            Ok(Sampled::Rotation(q))
        }
        _ => Err(RigError::InvalidClip),
    }
}

impl Rig {
    pub fn new(
        nodes: Vec<Node>,
        skins: Vec<Skin>,
        clips: Vec<Clip>,
        meshes: Vec<SkinnedMesh>,
    ) -> Result<Self, RigError> {
        Self::new_checked(nodes, skins, clips, meshes, || Ok(()))
    }

    pub fn new_checked(
        mut nodes: Vec<Node>,
        skins: Vec<Skin>,
        mut clips: Vec<Clip>,
        meshes: Vec<SkinnedMesh>,
        mut checkpoint: impl FnMut() -> Result<(), RigError>,
    ) -> Result<Self, RigError> {
        checkpoint()?;
        let mut ops = 0usize;
        if nodes.len() > MAX_NODES {
            return Err(RigError::TooManyNodes);
        }
        if skins.len() > MAX_SKINS {
            return Err(RigError::TooManySkins);
        }
        if meshes.len() > MAX_MESHES {
            return Err(RigError::TooManyMeshes);
        }
        if clips.len() > MAX_CLIPS {
            return Err(RigError::TooManyClips);
        }
        let total_channels = clips.iter().try_fold(0usize, |total, clip| {
            total
                .checked_add(clip.channels.len())
                .filter(|&sum| sum <= MAX_CHANNELS_TOTAL)
        });
        if total_channels.is_none() {
            return Err(RigError::TooManyChannels);
        }
        let total_joints = skins.iter().try_fold(0usize, |total, skin| {
            total
                .checked_add(skin.joints.len())
                .filter(|&sum| sum <= MAX_SKIN_JOINTS_TOTAL)
        });
        if total_joints.is_none() {
            return Err(RigError::TooManyJoints);
        }
        for node in &nodes {
            tick(&mut ops, &mut checkpoint)?;
            if !finite3(node.rest.translation)
                || !finite4(node.rest.rotation)
                || !finite3(node.rest.scale)
            {
                return Err(RigError::InvalidNumericData);
            }
            if node.matrix.as_ref().is_some_and(|m| !finite_mat(m)) {
                return Err(RigError::InvalidNumericData);
            }
        }
        // Rebuild parents from children so callers only construct the tree once.
        for node in &mut nodes {
            node.parent = None;
        }
        let mut parents = vec![None; nodes.len()];
        for i in 0..nodes.len() {
            tick(&mut ops, &mut checkpoint)?;
            let mut seen = HashSet::new();
            for &child in &nodes[i].children {
                if child >= nodes.len() || child == i || !seen.insert(child) {
                    return Err(RigError::InvalidHierarchy);
                }
                if parents[child].replace(i).is_some() {
                    return Err(RigError::InvalidHierarchy);
                }
            }
        }
        for (i, parent) in parents.iter().enumerate() {
            nodes[i].parent = *parent;
        }
        let mut order = Vec::with_capacity(nodes.len());
        let mut state = vec![0u8; nodes.len()];
        fn visit(
            index: usize,
            nodes: &[Node],
            state: &mut [u8],
            order: &mut Vec<usize>,
            depth: usize,
        ) -> Result<(), RigError> {
            if depth > MAX_HIERARCHY_DEPTH || state[index] == 1 {
                return Err(RigError::InvalidHierarchy);
            }
            if state[index] == 2 {
                return Ok(());
            }
            state[index] = 1;
            order.push(index);
            for &child in &nodes[index].children {
                visit(child, nodes, state, order, depth + 1)?;
            }
            state[index] = 2;
            Ok(())
        }
        for i in 0..nodes.len() {
            if parents[i].is_none() {
                visit(i, &nodes, &mut state, &mut order, 0)?;
            }
        }
        if order.len() != nodes.len() {
            return Err(RigError::InvalidHierarchy);
        }
        for skin in &skins {
            tick(&mut ops, &mut checkpoint)?;
            if skin.joints.len() > MAX_NODES || skin.joints.len() != skin.inverse_bind.len() {
                return Err(RigError::InvalidSkin);
            }
            if skin.skeleton.is_some_and(|s| s >= nodes.len()) {
                return Err(RigError::InvalidSkin);
            }
            for (&joint, inverse_bind) in skin.joints.iter().zip(&skin.inverse_bind) {
                tick(&mut ops, &mut checkpoint)?;
                if joint >= nodes.len() {
                    return Err(RigError::InvalidSkin);
                }
                if !finite_mat(inverse_bind) {
                    return Err(RigError::InvalidNumericData);
                }
            }
        }
        let mut total_keys = 0usize;
        for clip in &mut clips {
            tick(&mut ops, &mut checkpoint)?;
            if clip.channels.len() > MAX_CHANNELS_PER_CLIP {
                return Err(RigError::TooManyChannels);
            }
            let mut targets = HashSet::new();
            let mut duration = 0.0f32;
            for channel in &clip.channels {
                tick(&mut ops, &mut checkpoint)?;
                let node = nodes.get(channel.node).ok_or(RigError::InvalidClip)?;
                if node.matrix.is_some() {
                    return Err(RigError::AnimatedMatrixNode);
                }
                if !targets.insert((channel.node, channel.property as u8)) {
                    return Err(RigError::InvalidClip);
                }
                let key_count = channel.times.len();
                if key_count == 0 || key_count > MAX_KEYS_PER_CHANNEL {
                    return Err(RigError::TooManyKeys);
                }
                total_keys = total_keys
                    .checked_add(key_count)
                    .ok_or(RigError::TooManyKeys)?;
                if total_keys > MAX_KEYS_TOTAL {
                    return Err(RigError::TooManyKeys);
                }
                match (channel.property, &channel.values) {
                    (Property::Translation | Property::Scale, ChannelValues::Vec3(values)) => {
                        if values.len() != key_count {
                            return Err(RigError::InvalidClip);
                        }
                        for value in values {
                            tick(&mut ops, &mut checkpoint)?;
                            if !finite3(*value) {
                                return Err(RigError::InvalidClip);
                            }
                        }
                    }
                    (Property::Rotation, ChannelValues::Rotation(values)) => {
                        if values.len() != key_count {
                            return Err(RigError::InvalidClip);
                        }
                        for q in values {
                            tick(&mut ops, &mut checkpoint)?;
                            if normalize_quat(*q).is_none() {
                                return Err(RigError::InvalidNumericData);
                            }
                        }
                    }
                    _ => return Err(RigError::InvalidClip),
                }
                let mut previous: Option<f32> = None;
                for &t in &channel.times {
                    tick(&mut ops, &mut checkpoint)?;
                    if !t.is_finite() || previous.is_some_and(|p| t <= p) {
                        return Err(RigError::InvalidClip);
                    }
                    previous = Some(t);
                }
                if let Some(&last) = channel.times.last() {
                    if last > duration {
                        duration = last;
                    }
                }
            }
            clip.duration = duration.max(0.0);
        }
        let mut total_vertices = 0usize;
        let mut total_triangles = 0usize;
        for mesh in &meshes {
            tick(&mut ops, &mut checkpoint)?;
            if mesh.node >= nodes.len() || mesh.skin >= skins.len() {
                return Err(RigError::InvalidMesh);
            }
            let vertex_count = mesh.positions.len();
            if vertex_count > MAX_RIG_VERTICES
                || mesh.joints.len() != vertex_count
                || mesh.weights.len() != vertex_count
            {
                return Err(RigError::InvalidMesh);
            }
            total_vertices = total_vertices
                .checked_add(vertex_count)
                .ok_or(RigError::TooManyVertices)?;
            if total_vertices > MAX_RIG_VERTICES {
                return Err(RigError::TooManyVertices);
            }
            if mesh
                .uvs
                .as_ref()
                .is_some_and(|uvs| uvs.len() != vertex_count)
            {
                return Err(RigError::InvalidMesh);
            }
            if mesh.indices.len() % 3 != 0 {
                return Err(RigError::InvalidMesh);
            }
            let triangle_count = mesh.indices.len() / 3;
            total_triangles = total_triangles
                .checked_add(triangle_count)
                .ok_or(RigError::TooManyTriangles)?;
            if total_triangles > MAX_RIG_TRIANGLES {
                return Err(RigError::TooManyTriangles);
            }
            let joint_count = skins[mesh.skin].joints.len();
            for (i, position) in mesh.positions.iter().enumerate() {
                tick(&mut ops, &mut checkpoint)?;
                if !finite3(*position) {
                    return Err(RigError::InvalidNumericData);
                }
                let weights = mesh.weights[i];
                let joints = mesh.joints[i];
                let mut sum = 0.0f32;
                for k in 0..4 {
                    if !weights[k].is_finite() || weights[k] < 0.0 {
                        return Err(RigError::InvalidMesh);
                    }
                    if joints[k] as usize >= joint_count {
                        return Err(RigError::InvalidMesh);
                    }
                    sum += weights[k];
                }
                if !sum.is_finite() || sum <= 0.0 {
                    return Err(RigError::InvalidMesh);
                }
            }
            for &index in &mesh.indices {
                tick(&mut ops, &mut checkpoint)?;
                if index as usize >= vertex_count {
                    return Err(RigError::InvalidMesh);
                }
            }
        }
        Ok(Self {
            nodes,
            order,
            skins,
            clips,
            meshes,
        })
    }

    pub fn rest_pose(&self) -> Pose {
        let mut pose = Pose {
            trs: Vec::new(),
            local: Vec::new(),
            global: Vec::new(),
        };
        self.rest_pose_into(&mut pose);
        pose
    }

    /// Reuses `pose` buffers when they already have enough capacity.
    pub fn rest_pose_into(&self, pose: &mut Pose) {
        let Pose { trs, local, global } = pose;
        trs.clear();
        trs.reserve(self.nodes.len());
        for node in &self.nodes {
            trs.push(node.rest);
        }
        self.build_pose_into(trs, local, global);
    }

    pub fn pose(&self, clip_index: usize, time: f32) -> Result<Pose, RigError> {
        let mut pose = Pose {
            trs: Vec::new(),
            local: Vec::new(),
            global: Vec::new(),
        };
        self.pose_into(&mut pose, clip_index, time)?;
        Ok(pose)
    }

    /// Samples a clip into reusable `pose` buffers without per-frame allocation
    /// once warmed. Clip range is validated before `pose` is modified.
    pub fn pose_into(&self, pose: &mut Pose, clip_index: usize, time: f32) -> Result<(), RigError> {
        let clip = self.clips.get(clip_index).ok_or(RigError::ClipOutOfRange)?;
        let Pose { trs, local, global } = pose;
        trs.clear();
        if trs.capacity() < self.nodes.len() {
            trs.try_reserve_exact(self.nodes.len())
                .map_err(|_| RigError::InvalidNumericData)?;
        }
        for node in &self.nodes {
            trs.push(node.rest);
        }
        for channel in &clip.channels {
            let slot = trs.get_mut(channel.node).ok_or(RigError::InvalidClip)?;
            match (channel.property, sample_channel(channel, time)?) {
                (Property::Translation, Sampled::Vec3(v)) => slot.translation = v,
                (Property::Scale, Sampled::Vec3(v)) => slot.scale = v,
                (Property::Rotation, Sampled::Rotation(q)) => slot.rotation = q,
                _ => return Err(RigError::InvalidClip),
            }
        }
        self.build_pose_into(trs, local, global);
        Ok(())
    }

    fn build_pose_into(&self, trs: &[TRS], local: &mut Vec<Mat4>, global: &mut Vec<Mat4>) {
        local.clear();
        local.reserve(self.nodes.len());
        for (i, node) in self.nodes.iter().enumerate() {
            local.push(node.matrix.unwrap_or_else(|| trs_matrix(&trs[i])));
        }
        global.clear();
        global.reserve(self.nodes.len());
        global.resize(self.nodes.len(), IDENTITY);
        for &i in &self.order {
            global[i] = match self.nodes[i].parent {
                Some(parent) => {
                    let parent_global = global[parent];
                    mul(&parent_global, &local[i])
                }
                None => local[i],
            };
        }
    }

    /// glTF skinning matrix per joint: `global(joint) * inverseBind(joint)`.
    /// The mesh node transform is intentionally not part of this product.
    pub fn joint_matrices(&self, skin_index: usize, pose: &Pose) -> Result<Vec<Mat4>, RigError> {
        let mut out = Vec::new();
        self.joint_matrices_into(skin_index, pose, &mut out)?;
        Ok(out)
    }

    pub fn joint_matrices_into(
        &self,
        skin_index: usize,
        pose: &Pose,
        out: &mut Vec<Mat4>,
    ) -> Result<(), RigError> {
        let skin = self.skins.get(skin_index).ok_or(RigError::SkinOutOfRange)?;
        if pose.global.len() != self.nodes.len() {
            return Err(RigError::InvalidPose);
        }
        out.clear();
        if out.capacity() < skin.joints.len() {
            out.try_reserve_exact(skin.joints.len())
                .map_err(|_| RigError::InvalidSkin)?;
        }
        for (&joint, inverse_bind) in skin.joints.iter().zip(&skin.inverse_bind) {
            let global = pose.global.get(joint).ok_or(RigError::InvalidPose)?;
            out.push(mul(global, inverse_bind));
        }
        Ok(())
    }

    pub fn deform(&self, mesh_index: usize, pose: &Pose) -> Result<Vec<[f32; 3]>, RigError> {
        self.deform_checked(mesh_index, pose, || Ok(()))
    }

    pub fn deform_checked(
        &self,
        mesh_index: usize,
        pose: &Pose,
        checkpoint: impl FnMut() -> Result<(), RigError>,
    ) -> Result<Vec<[f32; 3]>, RigError> {
        let mesh = self
            .meshes
            .get(mesh_index)
            .ok_or(RigError::MeshOutOfRange)?;
        let matrices = self.joint_matrices(mesh.skin, pose)?;
        deform_mesh_checked(mesh, &matrices, checkpoint)
    }

    pub fn deform_into(
        &self,
        mesh_index: usize,
        pose: &Pose,
        out: &mut Vec<[f32; 3]>,
    ) -> Result<(), RigError> {
        let mesh = self
            .meshes
            .get(mesh_index)
            .ok_or(RigError::MeshOutOfRange)?;
        let matrices = self.joint_matrices(mesh.skin, pose)?;
        deform_mesh_into(mesh, &matrices, out)
    }

    /// Skeleton line segments as `(joint position, nearest joint ancestor)`.
    pub fn skeleton_lines(
        &self,
        skin_index: usize,
        pose: &Pose,
    ) -> Result<Vec<([f32; 3], [f32; 3])>, RigError> {
        let skin = self.skins.get(skin_index).ok_or(RigError::SkinOutOfRange)?;
        if pose.global.len() != self.nodes.len() {
            return Err(RigError::InvalidPose);
        }
        let joint_set: HashSet<usize> = skin.joints.iter().copied().collect();
        let mut lines = Vec::with_capacity(skin.joints.len());
        for &joint in &skin.joints {
            let global = pose.global.get(joint).ok_or(RigError::InvalidPose)?;
            let from = origin(global);
            let mut parent = self.nodes.get(joint).and_then(|node| node.parent);
            let mut depth = 0usize;
            while let Some(candidate) = parent {
                if joint_set.contains(&candidate) {
                    let ancestor = pose.global.get(candidate).ok_or(RigError::InvalidPose)?;
                    lines.push((from, origin(ancestor)));
                    break;
                }
                depth += 1;
                if depth > MAX_HIERARCHY_DEPTH {
                    break;
                }
                parent = self.nodes.get(candidate).and_then(|node| node.parent);
            }
        }
        Ok(lines)
    }
}

/// Deforms positions with per-joint matrices and normalizes each vertex's
/// weights, so non-normalized exporter output still blends correctly.
pub fn deform_mesh(mesh: &SkinnedMesh, joint_matrices: &[Mat4]) -> Result<Vec<[f32; 3]>, RigError> {
    let mut out = Vec::new();
    deform_mesh_into(mesh, joint_matrices, &mut out)?;
    Ok(out)
}

pub fn deform_mesh_into(
    mesh: &SkinnedMesh,
    joint_matrices: &[Mat4],
    out: &mut Vec<[f32; 3]>,
) -> Result<(), RigError> {
    deform_mesh_into_checked(mesh, joint_matrices, out, || Ok(()))
}

pub fn deform_mesh_checked(
    mesh: &SkinnedMesh,
    joint_matrices: &[Mat4],
    checkpoint: impl FnMut() -> Result<(), RigError>,
) -> Result<Vec<[f32; 3]>, RigError> {
    let mut out = Vec::new();
    deform_mesh_into_checked(mesh, joint_matrices, &mut out, checkpoint)?;
    Ok(out)
}

pub fn deform_mesh_into_checked(
    mesh: &SkinnedMesh,
    joint_matrices: &[Mat4],
    out: &mut Vec<[f32; 3]>,
    mut checkpoint: impl FnMut() -> Result<(), RigError>,
) -> Result<(), RigError> {
    checkpoint()?;
    if mesh.positions.len() != mesh.joints.len() || mesh.positions.len() != mesh.weights.len() {
        return Err(RigError::InvalidMesh);
    }
    out.clear();
    if out.capacity() < mesh.positions.len() {
        out.try_reserve_exact(mesh.positions.len())
            .map_err(|_| RigError::InvalidMesh)?;
    }
    let mut ops = 0usize;
    for (i, position) in mesh.positions.iter().enumerate() {
        tick(&mut ops, &mut checkpoint)?;
        let weights = mesh.weights[i];
        let joints = mesh.joints[i];
        let mut sum = 0.0f32;
        for &weight in &weights {
            if !weight.is_finite() || weight < 0.0 {
                return Err(RigError::InvalidMesh);
            }
            sum += weight;
        }
        if !sum.is_finite() || sum <= 0.0 {
            return Err(RigError::InvalidMesh);
        }
        let mut acc = [0.0f32; 3];
        for k in 0..4 {
            let matrix = joint_matrices
                .get(joints[k] as usize)
                .ok_or(RigError::InvalidMesh)?;
            let weight = weights[k];
            if weight == 0.0 {
                continue;
            }
            let p = transform_point(matrix, *position);
            acc[0] += p[0] * weight;
            acc[1] += p[1] * weight;
            acc[2] += p[2] * weight;
        }
        let result = [acc[0] / sum, acc[1] / sum, acc[2] / sum];
        if !finite3(result) {
            return Err(RigError::InvalidNumericData);
        }
        out.push(result);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "{a} != {b}");
    }

    fn approx3(a: [f32; 3], b: [f32; 3]) {
        for i in 0..3 {
            approx(a[i], b[i]);
        }
    }

    fn approx4(a: [f32; 4], b: [f32; 4]) {
        for i in 0..4 {
            approx(a[i], b[i]);
        }
    }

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

    fn translation_matrix(t: [f32; 3]) -> Mat4 {
        trs_matrix(&TRS {
            translation: t,
            ..TRS::default()
        })
    }

    #[test]
    fn rest_pose_uses_hierarchy_trs_and_explicit_matrix() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let child = Node::new(
            "child",
            vec![],
            TRS {
                translation: [0.0, 1.0, 0.0],
                rotation: [0.0, 0.0, half, half],
                scale: [2.0, 2.0, 2.0],
            },
        );
        let root = node("root", vec![0], [1.0, 2.0, 3.0]);
        let rig = Rig::new(vec![child, root], vec![], vec![], vec![]).unwrap();
        assert_eq!(rig.order, vec![1, 0]);
        let pose = rig.rest_pose();
        approx3(origin(&pose.global[1]), [1.0, 2.0, 3.0]);
        approx3(
            transform_point(&pose.global[0], [1.0, 0.0, 0.0]),
            [1.0, 5.0, 3.0],
        );

        let mut matrix_node = node("matrix", vec![], [99.0, 99.0, 99.0]);
        matrix_node.matrix = Some(translation_matrix([5.0, 6.0, 7.0]));
        let rig = Rig::new(vec![matrix_node], vec![], vec![], vec![]).unwrap();
        let pose = rig.rest_pose();
        approx3(
            transform_point(&pose.global[0], [0.0, 0.0, 0.0]),
            [5.0, 6.0, 7.0],
        );
    }

    #[test]
    fn linear_and_step_sampling_respect_keys_duration_and_shortest_slerp() {
        let translation = Channel {
            node: 0,
            property: Property::Translation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0, 2.0],
            values: ChannelValues::Vec3(vec![[0.0; 3], [10.0, 0.0, 0.0], [30.0, 0.0, 0.0]]),
        };
        let clip = Clip {
            name: "move".into(),
            channels: vec![translation.clone()],
            duration: 0.0,
        };
        let rig = Rig::new(
            vec![node("n", vec![], [0.0; 3])],
            vec![],
            vec![clip],
            vec![],
        )
        .unwrap();
        assert_eq!(rig.clips[0].duration, 2.0);
        let at = |t: f32| rig.pose(0, t).unwrap().trs[0].translation;
        approx3(at(-1.0), [0.0; 3]);
        approx3(at(0.5), [5.0, 0.0, 0.0]);
        approx3(at(1.0), [10.0, 0.0, 0.0]);
        approx3(at(1.5), [20.0, 0.0, 0.0]);
        approx3(at(9.0), [30.0, 0.0, 0.0]);

        let mut step = translation;
        step.interpolation = Interpolation::Step;
        assert_eq!(
            sample_channel(&step, 1.0).unwrap(),
            Sampled::Vec3([10.0, 0.0, 0.0])
        );
        assert_eq!(
            sample_channel(&step, 1.99).unwrap(),
            Sampled::Vec3([10.0, 0.0, 0.0])
        );

        let half = std::f32::consts::FRAC_1_SQRT_2;
        let rot = Channel {
            node: 0,
            property: Property::Rotation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 1.0],
            values: ChannelValues::Rotation(vec![[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, -half, -half]]),
        };
        let Sampled::Rotation(q) = sample_channel(&rot, 0.5).unwrap() else {
            panic!("expected rotation");
        };
        let s = 22.5f32.to_radians();
        approx4(q, [0.0, 0.0, s.sin(), s.cos()]);
        let Sampled::Rotation(q) = sample_channel(&rot, 0.0).unwrap() else {
            panic!("expected rotation");
        };
        approx4(q, [0.0, 0.0, 0.0, 1.0]);
        let Sampled::Rotation(q) = sample_channel(&rot, 1.0).unwrap() else {
            panic!("expected rotation");
        };
        approx4(q, [0.0, 0.0, -half, -half]);
    }

    #[test]
    fn pose_applies_rotated_parent_and_step_key() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let nodes = vec![
            node("root", vec![1], [0.0; 3]),
            node("child", vec![], [2.0, 0.0, 0.0]),
        ];
        let clip = Clip {
            name: "turn".into(),
            channels: vec![
                Channel {
                    node: 0,
                    property: Property::Rotation,
                    interpolation: Interpolation::Linear,
                    times: vec![0.0, 1.0],
                    values: ChannelValues::Rotation(vec![
                        [0.0, 0.0, 0.0, 1.0],
                        [0.0, 0.0, half, half],
                    ]),
                },
                Channel {
                    node: 1,
                    property: Property::Translation,
                    interpolation: Interpolation::Step,
                    times: vec![0.0, 1.0],
                    values: ChannelValues::Vec3(vec![[2.0, 0.0, 0.0], [2.0, 3.0, 0.0]]),
                },
            ],
            duration: 0.0,
        };
        let rig = Rig::new(nodes, vec![], vec![clip], vec![]).unwrap();
        assert_eq!(rig.clips[0].duration, 1.0);
        let pose = rig.pose(0, 0.5).unwrap();
        approx3(origin(&pose.global[1]), [2.0 * half, 2.0 * half, 0.0]);
        let pose = rig.pose(0, 1.0).unwrap();
        approx3(origin(&pose.global[1]), [-3.0, 2.0, 0.0]);
        let pose = rig.pose(0, 0.999).unwrap();
        approx3(pose.trs[1].translation, [2.0, 0.0, 0.0]);
    }

    #[test]
    fn skeleton_links_through_non_joint_intermediate_nodes() {
        let nodes = vec![
            node("joint_a", vec![2], [1.0, 0.0, 0.0]),
            node("joint_b", vec![], [1.0, 0.0, 0.0]),
            node("helper", vec![1], [0.0, 0.0, 0.0]),
        ];
        let skin = Skin {
            name: "skin".into(),
            joints: vec![0, 1],
            inverse_bind: vec![IDENTITY, IDENTITY],
            skeleton: Some(0),
        };
        let rig = Rig::new(nodes, vec![skin], vec![], vec![]).unwrap();
        let pose = rig.rest_pose();
        let lines = rig.skeleton_lines(0, &pose).unwrap();
        assert_eq!(lines.len(), 1);
        approx3(lines[0].0, [2.0, 0.0, 0.0]);
        approx3(lines[0].1, [1.0, 0.0, 0.0]);
    }

    #[test]
    fn validation_rejects_cycles_bad_clips_and_unsupported_targets() {
        let cycle = Rig::new(
            vec![node("a", vec![1], [0.0; 3]), node("b", vec![0], [0.0; 3])],
            vec![],
            vec![],
            vec![],
        );
        assert_eq!(cycle.unwrap_err(), RigError::InvalidHierarchy);

        let multi_parent = Rig::new(
            vec![
                node("a", vec![2], [0.0; 3]),
                node("b", vec![2], [0.0; 3]),
                node("c", vec![], [0.0; 3]),
            ],
            vec![],
            vec![],
            vec![],
        );
        assert_eq!(multi_parent.unwrap_err(), RigError::InvalidHierarchy);

        let bad_times = Channel {
            node: 0,
            property: Property::Translation,
            interpolation: Interpolation::Linear,
            times: vec![1.0, 0.0],
            values: ChannelValues::Vec3(vec![[0.0; 3], [1.0, 0.0, 0.0]]),
        };
        let clip = Clip {
            name: "bad".into(),
            channels: vec![bad_times],
            duration: 0.0,
        };
        assert_eq!(
            Rig::new(
                vec![node("n", vec![], [0.0; 3])],
                vec![],
                vec![clip],
                vec![]
            )
            .unwrap_err(),
            RigError::InvalidClip
        );

        let duplicate_times = Channel {
            node: 0,
            property: Property::Translation,
            interpolation: Interpolation::Linear,
            times: vec![0.0, 0.0],
            values: ChannelValues::Vec3(vec![[0.0; 3], [1.0, 0.0, 0.0]]),
        };
        let clip = Clip {
            name: "duplicate".into(),
            channels: vec![duplicate_times],
            duration: 0.0,
        };
        assert_eq!(
            Rig::new(
                vec![node("n", vec![], [0.0; 3])],
                vec![],
                vec![clip],
                vec![]
            )
            .unwrap_err(),
            RigError::InvalidClip
        );

        let mut matrix_node = node("m", vec![], [0.0; 3]);
        matrix_node.matrix = Some(IDENTITY);
        let clip = Clip {
            name: "target".into(),
            channels: vec![Channel {
                node: 0,
                property: Property::Translation,
                interpolation: Interpolation::Linear,
                times: vec![0.0],
                values: ChannelValues::Vec3(vec![[0.0; 3]]),
            }],
            duration: 0.0,
        };
        assert_eq!(
            Rig::new(vec![matrix_node], vec![], vec![clip], vec![]).unwrap_err(),
            RigError::AnimatedMatrixNode
        );

        let zero_rotation = Channel {
            node: 0,
            property: Property::Rotation,
            interpolation: Interpolation::Linear,
            times: vec![0.0],
            values: ChannelValues::Rotation(vec![[0.0; 4]]),
        };
        let clip = Clip {
            name: "zero".into(),
            channels: vec![zero_rotation],
            duration: 0.0,
        };
        assert_eq!(
            Rig::new(
                vec![node("n", vec![], [0.0; 3])],
                vec![],
                vec![clip],
                vec![]
            )
            .unwrap_err(),
            RigError::InvalidNumericData
        );
    }

    #[test]
    fn skinning_uses_inverse_bind_hierarchy_weights_and_skeleton_lines() {
        let nodes = vec![
            node("root", vec![1], [0.0; 3]),
            node("bone", vec![], [10.0, 0.0, 0.0]),
        ];
        let skin = Skin {
            name: "skin".into(),
            joints: vec![0, 1],
            inverse_bind: vec![
                translation_matrix([0.0, 0.0, 0.0]),
                translation_matrix([-10.0, 0.0, 0.0]),
            ],
            skeleton: Some(0),
        };
        let clip = Clip {
            name: "lift".into(),
            channels: vec![Channel {
                node: 1,
                property: Property::Translation,
                interpolation: Interpolation::Linear,
                times: vec![0.0, 1.0],
                values: ChannelValues::Vec3(vec![[10.0, 0.0, 0.0], [20.0, 0.0, 0.0]]),
            }],
            duration: 0.0,
        };
        let mesh = SkinnedMesh {
            name: "skinned".into(),
            node: 0,
            skin: 0,
            material: None,
            positions: vec![[1.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            joints: vec![[0, 1, 0, 0], [1, 0, 0, 0]],
            weights: vec![[0.25, 0.75, 0.0, 0.0], [2.0, 0.0, 0.0, 0.0]],
            indices: vec![0, 1, 0],
            uvs: Some(vec![[0.0, 0.0], [1.0, 1.0]]),
        };
        let rig = Rig::new(nodes, vec![skin], vec![clip], vec![mesh]).unwrap();

        let rest = rig.rest_pose();
        let rest_matrices = rig.joint_matrices(0, &rest).unwrap();
        approx3(
            transform_point(&rest_matrices[0], [1.0, 2.0, 3.0]),
            [1.0, 2.0, 3.0],
        );
        approx3(
            transform_point(&rest_matrices[1], [1.0, 2.0, 3.0]),
            [1.0, 2.0, 3.0],
        );
        let deformed = rig.deform(0, &rest).unwrap();
        approx3(deformed[0], [1.0, 0.0, 0.0]);
        approx3(deformed[1], [0.0, 2.0, 0.0]);

        let arc = rig.skeleton_lines(0, &rest).unwrap();
        assert_eq!(arc.len(), 1);
        approx3(arc[0].0, [10.0, 0.0, 0.0]);
        approx3(arc[0].1, [0.0, 0.0, 0.0]);

        let pose = rig.pose(0, 0.5).unwrap();
        approx3(pose.trs[1].translation, [15.0, 0.0, 0.0]);
        let matrices = rig.joint_matrices(0, &pose).unwrap();
        approx3(origin(&matrices[1]), [5.0, 0.0, 0.0]);
        let deformed = rig.deform(0, &pose).unwrap();
        approx3(deformed[0], [4.75, 0.0, 0.0]);
        approx3(deformed[1], [5.0, 2.0, 0.0]);
        assert_eq!(rig.deform(1, &pose).unwrap_err(), RigError::MeshOutOfRange);
        assert_eq!(rig.pose(1, 0.0).unwrap_err(), RigError::ClipOutOfRange);
        assert_eq!(
            rig.joint_matrices(1, &pose).unwrap_err(),
            RigError::SkinOutOfRange
        );

        // Reusable pose/into variants must match the allocating API and reuse buffers.
        let mut warm = rig.rest_pose();
        let cap = (
            warm.trs.capacity(),
            warm.local.capacity(),
            warm.global.capacity(),
        );
        rig.pose_into(&mut warm, 0, 0.5).unwrap();
        assert_eq!(
            (
                warm.trs.capacity(),
                warm.local.capacity(),
                warm.global.capacity()
            ),
            cap
        );
        approx3(warm.trs[1].translation, [15.0, 0.0, 0.0]);
        assert_eq!(
            rig.pose_into(&mut warm, 1, 0.0).unwrap_err(),
            RigError::ClipOutOfRange
        );
        assert_eq!(warm.trs[1].translation, [15.0, 0.0, 0.0]);

        let mut matrices = Vec::new();
        rig.joint_matrices_into(0, &warm, &mut matrices).unwrap();
        assert_eq!(matrices.len(), 2);
        let mut deformed = Vec::new();
        rig.deform_into(0, &warm, &mut deformed).unwrap();
        approx3(deformed[0], [4.75, 0.0, 0.0]);
        let dcap = deformed.capacity();
        rig.deform_into(0, &warm, &mut deformed).unwrap();
        assert_eq!(deformed.capacity(), dcap);
        let mut delegate = Vec::new();
        deform_mesh_into(&rig.meshes[0], &matrices, &mut delegate).unwrap();
        approx3(delegate[0], [4.75, 0.0, 0.0]);
    }

    #[test]
    fn skinned_mesh_uv_length_is_validated() {
        let nodes = vec![node("root", vec![], [0.0; 3])];
        let skin = Skin {
            name: "skin".into(),
            joints: vec![0],
            inverse_bind: vec![IDENTITY],
            skeleton: None,
        };
        let mesh = SkinnedMesh {
            name: "mesh".into(),
            node: 0,
            skin: 0,
            material: None,
            positions: vec![[0.0; 3]],
            joints: vec![[0, 0, 0, 0]],
            weights: vec![[1.0, 0.0, 0.0, 0.0]],
            indices: vec![0, 0, 0],
            uvs: Some(vec![[0.0, 0.0], [1.0, 1.0]]),
        };
        assert_eq!(
            Rig::new(nodes, vec![skin], vec![], vec![mesh]).unwrap_err(),
            RigError::InvalidMesh
        );
    }

    #[test]
    fn cancellation_hooks_and_total_channel_cap() {
        let dummy = Channel {
            node: 0,
            property: Property::Translation,
            interpolation: Interpolation::Linear,
            times: vec![],
            values: ChannelValues::Vec3(vec![]),
        };
        let half = MAX_CHANNELS_TOTAL / 2;
        let clips = vec![
            Clip {
                name: "a".into(),
                channels: vec![dummy.clone(); half],
                duration: 0.0,
            },
            Clip {
                name: "b".into(),
                channels: vec![dummy; MAX_CHANNELS_TOTAL - half + 1],
                duration: 0.0,
            },
        ];
        assert_eq!(
            Rig::new(vec![node("n", vec![], [0.0; 3])], vec![], clips, vec![]).unwrap_err(),
            RigError::TooManyChannels
        );

        let skin = Skin {
            name: "s".into(),
            joints: vec![0],
            inverse_bind: vec![IDENTITY],
            skeleton: None,
        };
        let mesh = SkinnedMesh {
            name: "m".into(),
            node: 0,
            skin: 0,
            material: None,
            positions: vec![[0.0; 3]; 20_000],
            joints: vec![[0; 4]; 20_000],
            weights: vec![[1.0, 0.0, 0.0, 0.0]; 20_000],
            indices: vec![],
            uvs: None,
        };
        let mut calls = 0;
        let err = Rig::new_checked(
            vec![node("n", vec![], [0.0; 3])],
            vec![skin],
            vec![],
            vec![mesh.clone()],
            || {
                calls += 1;
                if calls >= 2 {
                    Err(RigError::Cancelled)
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(err, RigError::Cancelled);
        assert!(calls >= 2);

        calls = 0;
        let err = deform_mesh_checked(&mesh, &[IDENTITY], || {
            calls += 1;
            if calls >= 2 {
                Err(RigError::Cancelled)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(err, RigError::Cancelled);
        assert!(calls >= 2);
    }

    #[test]
    fn validation_rejects_bad_skin_weights_and_indices() {
        let nodes = vec![node("root", vec![], [0.0; 3])];
        let skin = Skin {
            name: "skin".into(),
            joints: vec![0],
            inverse_bind: vec![IDENTITY],
            skeleton: None,
        };
        let base = SkinnedMesh {
            name: "mesh".into(),
            node: 0,
            skin: 0,
            material: None,
            positions: vec![[0.0; 3]],
            joints: vec![[0, 0, 0, 0]],
            weights: vec![[1.0, 0.0, 0.0, 0.0]],
            indices: vec![0, 0, 0],
            uvs: None,
        };
        assert!(Rig::new(
            nodes.clone(),
            vec![skin.clone()],
            vec![],
            vec![base.clone()]
        )
        .is_ok());

        let bad_joint = SkinnedMesh {
            joints: vec![[1, 0, 0, 0]],
            ..base.clone()
        };
        assert_eq!(
            Rig::new(nodes.clone(), vec![skin.clone()], vec![], vec![bad_joint]).unwrap_err(),
            RigError::InvalidMesh
        );
        let zero_weight = SkinnedMesh {
            weights: vec![[0.0; 4]],
            ..base.clone()
        };
        assert_eq!(
            Rig::new(nodes.clone(), vec![skin.clone()], vec![], vec![zero_weight]).unwrap_err(),
            RigError::InvalidMesh
        );
        let bad_index = SkinnedMesh {
            indices: vec![0, 0, 2],
            ..base.clone()
        };
        assert_eq!(
            Rig::new(nodes.clone(), vec![skin.clone()], vec![], vec![bad_index]).unwrap_err(),
            RigError::InvalidMesh
        );
        let bad_skin = Skin {
            inverse_bind: vec![],
            ..skin
        };
        assert_eq!(
            Rig::new(nodes, vec![bad_skin], vec![], vec![base]).unwrap_err(),
            RigError::InvalidSkin
        );
    }
}
