#![allow(dead_code)]
//! On-demand GLB/glTF 2.0 adapter for `rig`.
//!
//! This path is intentionally separate from `gltf_loader::load`: ordinary
//! browsing never parses joint/weight/animation accessors or allocates rig
//! data. Call `load_gltf_rig` only when the user explicitly enables animation
//! or skeleton inspection. FBX animation is not supported by this adapter.
use crate::{
    gltf_loader::{
        accessor_count, accessor_info, load_buffers, node_matrix, parse, read_attribute,
        read_indices, resolve_rig_materials, variant_mappings, variant_uvs, MatInfo, TextureState,
        MAX_VARIANT_UVS,
    },
    i18n::{tr, tr_owned},
    model,
    rig::{
        self, Channel, ChannelValues, Clip, Interpolation, Mat4, Node, Property, Rig, Skin,
        SkinnedMesh, TRS,
    },
};
use gltf::json;
use gltf::json::accessor::{ComponentType, Type as AccessorType};
use gltf::json::animation::{Interpolation as GltfInterpolation, Property as GltfProperty};
use gltf::json::mesh::Semantic;
use gltf::json::validation::Checked;
use std::path::Path;

const CHECKPOINT_EVERY: usize = 16_384;
const MAX_INVERSE_BIND_EXCESS: usize = 1_024;

#[derive(Clone, Copy)]
enum TriKind {
    Triangles,
    Strip,
    Fan,
}

fn loc(en: &'static str, ru: &'static str) -> String {
    tr(en, ru).to_owned()
}

fn read_f32_vec<const N: usize>(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    index: usize,
    expected: AccessorType,
    label: &str,
) -> Result<Vec<[f32; N]>, String> {
    let (_, ct, dims, _) = accessor_info(root, index)?;
    if ct != ComponentType::F32 || dims != expected {
        return Err(tr_owned(
            format!("{label}: expected FLOAT {expected:?}"),
            format!("{label}: ожидался FLOAT {expected:?}"),
        ));
    }
    read_attribute::<N>(root, buffers, index, expected, label)
}

pub type SkinMaterial = model::MaterialStyle;

pub struct SkinAssets {
    /// Aligned with the glTF `materials` array indexes.
    pub materials: Vec<SkinMaterial>,
    pub images: Vec<model::Image>,
    pub mesh_variants: Vec<Vec<model::MaterialVariant>>,
}

pub struct RigWithSkin {
    pub rig: Rig,
    pub skin: SkinAssets,
}

pub fn load_gltf_rig(data: &[u8], parent: &Path) -> Result<Rig, String> {
    load_gltf_rig_with_skin(data, parent).map(|loaded| loaded.rig)
}

/// Same rig loader plus the material/texture data needed to draw skinned
/// primitives with the static viewer's material rules.
pub fn load_gltf_rig_with_skin(data: &[u8], parent: &Path) -> Result<RigWithSkin, String> {
    let gltf = parse(data)?;
    model::checkpoint()?;
    let root = gltf.document.as_json();
    if !root.asset.version.starts_with("2.") {
        return Err(loc("Only glTF 2.0 is supported", "Поддерживается glTF 2.0"));
    }
    if root.nodes.len() > rig::MAX_NODES {
        return Err(loc("Too many nodes", "Слишком много узлов"));
    }
    if root.skins.len() > rig::MAX_SKINS {
        return Err(loc("Too many skins", "Слишком много скинов"));
    }
    if root.meshes.len() > rig::MAX_MESHES {
        return Err(loc("Too many meshes", "Слишком много мешей"));
    }
    if root.animations.len() > rig::MAX_CLIPS {
        return Err(loc("Too many animations", "Слишком много анимаций"));
    }
    let buffers = load_buffers(root, gltf.blob.as_deref(), parent)?;
    model::checkpoint()?;
    let (material_infos, images) = resolve_rig_materials(root, &buffers, parent)?;
    model::checkpoint()?;
    let nodes = parse_nodes(root)?;
    let skins = parse_skins(root, &buffers)?;
    let clips = parse_clips(root, &buffers)?;
    let (meshes, mesh_variants) = parse_meshes(root, &buffers, &skins, &material_infos)?;
    model::checkpoint()?;
    let rig = Rig::new_checked(nodes, skins, clips, meshes, || {
        model::checkpoint().map_err(|_| rig::RigError::Cancelled)
    })
    .map_err(|e| match e {
        rig::RigError::Cancelled => loc("Cancelled", "Отменено"),
        other => tr_owned(
            format!("Rig error: {other}"),
            format!("Ошибка рига: {other}"),
        ),
    })?;
    let materials = material_infos
        .iter()
        .map(|info| SkinMaterial {
            color: info.color,
            texture: info.texture,
            alpha_mode: info.alpha_mode,
            alpha_cutoff: info.alpha_cutoff,
            alpha_factor: info.alpha_factor,
            wrap_s: info.wrap_s,
            wrap_t: info.wrap_t,
        })
        .collect();
    Ok(RigWithSkin {
        rig,
        skin: SkinAssets {
            materials,
            images,
            mesh_variants,
        },
    })
}

fn parse_nodes(root: &json::Root) -> Result<Vec<Node>, String> {
    let mut nodes = Vec::with_capacity(root.nodes.len());
    let mut edges = 0usize;
    for (index, node) in root.nodes.iter().enumerate() {
        model::checkpoint()?;
        let mut children = Vec::new();
        if let Some(list) = &node.children {
            edges = edges.checked_add(list.len()).ok_or_else(|| {
                loc(
                    "Node hierarchy is not a tree",
                    "Иерархия узлов не является деревом",
                )
            })?;
            if edges >= root.nodes.len() {
                return Err(loc(
                    "Node hierarchy is not a tree",
                    "Иерархия узлов не является деревом",
                ));
            }
            children
                .try_reserve_exact(list.len())
                .map_err(|_| loc("Out of memory", "Недостаточно памяти"))?;
            for (child_index, child) in list.iter().enumerate() {
                if child_index % CHECKPOINT_EVERY == 0 {
                    model::checkpoint()?;
                }
                children.push(child.value());
            }
        }
        let rest = TRS {
            translation: node.translation.unwrap_or([0.0; 3]),
            rotation: node.rotation.map(|q| q.0).unwrap_or([0.0, 0.0, 0.0, 1.0]),
            scale: node.scale.unwrap_or([1.0; 3]),
        };
        let matrix = if node.matrix.is_some() {
            Some(node_matrix(node))
        } else {
            None
        };
        nodes.push(Node {
            name: node
                .name
                .clone()
                .unwrap_or_else(|| format!("node_{}", index + 1)),
            children,
            parent: None,
            rest,
            matrix,
        });
    }
    Ok(nodes)
}

fn parse_skins(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
) -> Result<Vec<Skin>, String> {
    let mut skins = Vec::with_capacity(root.skins.len());
    let mut total_joints = 0usize;
    for (index, skin) in root.skins.iter().enumerate() {
        model::checkpoint()?;
        if skin.joints.len() > rig::MAX_NODES {
            return Err(loc("Too many skin joints", "Слишком много суставов скина"));
        }
        total_joints = total_joints
            .checked_add(skin.joints.len())
            .filter(|&sum| sum <= rig::MAX_SKIN_JOINTS_TOTAL)
            .ok_or_else(|| loc("Too many skin joints", "Слишком много суставов скина"))?;
        let mut joints = Vec::new();
        joints
            .try_reserve_exact(skin.joints.len())
            .map_err(|_| loc("Out of memory", "Недостаточно памяти"))?;
        for (joint_index, joint) in skin.joints.iter().enumerate() {
            if joint_index % CHECKPOINT_EVERY == 0 {
                model::checkpoint()?;
            }
            joints.push(joint.value());
        }
        let inverse_bind: Vec<Mat4> = match skin.inverse_bind_matrices.as_ref() {
            Some(accessor) => {
                let accessor_index = accessor.value();
                let count = accessor_count(root, accessor_index)?;
                if count < joints.len() {
                    return Err(loc(
                        "inverseBindMatrices count is smaller than skin joints",
                        "Количество inverseBindMatrices меньше числа суставов скина",
                    ));
                }
                if count > joints.len().saturating_add(MAX_INVERSE_BIND_EXCESS) {
                    return Err(loc(
                        "inverseBindMatrices count exceeds skin joints limit",
                        "Количество inverseBindMatrices превышает допустимый запас для суставов скина",
                    ));
                }
                if joints.is_empty() {
                    Vec::new()
                } else {
                    let rows = read_f32_vec::<16>(
                        root,
                        buffers,
                        accessor_index,
                        AccessorType::Mat4,
                        "inverseBindMatrices",
                    )?;
                    if rows.len() != count {
                        return Err(loc(
                            "Invalid inverseBindMatrices accessor",
                            "Некорректный аксессор inverseBindMatrices",
                        ));
                    }
                    rows.into_iter()
                        .take(joints.len())
                        .map(|m| {
                            [
                                [m[0], m[1], m[2], m[3]],
                                [m[4], m[5], m[6], m[7]],
                                [m[8], m[9], m[10], m[11]],
                                [m[12], m[13], m[14], m[15]],
                            ]
                        })
                        .collect()
                }
            }
            None => vec![rig::IDENTITY; joints.len()],
        };
        skins.push(Skin {
            name: skin
                .name
                .clone()
                .unwrap_or_else(|| format!("skin_{}", index + 1)),
            joints,
            inverse_bind,
            skeleton: skin.skeleton.as_ref().map(|node| node.value()),
        });
    }
    Ok(skins)
}

fn parse_clips(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
) -> Result<Vec<Clip>, String> {
    if root
        .animations
        .iter()
        .try_fold(0usize, |total, animation| {
            total
                .checked_add(animation.channels.len())
                .filter(|&sum| sum <= rig::MAX_CHANNELS_TOTAL)
        })
        .is_none()
    {
        return Err(loc(
            "Too many animation channels",
            "Слишком много каналов анимации",
        ));
    }
    let mut clips = Vec::with_capacity(root.animations.len());
    let mut total_keys = 0usize;
    for (animation_index, animation) in root.animations.iter().enumerate() {
        model::checkpoint()?;
        if animation.channels.len() > rig::MAX_CHANNELS_PER_CLIP
            || animation.samplers.len() > rig::MAX_CHANNELS_PER_CLIP
        {
            return Err(loc(
                "Too many animation channels",
                "Слишком много каналов анимации",
            ));
        }
        let mut channels = Vec::with_capacity(animation.channels.len());
        for channel in &animation.channels {
            model::checkpoint()?;
            let target = &channel.target;
            let node = target.node.value();
            if node >= root.nodes.len() {
                return Err(loc(
                    "Invalid animation node index",
                    "Неверный индекс узла анимации",
                ));
            }
            if root.nodes[node].matrix.is_some() {
                return Err(loc(
                    "Animation targets a node with an explicit matrix",
                    "Анимация нацелена на узел с явной матрицей",
                ));
            }
            let property = match &target.path {
                Checked::Valid(GltfProperty::Translation) => Property::Translation,
                Checked::Valid(GltfProperty::Rotation) => Property::Rotation,
                Checked::Valid(GltfProperty::Scale) => Property::Scale,
                Checked::Valid(GltfProperty::MorphTargetWeights) => {
                    return Err(loc(
                        "Morph target (weights) animation is not supported",
                        "Анимация весов морф-целей не поддерживается",
                    ))
                }
                Checked::Invalid => {
                    return Err(loc(
                        "Invalid animation target property",
                        "Некорректное свойство цели анимации",
                    ))
                }
            };
            let sampler = animation
                .samplers
                .get(channel.sampler.value())
                .ok_or_else(|| {
                    loc(
                        "Invalid animation sampler index",
                        "Неверный индекс сэмплера анимации",
                    )
                })?;
            let interpolation = match &sampler.interpolation {
                Checked::Valid(GltfInterpolation::Linear) => Interpolation::Linear,
                Checked::Valid(GltfInterpolation::Step) => Interpolation::Step,
                Checked::Valid(GltfInterpolation::CubicSpline) => {
                    return Err(loc(
                        "CUBICSPLINE animation is not supported",
                        "Анимация CUBICSPLINE не поддерживается",
                    ))
                }
                Checked::Invalid => {
                    return Err(loc(
                        "Invalid animation interpolation",
                        "Некорректная интерполяция анимации",
                    ))
                }
            };
            let input_index = sampler.input.value();
            let output_index = sampler.output.value();
            let key_count = accessor_count(root, input_index)?;
            if key_count == 0 || key_count > rig::MAX_KEYS_PER_CHANNEL {
                return Err(loc(
                    "Animation channel has an invalid key count",
                    "Некорректное число ключей канала анимации",
                ));
            }
            total_keys = total_keys.checked_add(key_count).ok_or_else(|| {
                loc(
                    "Too many animation keyframes",
                    "Слишком много ключей анимации",
                )
            })?;
            if total_keys > rig::MAX_KEYS_TOTAL {
                return Err(loc(
                    "Too many animation keyframes",
                    "Слишком много ключей анимации",
                ));
            }
            let (input_count, input_ct, input_dims, _) = accessor_info(root, input_index)?;
            if input_count != key_count
                || input_ct != ComponentType::F32
                || input_dims != AccessorType::Scalar
            {
                return Err(loc(
                    "Animation input must be FLOAT SCALAR",
                    "Вход анимации должен быть FLOAT SCALAR",
                ));
            }
            let times: Vec<f32> = read_attribute::<1>(
                root,
                buffers,
                input_index,
                AccessorType::Scalar,
                "animation input",
            )?
            .into_iter()
            .map(|v| v[0])
            .collect();
            if times.len() != key_count {
                return Err(loc(
                    "Invalid animation input accessor",
                    "Некорректный аксессор входа анимации",
                ));
            }
            let (output_count, _, _, _) = accessor_info(root, output_index)?;
            if output_count != key_count {
                return Err(loc(
                    "Animation sampler key count mismatch",
                    "Количество ключей сэмплера анимации не совпадает",
                ));
            }
            let expected = match property {
                Property::Translation | Property::Scale => AccessorType::Vec3,
                Property::Rotation => AccessorType::Vec4,
            };
            let values = match property {
                Property::Translation | Property::Scale => ChannelValues::Vec3(read_f32_vec::<3>(
                    root,
                    buffers,
                    output_index,
                    expected,
                    "animation output",
                )?),
                Property::Rotation => ChannelValues::Rotation(read_f32_vec::<4>(
                    root,
                    buffers,
                    output_index,
                    expected,
                    "animation output",
                )?),
            };
            channels.push(Channel {
                node,
                property,
                interpolation,
                times,
                values,
            });
        }
        clips.push(Clip {
            name: animation
                .name
                .clone()
                .unwrap_or_else(|| format!("animation_{}", animation_index + 1)),
            channels,
            duration: 0.0,
        });
    }
    Ok(clips)
}

fn parse_meshes(
    root: &json::Root,
    buffers: &[Result<Vec<u8>, String>],
    skins: &[Skin],
    materials: &[MatInfo],
) -> Result<(Vec<SkinnedMesh>, Vec<Vec<model::MaterialVariant>>), String> {
    let mut meshes = Vec::new();
    let mut mesh_variants = Vec::new();
    let mut variant_uv_count = 0usize;
    let mut total_vertices = 0usize;
    let mut total_triangles = 0usize;
    for (node_index, node) in root.nodes.iter().enumerate() {
        let (Some(skin_ref), Some(mesh_ref)) = (node.skin.as_ref(), node.mesh.as_ref()) else {
            continue;
        };
        model::checkpoint()?;
        let skin_index = skin_ref.value();
        let skin = skins
            .get(skin_index)
            .ok_or_else(|| loc("Invalid skin index", "Неверный индекс скина"))?;
        let mesh_index = mesh_ref.value();
        let mesh = root
            .meshes
            .get(mesh_index)
            .ok_or_else(|| loc("Invalid mesh index", "Неверный индекс меша"))?;
        let mesh_name = mesh
            .name
            .clone()
            .unwrap_or_else(|| format!("mesh_{}", mesh_index + 1));
        for primitive in &mesh.primitives {
            model::checkpoint()?;
            let kind = match &primitive.mode {
                Checked::Valid(json::mesh::Mode::Triangles) => TriKind::Triangles,
                Checked::Valid(json::mesh::Mode::TriangleStrip) => TriKind::Strip,
                Checked::Valid(json::mesh::Mode::TriangleFan) => TriKind::Fan,
                Checked::Valid(mode) => {
                    return Err(tr_owned(
                        format!("Unsupported skinned primitive mode: {mode:?}"),
                        format!("Неподдерживаемый режим примитива скина: {mode:?}"),
                    ));
                }
                Checked::Invalid => {
                    return Err(loc(
                        "Invalid primitive mode",
                        "Некорректный режим примитива",
                    ));
                }
            };
            let material = match primitive.material.as_ref() {
                Some(index) => {
                    let material_index = index.value();
                    if material_index >= root.materials.len() {
                        return Err(loc("Invalid material index", "Неверный индекс материала"));
                    }
                    Some(material_index)
                }
                None => None,
            };
            let mat = material.and_then(|index| materials.get(index));
            let uv_set = mat.map_or(0, |info| info.uv_set);
            let uv_transform = mat.and_then(|info| info.uv_transform);
            let requires_uv = mat.is_some_and(|info| info.texture_state == TextureState::Available);
            let mut pos_idx = None;
            let mut joints_idx = None;
            let mut weights_idx = None;
            let mut uv_idx = None;
            for (semantic, index) in &primitive.attributes {
                if let Checked::Valid(semantic) = semantic {
                    match semantic {
                        Semantic::Positions => pos_idx = Some(index.value()),
                        Semantic::Joints(0) => joints_idx = Some(index.value()),
                        Semantic::Weights(0) => weights_idx = Some(index.value()),
                        Semantic::TexCoords(set) if *set == uv_set => uv_idx = Some(index.value()),
                        Semantic::Joints(set) if *set > 0 => {
                            return Err(loc(
                                "Skin attribute sets beyond JOINTS_0/WEIGHTS_0 are not supported",
                                "Наборы атрибутов скина кроме JOINTS_0/WEIGHTS_0 не поддерживаются",
                            ))
                        }
                        Semantic::Weights(set) if *set > 0 => {
                            return Err(loc(
                                "Skin attribute sets beyond JOINTS_0/WEIGHTS_0 are not supported",
                                "Наборы атрибутов скина кроме JOINTS_0/WEIGHTS_0 не поддерживаются",
                            ))
                        }
                        _ => {}
                    }
                }
            }
            let pos_idx = pos_idx.ok_or_else(|| {
                loc(
                    "Skinned primitive has no POSITION attribute",
                    "У примитива скина нет POSITION",
                )
            })?;
            let joints_idx = joints_idx.ok_or_else(|| {
                loc(
                    "Skinned primitive has no JOINTS_0 attribute",
                    "У примитива скина нет JOINTS_0",
                )
            })?;
            let weights_idx = weights_idx.ok_or_else(|| {
                loc(
                    "Skinned primitive has no WEIGHTS_0 attribute",
                    "У примитива скина нет WEIGHTS_0",
                )
            })?;
            let pos_count = accessor_count(root, pos_idx)?;
            if pos_count == 0 {
                continue;
            }
            if pos_count > rig::MAX_RIG_VERTICES.saturating_sub(total_vertices) {
                return Err(loc(
                    "Too many skinned vertices",
                    "Слишком много вершин скина",
                ));
            }
            let index_accessor = primitive.indices.as_ref().map(|accessor| accessor.value());
            let index_count = match index_accessor {
                Some(accessor) => {
                    let count = accessor_count(root, accessor)?;
                    let max_indices = match kind {
                        TriKind::Triangles => rig::MAX_RIG_TRIANGLES.saturating_mul(3),
                        TriKind::Strip | TriKind::Fan => rig::MAX_RIG_TRIANGLES.saturating_add(2),
                    };
                    if count > max_indices {
                        return Err(loc(
                            "Too many primitive indices",
                            "Слишком много индексов примитива",
                        ));
                    }
                    count
                }
                None => pos_count,
            };
            if matches!(kind, TriKind::Triangles) && index_count % 3 != 0 {
                return Err(loc(
                    "TRIANGLES index count must be divisible by 3",
                    "Число индексов TRIANGLES должно делиться на 3",
                ));
            }
            let tri_count = match kind {
                TriKind::Triangles => index_count / 3,
                TriKind::Strip | TriKind::Fan => index_count.saturating_sub(2),
            };
            if tri_count == 0 {
                continue;
            }
            if tri_count > rig::MAX_RIG_TRIANGLES.saturating_sub(total_triangles) {
                return Err(loc(
                    "Too many skinned triangles",
                    "Слишком много треугольников скина",
                ));
            }
            if meshes.len() >= rig::MAX_MESHES {
                return Err(loc("Too many skinned meshes", "Слишком много мешей скина"));
            }
            let positions =
                read_attribute::<3>(root, buffers, pos_idx, AccessorType::Vec3, "POSITION")?;
            if positions.len() != pos_count {
                return Err(loc(
                    "Invalid POSITION accessor",
                    "Некорректный аксессор POSITION",
                ));
            }
            if requires_uv && uv_idx.is_none() {
                return Err(loc(
                    "Missing TEXCOORD for available texture",
                    "Нет TEXCOORD для доступной текстуры",
                ));
            }
            let uvs = if let Some(uv_idx) = uv_idx {
                if accessor_count(root, uv_idx)? != pos_count {
                    return Err(loc("Invalid UV count", "Некорректное количество UV"));
                }
                let mut values =
                    read_attribute::<2>(root, buffers, uv_idx, AccessorType::Vec2, "TEXCOORD")?;
                if values.len() != pos_count {
                    return Err(loc("Invalid UV accessor", "Некорректный UV-аксессор"));
                }
                if let Some(transform) = uv_transform {
                    for (index, point) in values.iter_mut().enumerate() {
                        if index % CHECKPOINT_EVERY == 0 {
                            model::checkpoint()?;
                        }
                        *point = model::apply_uv_affine(*point, transform);
                    }
                }
                Some(values)
            } else {
                None
            };
            let (joint_count, joint_ct, joint_dims, joint_accessor) =
                accessor_info(root, joints_idx)?;
            if joint_count != pos_count
                || joint_dims != AccessorType::Vec4
                || !matches!(joint_ct, ComponentType::U8 | ComponentType::U16)
                || joint_accessor.normalized
            {
                return Err(loc(
                    "JOINTS_0 must be non-normalized U8/U16 VEC4 with one entry per vertex",
                    "JOINTS_0 должен быть ненормализованным U8/U16 VEC4 с записью на вершину",
                ));
            }
            let joint_rows =
                read_attribute::<4>(root, buffers, joints_idx, AccessorType::Vec4, "JOINTS_0")?;
            if joint_rows.len() != pos_count {
                return Err(loc(
                    "Invalid JOINTS_0 accessor",
                    "Некорректный аксессор JOINTS_0",
                ));
            }
            let joint_limit = skin.joints.len();
            let mut joints = Vec::new();
            joints
                .try_reserve_exact(pos_count)
                .map_err(|_| loc("Out of memory", "Недостаточно памяти"))?;
            for (row_index, row) in joint_rows.into_iter().enumerate() {
                if row_index % CHECKPOINT_EVERY == 0 {
                    model::checkpoint()?;
                }
                let mut out = [0u32; 4];
                for k in 0..4 {
                    let value = row[k];
                    if !value.is_finite()
                        || value < 0.0
                        || value.fract() != 0.0
                        || value as usize >= joint_limit
                    {
                        return Err(loc(
                            "JOINTS_0 index is out of range",
                            "Индекс JOINTS_0 вне диапазона",
                        ));
                    }
                    out[k] = value as u32;
                }
                joints.push(out);
            }
            let (weight_count, weight_ct, weight_dims, weight_accessor) =
                accessor_info(root, weights_idx)?;
            let weight_ct_ok = weight_ct == ComponentType::F32
                || (matches!(weight_ct, ComponentType::U8 | ComponentType::U16)
                    && weight_accessor.normalized);
            if weight_count != pos_count || weight_dims != AccessorType::Vec4 || !weight_ct_ok {
                return Err(loc(
                    "WEIGHTS_0 must be FLOAT or normalized U8/U16 VEC4 with one entry per vertex",
                    "WEIGHTS_0 должен быть FLOAT или нормализованным U8/U16 VEC4 с записью на вершину",
                ));
            }
            let weights: Vec<[f32; 4]> =
                read_attribute::<4>(root, buffers, weights_idx, AccessorType::Vec4, "WEIGHTS_0")?;
            if weights.len() != pos_count {
                return Err(loc(
                    "Invalid WEIGHTS_0 accessor",
                    "Некорректный аксессор WEIGHTS_0",
                ));
            }
            let raw_indices = match index_accessor {
                Some(accessor) => {
                    let raw = read_indices(root, buffers, accessor)?;
                    if raw.len() != index_count {
                        return Err(loc(
                            "Invalid index accessor",
                            "Некорректный аксессор индексов",
                        ));
                    }
                    raw
                }
                None => {
                    // pos_count is bounded by MAX_RIG_VERTICES (< u32::MAX).
                    let mut raw = Vec::new();
                    raw.try_reserve_exact(pos_count)
                        .map_err(|_| loc("Out of memory", "Недостаточно памяти"))?;
                    for index in 0..pos_count {
                        if index % CHECKPOINT_EVERY == 0 {
                            model::checkpoint()?;
                        }
                        raw.push(index as u32);
                    }
                    raw
                }
            };
            let indices = match kind {
                TriKind::Triangles => {
                    for (i, &index) in raw_indices.iter().enumerate() {
                        if i % CHECKPOINT_EVERY == 0 {
                            model::checkpoint()?;
                        }
                        if index as usize >= pos_count {
                            return Err(loc(
                                "Vertex index out of range",
                                "Индекс вершины вне диапазона",
                            ));
                        }
                    }
                    raw_indices
                }
                TriKind::Strip | TriKind::Fan => {
                    let mut indices = Vec::new();
                    indices
                        .try_reserve_exact(tri_count * 3)
                        .map_err(|_| loc("Out of memory", "Недостаточно памяти"))?;
                    for t in 0..tri_count {
                        if t % CHECKPOINT_EVERY == 0 {
                            model::checkpoint()?;
                        }
                        let sources: [usize; 3] = if matches!(kind, TriKind::Strip) {
                            if t % 2 == 0 {
                                [t, t + 1, t + 2]
                            } else {
                                [t + 1, t, t + 2]
                            }
                        } else {
                            [0, t + 1, t + 2]
                        };
                        for source in sources {
                            let index = *raw_indices.get(source).ok_or_else(|| {
                                loc("Vertex index out of range", "Индекс вершины вне диапазона")
                            })?;
                            if index as usize >= pos_count {
                                return Err(loc(
                                    "Vertex index out of range",
                                    "Индекс вершины вне диапазона",
                                ));
                            }
                            indices.push(index);
                        }
                    }
                    indices
                }
            };
            total_vertices += pos_count;
            total_triangles += tri_count;
            let mut variants = Vec::new();
            for (material_index, ids) in variant_mappings(root, primitive) {
                if Some(material_index) == material {
                    continue;
                }
                let alt = materials[material_index];
                model::checkpoint()?;
                let override_uv = match variant_uvs(
                    root,
                    buffers,
                    primitive,
                    mat.copied(),
                    alt,
                    pos_count,
                    MAX_VARIANT_UVS.saturating_sub(variant_uv_count),
                ) {
                    Ok(uv) => uv,
                    Err(_) => {
                        model::checkpoint()?;
                        continue;
                    }
                };
                if override_uv.is_some() {
                    if pos_count > MAX_VARIANT_UVS.saturating_sub(variant_uv_count) {
                        continue;
                    }
                    variant_uv_count += pos_count;
                }
                variants.push(model::MaterialVariant {
                    ids,
                    style: alt.style(),
                    uvs: override_uv,
                });
            }
            mesh_variants.push(variants);
            meshes.push(SkinnedMesh {
                name: mesh_name.clone(),
                node: node_index,
                skin: skin_index,
                material,
                positions,
                joints,
                weights,
                indices,
                uvs,
            });
        }
    }
    Ok((meshes, mesh_variants))
}
