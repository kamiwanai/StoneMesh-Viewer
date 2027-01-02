use crate::{
    gltf_rig::{SkinAssets, SkinMaterial},
    i18n::tr,
    model::*,
    rig::{self, Pose, Rig},
    rig_ui::RigFrame,
};
use std::{mem::size_of, ptr::null};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D::{Fxc::*, *},
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::{GdiFlush, HDC},
            Imaging::*,
        },
        System::Com::{StructuredStorage::CreateStreamOnHGlobal, *},
    },
};

struct Targets {
    color: ID3D11Texture2D,
    back: ID3D11Texture2D,
    rt: ID3D11RenderTargetView,

    ds: ID3D11DepthStencilView,
}
struct PassTarget {
    color: ID3D11Texture2D,
    rt: ID3D11RenderTargetView,
    ds: ID3D11DepthStencilView,
    staging: ID3D11Texture2D,
}
pub struct SnapshotTarget {
    size: (u32, u32),
    pass: PassTarget,
}
pub struct Renderer {
    pub device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain,
    size: (u32, u32),
    targets: Option<Targets>,
    params: ID3D11Buffer,
    samplers: Vec<ID3D11SamplerState>,
    vertex: ID3D11VertexShader,
    layout: ID3D11InputLayout,
    line_vs: ID3D11VertexShader,
    line_ps: ID3D11PixelShader,
    line_layout: ID3D11InputLayout,
    line_depth: ID3D11DepthStencilState,
    pixel: ID3D11PixelShader,
    coverage_ps: ID3D11PixelShader,
    depth_ps: ID3D11PixelShader,
    base_ps: ID3D11PixelShader,
    alpha_visible_ps: ID3D11PixelShader,
    alpha_blend_ps: ID3D11PixelShader,
}
pub struct LineBatch {
    buffer: ID3D11Buffer,
    capacity: usize,
    count: u32,
}
struct GpuVariant {
    ids: Vec<usize>,
    style: MaterialStyle,
    map: Option<ID3D11ShaderResourceView>,
    /// Static vertices share the original buffer unless alternate UVs are necessary.
    buffer: Option<ID3D11Buffer>,
    /// Dynamic skin UVs are updated in its existing vertex buffer.
    uvs: Option<Vec<[f32; 2]>>,
}
fn selected_variant(variants: &[GpuVariant], id: Option<usize>) -> Option<&GpuVariant> {
    id.and_then(|id| variants.iter().find(|v| v.ids.contains(&id)))
}
pub struct Batch {
    buffer: ID3D11Buffer,
    count: u32,
    skinned: bool,
    color: [f32; 3],
    map: Option<ID3D11ShaderResourceView>,
    alpha_mode: AlphaMode,
    alpha_cutoff: f32,
    alpha_factor: f32,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    variants: Vec<GpuVariant>,
}
pub struct Scene {
    batches: Vec<Batch>,
    pub bytes: usize,
    pub faces: usize,
    pub quads: Option<usize>,
    pub triangles: usize,
    pub vertices: usize,
    pub parts: usize,
    pub textured_parts: usize,
    pub fit: f32,
    pub meta: ModelMeta,
    pub variant_ids: Vec<usize>,
}
struct SkinBatch {
    buffer: ID3D11Buffer,
    capacity: usize,
    count: u32,
    mesh: usize,
    color: [f32; 3],
    map: Option<ID3D11ShaderResourceView>,
    alpha_mode: AlphaMode,
    alpha_cutoff: f32,
    alpha_factor: f32,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    variants: Vec<GpuVariant>,
}
pub struct SkinScene {
    batches: Vec<SkinBatch>,
    pub fit: f32,
    pub variant: Option<usize>,
}
#[derive(Default)]
pub struct SkinUpdateBuffers {
    joints: Vec<rig::Mat4>,
    deformed: Vec<[f32; 3]>,
    vertices: Vec<Vertex>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub x: f32,
    pub y: f32,
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: 0.46,
            pitch: 0.29,
            zoom: 1.,
            x: 0.,
            y: 0.,
        }
    }
}
impl Camera {
    pub fn axes(&self) -> [[f32; 3]; 3] {
        let (s, c) = self.yaw.sin_cos();
        let (t, u) = self.pitch.sin_cos();
        [[c, 0., -s], [-s * t, u, -c * t], [-s * u, -t, -c * u]]
    }
}
pub fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

// Rows consumed directly by view.hlsl: clip position is (dot(ax, v), dot(ay, v), dot(az, v), 1).
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub struct FrameMatrices {
    pub ax: [f32; 4],
    pub ay: [f32; 4],
    pub az: [f32; 4],
}
#[allow(dead_code)]
impl FrameMatrices {
    pub fn clip(&self, p: [f32; 3]) -> [f32; 4] {
        let row = |r: [f32; 4]| r[0] * p[0] + r[1] * p[1] + r[2] * p[2] + r[3];
        [row(self.ax), row(self.ay), row(self.az), 1.]
    }
    pub fn pixels(&self, p: [f32; 3], viewport: (u32, u32)) -> [f32; 2] {
        let [x, y, _, _] = self.clip(p);
        let (w, h) = viewport;
        [(x * 0.5 + 0.5) * w as f32, (0.5 - y * 0.5) * h as f32]
    }
}
pub fn frame_matrices(fit: f32, cam: Camera, (w, h): (u32, u32)) -> FrameMatrices {
    let scale = fit * cam.zoom * w.min(h) as f32;
    let [x, y, z] = cam.axes();
    let row = |a: [f32; 3], k: f32, b: f32| [a[0] * k, a[1] * k, a[2] * k, b];
    FrameMatrices {
        ax: row(x, scale / w as f32, cam.x),
        ay: row(y, scale / h as f32, cam.y),
        az: row(z, 0.27, 0.5),
    }
}
// Matches the alphaParams row in view.hlsl: x = mode (0 OPAQUE, 1 MASK,
// 2 BLEND, 3 LEGACY_CUTOUT), y = cutoff, z = baseColorFactor alpha.
fn alpha_params(mode: AlphaMode, cutoff: f32, factor: f32) -> [f32; 4] {
    let code = match mode {
        AlphaMode::Opaque => 0.0,
        AlphaMode::Mask => 1.0,
        AlphaMode::Blend => 2.0,
        AlphaMode::LegacyCutout => 3.0,
    };
    [code, cutoff, factor, 0.0]
}
// Sampler table order is wrap_s-major, wrap_t-minor: Repeat, ClampToEdge,
// MirroredRepeat. Index 0 is the legacy linear REPEAT/REPEAT sampler.
fn sampler_index(wrap_s: WrapMode, wrap_t: WrapMode) -> usize {
    wrap_s.index() * 3 + wrap_t.index()
}
fn invalid_frame() -> String {
    tr("Invalid frame", "Некорректный кадр").into()
}
fn validate_camera(camera: Camera) -> std::result::Result<(), String> {
    let values = [camera.yaw, camera.pitch, camera.zoom, camera.x, camera.y];
    if values.iter().all(|v| v.is_finite()) && camera.zoom > 0. {
        Ok(())
    } else {
        Err(tr("Invalid camera", "Некорректная камера").into())
    }
}
fn validate_viewport((w, h): (u32, u32)) -> std::result::Result<(), String> {
    if w == 0 || h == 0 {
        Err(tr("Invalid viewport", "Некорректная область просмотра").into())
    } else {
        Ok(())
    }
}
fn checked_frame_matrices(
    fit: f32,
    cam: Camera,
    viewport: (u32, u32),
) -> std::result::Result<FrameMatrices, String> {
    validate_camera(cam)?;
    validate_viewport(viewport)?;
    if !fit.is_finite() || fit <= 0. {
        return Err(invalid_frame());
    }
    let matrices = frame_matrices(fit, cam, viewport);
    let finite = |r: [f32; 4]| r.iter().all(|v| v.is_finite());
    if finite(matrices.ax) && finite(matrices.ay) && finite(matrices.az) {
        Ok(matrices)
    } else {
        Err(invalid_frame())
    }
}

// Immutable source-space framing shared by a pair of models. Both models are
// normalized into these bounds, so neither file's own bounds can shift the
// other's projection. Single-model normalize() stays separate.
//
// `camera`, `viewport` and `matrices` form one immutable view snapshot:
// `matrices` is always computed from exactly this `fit`, `camera` and `viewport`.
// To change the view, call `with_view()` (or build a new frame) so stale matrices
// are never reused. Rendering both uploaded scenes with the same camera inputs is
// the downstream pair-render contract.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(dead_code)]
pub struct CommonFrame {
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
    pub center: [f32; 3],
    pub span: f32,
    pub fit: f32,
    pub camera: Camera,
    pub viewport: (u32, u32),
    pub matrices: FrameMatrices,
}
#[allow(dead_code)]
impl CommonFrame {
    pub fn new(
        first: &Model,
        second: &Model,
        camera: Camera,
        viewport: (u32, u32),
    ) -> std::result::Result<Self, String> {
        validate_camera(camera)?;
        validate_viewport(viewport)?;
        let (a_lo, a_hi) = scan_bounds(first)?;
        let (b_lo, b_hi) = scan_bounds(second)?;
        let mut lo = [0.; 3];
        let mut hi = [0.; 3];
        for i in 0..3 {
            lo[i] = a_lo[i].min(b_lo[i]);
            hi[i] = a_hi[i].max(b_hi[i]);
        }
        Self::from_bounds(lo, hi, &[first, second], camera, viewport)
    }
    // Source-anchored frame for comparison: bounds, center, span and fit come
    // only from the reference model, so candidate extents or losses cannot shift
    // the camera. Both pair renders use this one immutable frame.
    pub fn source_anchored(
        source: &Model,
        camera: Camera,
        viewport: (u32, u32),
    ) -> std::result::Result<Self, String> {
        validate_camera(camera)?;
        validate_viewport(viewport)?;
        let (lo, hi) = scan_bounds(source)?;
        Self::from_bounds(lo, hi, &[source], camera, viewport)
    }
    fn from_bounds(
        lo: [f32; 3],
        hi: [f32; 3],
        models: &[&Model],
        camera: Camera,
        viewport: (u32, u32),
    ) -> std::result::Result<Self, String> {
        let span = (0..3).map(|i| hi[i] - lo[i]).fold(0f32, f32::max);
        if !span.is_finite() || span < 1e-30 {
            return Err(tr("Empty geometry", "Пустая геометрия").into());
        }
        let center = [
            (lo[0] + hi[0]) * 0.5,
            (lo[1] + hi[1]) * 0.5,
            (lo[2] + hi[2]) * 0.5,
        ];
        let [x, y, _] = camera.axes();
        let mut extent = 0f32;
        let mut seen = 0usize;
        for m in models {
            for v in m.parts.iter().flat_map(|p| &p.vertices) {
                if seen % 16384 == 0 {
                    checkpoint()?;
                }
                seen += 1;
                let mut p = [0.; 3];
                for i in 0..3 {
                    p[i] = (2. * v.pos[i] - lo[i] - hi[i]) / span;
                }
                extent = extent.max(dot(x, p).abs()).max(dot(y, p).abs());
            }
        }
        let fit = 0.86 / extent.max(0.2);
        let matrices = checked_frame_matrices(fit, camera, viewport)?;
        Ok(Self {
            bounds_min: lo,
            bounds_max: hi,
            center,
            span,
            fit,
            camera,
            viewport,
            matrices,
        })
    }
    pub fn with_view(
        &self,
        camera: Camera,
        viewport: (u32, u32),
    ) -> std::result::Result<Self, String> {
        validate_common_frame(self)?;
        let matrices = checked_frame_matrices(self.fit, camera, viewport)?;
        let mut next = *self;
        next.camera = camera;
        next.viewport = viewport;
        next.matrices = matrices;
        Ok(next)
    }
    pub fn source_to_normalized(&self, p: [f32; 3]) -> [f32; 3] {
        let mut out = [0.; 3];
        for i in 0..3 {
            out[i] = (2. * p[i] - self.bounds_min[i] - self.bounds_max[i]) / self.span;
        }
        out
    }
    pub fn normalized_to_source(&self, p: [f32; 3]) -> [f32; 3] {
        let mut out = [0.; 3];
        for i in 0..3 {
            out[i] = (p[i] * self.span + self.bounds_min[i] + self.bounds_max[i]) * 0.5;
        }
        out
    }
    pub fn project_source(&self, p: [f32; 3]) -> [f32; 2] {
        self.matrices
            .pixels(self.source_to_normalized(p), self.viewport)
    }
}
fn validate_common_frame(frame: &CommonFrame) -> std::result::Result<(), String> {
    let finite3 = |p: [f32; 3]| p.iter().all(|v| v.is_finite());
    if !finite3(frame.bounds_min)
        || !finite3(frame.bounds_max)
        || !finite3(frame.center)
        || !frame.span.is_finite()
        || frame.span < 1e-30
    {
        return Err(invalid_frame());
    }
    let matrices = checked_frame_matrices(frame.fit, frame.camera, frame.viewport)?;
    if matrices != frame.matrices {
        return Err(invalid_frame());
    }
    Ok(())
}

// Explicit empty-background values for comparison passes. Coverage is 0 where
// no geometry is present and 255 where geometry covers the pixel, without any
// alpha clipping. Depth is -1.0 on empty pixels and the clip-space depth in
// [0, 1] on covered pixels. Base color is RGBA8: [0, 0, 0, 0] on empty pixels
// and opaque (alpha 255) unlit material/texture color on covered pixels, even
// when the texture alpha is zero. This lets a later compare stage tell missing
// geometry from a color difference instead of treating background as black.
//
// Alpha comparison contract (SM-03 -> SM-04):
// - alpha_visible (len w*h): 0 or 255. 255 where the nearest alpha-tested
//   fragment that is actually treated as visible covers the pixel: OPAQUE
//   always passes and ignores texture alpha and baseColorFactor alpha; MASK
//   passes only when effective_alpha >= alpha_cutoff; LEGACY_CUTOUT (OBJ/FBX,
//   not glTF) passes at its legacy cutoff 0.18. effective_alpha is
//   baseColorFactor.a * (texture alpha if a texture is bound, else 1.0).
//   BLEND fragments are discarded here.
// - alpha_blend_coverage (len w*h): 0 or 255. Diagnostic geometry coverage of
//   BLEND fragments with effective_alpha > 0, depth-tested only against other
//   BLEND geometry and independent of OPAQUE/MASK occlusion. It is NOT actual
//   translucent visibility, compositing or occlusion: the comparison pipeline
//   has no Porter-Duff blend target. Zero-alpha BLEND contributes 0.
// - has_blend (bool): true when the scene contains any BLEND batch, even if
//   alpha_blend_coverage is empty/all zero. SM-04 must report any scene with
//   has_blend or any alpha_blend_coverage != 0 as explicitly BLEND-dependent,
//   never as verified OPAQUE/MASK. alpha_visible/base_color/coverage/depth stay
//   separate from BLEND.
#[allow(dead_code)]
pub const COVERAGE_EMPTY: u8 = 0;
#[allow(dead_code)]
pub const COVERAGE_FILLED: u8 = 255;
#[allow(dead_code)]
pub const DEPTH_EMPTY: f32 = -1.0;
#[allow(dead_code)]
pub const BASE_COLOR_EMPTY: [u8; 4] = [0, 0, 0, 0];

#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub struct ComparePasses {
    pub viewport: (u32, u32),
    pub coverage: Vec<u8>,
    pub depth: Vec<f32>,
    pub base_color: Vec<u8>,
    pub alpha_visible: Vec<u8>,
    pub alpha_blend_coverage: Vec<u8>,
    pub has_blend: bool,
}

// Normalizes one model into an existing common frame. Source bounds are still
// recorded per model in meta; geometry uses the shared pair center and span.
#[allow(dead_code)]
pub fn normalize_in_frame(m: &mut Model, frame: &CommonFrame) -> std::result::Result<(), String> {
    let finite3 = |p: [f32; 3]| p.iter().all(|v| v.is_finite());
    if !finite3(frame.bounds_min)
        || !finite3(frame.bounds_max)
        || !frame.span.is_finite()
        || frame.span < 1e-30
    {
        return Err(invalid_frame());
    }
    m.parts.retain(|p| !p.vertices.is_empty());
    let (lo, hi) = scan_bounds(m)?;
    let span = frame.span;
    m.meta.bounds_min = lo;
    m.meta.bounds_max = hi;
    m.meta.dimensions = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    m.meta.center = [
        (lo[0] + hi[0]) * 0.5,
        (lo[1] + hi[1]) * 0.5,
        (lo[2] + hi[2]) * 0.5,
    ];
    for (idx, v) in m.parts.iter_mut().flat_map(|p| &mut p.vertices).enumerate() {
        if idx % 16384 == 0 {
            checkpoint()?;
        }
        for i in 0..3 {
            v.pos[i] = (2. * v.pos[i] - frame.bounds_min[i] - frame.bounds_max[i]) / span;
        }
    }
    Ok(())
}

unsafe fn create_line_buffer(device: &ID3D11Device, capacity: usize) -> Result<ID3D11Buffer> {
    let bytes = capacity
        .max(1)
        .checked_mul(size_of::<[f32; 3]>())
        .ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
    let byte_width = u32::try_from(bytes).map_err(|_| Error::from(E_OUTOFMEMORY))?;
    let mut buffer = None;
    device.CreateBuffer(
        &D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as _,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as _,
            ..Default::default()
        },
        None,
        Some(&mut buffer),
    )?;
    Ok(buffer.unwrap())
}

impl LineBatch {
    pub unsafe fn new(device: &ID3D11Device, capacity: usize) -> Result<Self> {
        Ok(Self {
            buffer: create_line_buffer(device, capacity)?,
            capacity,
            count: 0,
        })
    }
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let src = include_bytes!("view.hlsl");
    let mut code = None;
    let mut errors = None;
    D3DCompile(
        src.as_ptr().cast(),
        src.len(),
        PCSTR::null(),
        None,
        None,
        entry,
        target,
        0,
        0,
        &mut code,
        Some(&mut errors),
    )?;
    let b = code.unwrap();
    Ok(std::slice::from_raw_parts(b.GetBufferPointer().cast(), b.GetBufferSize()).to_vec())
}

impl Renderer {
    pub unsafe fn new(hwnd: HWND) -> Result<Self> {
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: 1,
                Height: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                ..Default::default()
            },
            SampleDesc: sample(),
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: hwnd,
            Windowed: TRUE,
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE.0 as _,
        };
        let (mut dev, mut ctx, mut swap) = (None, None, None);
        D3D11CreateDeviceAndSwapChain(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&desc),
            Some(&mut swap),
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let (device, ctx, swap) = (dev.unwrap(), ctx.unwrap(), swap.unwrap());
        let vs = compile(s!("vs"), s!("vs_5_0"))?;
        let line_vs = compile(s!("vs_line"), s!("vs_5_0"))?;
        let line_ps = compile(s!("ps_line"), s!("ps_5_0"))?;
        let ps = compile(s!("ps"), s!("ps_5_0"))?;
        let coverage_ps = compile(s!("ps_coverage"), s!("ps_5_0"))?;
        let depth_ps = compile(s!("ps_depth"), s!("ps_5_0"))?;
        let base_ps = compile(s!("ps_base"), s!("ps_5_0"))?;
        let alpha_visible_ps = compile(s!("ps_alpha_visible"), s!("ps_5_0"))?;
        let alpha_blend_ps = compile(s!("ps_alpha_blend"), s!("ps_5_0"))?;
        let (mut vertex, mut pixel, mut layout) = (None, None, None);
        let (mut line_vertex, mut line_pixel, mut line_layout) = (None, None, None);
        let (mut coverage_shader, mut depth_shader, mut base_shader) = (None, None, None);
        let (mut alpha_visible_shader, mut alpha_blend_shader) = (None, None);
        device.CreateVertexShader(&vs, None, Some(&mut vertex))?;
        device.CreateVertexShader(&line_vs, None, Some(&mut line_vertex))?;
        device.CreatePixelShader(&line_ps, None, Some(&mut line_pixel))?;
        device.CreatePixelShader(&ps, None, Some(&mut pixel))?;
        device.CreatePixelShader(&coverage_ps, None, Some(&mut coverage_shader))?;
        device.CreatePixelShader(&depth_ps, None, Some(&mut depth_shader))?;
        device.CreatePixelShader(&base_ps, None, Some(&mut base_shader))?;
        device.CreatePixelShader(&alpha_visible_ps, None, Some(&mut alpha_visible_shader))?;
        device.CreatePixelShader(&alpha_blend_ps, None, Some(&mut alpha_blend_shader))?;
        device.CreateInputLayout(
            &[
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("POSITION"),
                    Format: DXGI_FORMAT_R32G32B32_FLOAT,
                    ..Default::default()
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("TEXCOORD"),
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    AlignedByteOffset: 12,
                    ..Default::default()
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("HIDDEN"),
                    Format: DXGI_FORMAT_R32_UINT,
                    AlignedByteOffset: 20,
                    ..Default::default()
                },
            ],
            &vs,
            Some(&mut layout),
        )?;
        device.CreateInputLayout(
            &[D3D11_INPUT_ELEMENT_DESC {
                SemanticName: s!("POSITION"),
                Format: DXGI_FORMAT_R32G32B32_FLOAT,
                ..Default::default()
            }],
            &line_vs,
            Some(&mut line_layout),
        )?;
        let mut line_depth = None;
        device.CreateDepthStencilState(
            &D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: FALSE,
                DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D11_COMPARISON_ALWAYS,
                ..Default::default()
            },
            Some(&mut line_depth),
        )?;
        ctx.IASetInputLayout(layout.as_ref());
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(vertex.as_ref().unwrap(), None);
        ctx.PSSetShader(pixel.as_ref(), None);
        let mut raster = None;
        device.CreateRasterizerState(
            &D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: TRUE,
                ..Default::default()
            },
            Some(&mut raster),
        )?;
        ctx.RSSetState(raster.as_ref());
        let mut samplers = Vec::with_capacity(9);
        for wrap_s in [
            WrapMode::Repeat,
            WrapMode::ClampToEdge,
            WrapMode::MirroredRepeat,
        ] {
            for wrap_t in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                let address = |wrap| match wrap {
                    WrapMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
                    WrapMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
                    WrapMode::MirroredRepeat => D3D11_TEXTURE_ADDRESS_MIRROR,
                };
                let mut sampler = None;
                device.CreateSamplerState(
                    &D3D11_SAMPLER_DESC {
                        Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                        AddressU: address(wrap_s),
                        AddressV: address(wrap_t),
                        AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
                        ComparisonFunc: D3D11_COMPARISON_NEVER,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    },
                    Some(&mut sampler),
                )?;
                samplers.push(sampler.unwrap());
            }
        }
        ctx.PSSetSamplers(0, Some(&[Some(samplers[0].clone())]));
        let mut buf = None;
        device.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: 96,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as _,
                ..Default::default()
            },
            None,
            Some(&mut buf),
        )?;
        ctx.VSSetConstantBuffers(0, Some(std::slice::from_ref(&buf)));
        ctx.PSSetConstantBuffers(0, Some(std::slice::from_ref(&buf)));
        Ok(Self {
            device,
            ctx,
            swap,
            params: buf.unwrap(),
            samplers,
            vertex: vertex.unwrap(),
            layout: layout.unwrap(),
            line_vs: line_vertex.unwrap(),
            line_ps: line_pixel.unwrap(),
            line_layout: line_layout.unwrap(),
            line_depth: line_depth.unwrap(),
            size: (0, 0),
            targets: None,
            pixel: pixel.unwrap(),
            coverage_ps: coverage_shader.unwrap(),
            depth_ps: depth_shader.unwrap(),
            base_ps: base_shader.unwrap(),
            alpha_visible_ps: alpha_visible_shader.unwrap(),
            alpha_blend_ps: alpha_blend_shader.unwrap(),
        })
    }
    unsafe fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        self.ctx.OMSetRenderTargets(None, None);
        self.targets = None;
        self.swap.ResizeBuffers(
            0,
            w,
            h,
            DXGI_FORMAT_UNKNOWN,
            DXGI_SWAP_CHAIN_FLAG_GDI_COMPATIBLE,
        )?;
        let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;

        let mut color = None;
        self.device.CreateTexture2D(
            &tex_desc(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET),
            None,
            Some(&mut color),
        )?;
        let color = color.unwrap();
        let (mut rt, mut depth, mut ds) = (None, None, None);
        self.device
            .CreateRenderTargetView(&color, None, Some(&mut rt))?;
        self.device.CreateTexture2D(
            &tex_desc(
                w,
                h,
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                D3D11_BIND_DEPTH_STENCIL,
            ),
            None,
            Some(&mut depth),
        )?;
        self.device
            .CreateDepthStencilView(depth.as_ref().unwrap(), None, Some(&mut ds))?;
        self.targets = Some(Targets {
            color,
            back,
            rt: rt.unwrap(),

            ds: ds.unwrap(),
        });
        self.size = (w, h);
        Ok(())
    }
    pub unsafe fn update_lines(&self, lines: &mut LineBatch, points: &[[f32; 3]]) -> Result<()> {
        if points.len() > lines.capacity {
            let capacity = points
                .len()
                .checked_next_power_of_two()
                .ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
            lines.buffer = create_line_buffer(&self.device, capacity)?;
            lines.capacity = capacity;
        }
        if points.is_empty() {
            lines.count = 0;
            return Ok(());
        }
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx.Map(
            &lines.buffer,
            0,
            D3D11_MAP_WRITE_DISCARD,
            0,
            Some(&mut mapped),
        )?;
        std::ptr::copy_nonoverlapping(
            points.as_ptr().cast::<u8>(),
            mapped.pData.cast::<u8>(),
            points.len() * size_of::<[f32; 3]>(),
        );
        self.ctx.Unmap(&lines.buffer, 0);
        lines.count = points.len() as u32;
        Ok(())
    }
    pub unsafe fn update_skin(
        &self,
        skin: &mut SkinScene,
        rig_data: &Rig,
        pose: &Pose,
        frame: &RigFrame,
        buffers: &mut SkinUpdateBuffers,
    ) -> Result<()> {
        for batch in &mut skin.batches {
            let mesh = rig_data
                .meshes
                .get(batch.mesh)
                .ok_or_else(|| Error::from(E_INVALIDARG))?;
            rig_data
                .joint_matrices_into(mesh.skin, pose, &mut buffers.joints)
                .map_err(|_| Error::from(E_INVALIDARG))?;
            rig::deform_mesh_into(mesh, &buffers.joints, &mut buffers.deformed)
                .map_err(|_| Error::from(E_INVALIDARG))?;
            let needed = mesh.indices.len();
            if needed > batch.capacity || needed != batch.capacity || needed > (u32::MAX as usize) {
                return Err(Error::from(E_INVALIDARG));
            }
            buffers.vertices.clear();
            if buffers.vertices.capacity() < needed {
                buffers
                    .vertices
                    .try_reserve_exact(needed)
                    .map_err(|_| Error::from(E_OUTOFMEMORY))?;
            }
            let uvs = selected_variant(&batch.variants, skin.variant)
                .and_then(|v| v.uvs.as_deref())
                .or(mesh.uvs.as_deref());
            for &index in &mesh.indices {
                let index = index as usize;
                let position = *buffers
                    .deformed
                    .get(index)
                    .ok_or_else(|| Error::from(E_INVALIDARG))?;
                let uv = uvs
                    .and_then(|uvs| uvs.get(index))
                    .copied()
                    .unwrap_or([0.0, 0.0]);
                buffers.vertices.push(Vertex {
                    pos: frame.normalize(position),
                    uv,
                    hidden: 0,
                });
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(
                &batch.buffer,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )?;
            std::ptr::copy_nonoverlapping(
                buffers.vertices.as_ptr().cast::<u8>(),
                mapped.pData.cast::<u8>(),
                needed * size_of::<Vertex>(),
            );
            self.ctx.Unmap(&batch.buffer, 0);
            batch.count = needed as u32;
        }
        Ok(())
    }
    unsafe fn render_scene(
        &self,
        (w, h): (u32, u32),
        rt: &ID3D11RenderTargetView,
        ds: &ID3D11DepthStencilView,
        scene: Option<&Scene>,
        skin_scene: Option<&SkinScene>,
        variant: Option<usize>,
        cam: Camera,
        textured: bool,
        edges: bool,
        lines: Option<&LineBatch>,
    ) {
        let ctx = &self.ctx;
        ctx.OMSetRenderTargets(Some(&[Some(rt.clone())]), ds);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            Width: w as _,
            Height: h as _,
            MaxDepth: 1.,
            ..Default::default()
        }]));
        ctx.ClearRenderTargetView(rt, &[0., 0., 0., 1.]);
        ctx.ClearDepthStencilView(ds, D3D11_CLEAR_DEPTH.0 as _, 1., 0);
        let fit = scene
            .map(|scene| scene.fit)
            .or_else(|| skin_scene.map(|skin| skin.fit));
        if let Some(fit) = fit {
            let m = frame_matrices(fit, cam, (w, h));
            let mut data = [
                m.ax,
                m.ay,
                m.az,
                [0.; 4],
                [0.; 4],
                [if edges { 1. } else { 0. }, 0., 0., 0.],
            ];
            if let Some(scene) = scene {
                for batch in &scene.batches {
                    if skin_scene.is_some() && batch.skinned {
                        continue;
                    }
                    let alternate = selected_variant(&batch.variants, variant);
                    let map = if textured {
                        alternate.map_or_else(|| batch.map.clone(), |v| v.map.clone())
                    } else {
                        None
                    };
                    let [r, g, bv] = if textured {
                        alternate.map_or(batch.color, |v| v.style.color)
                    } else {
                        [0.88; 3]
                    };
                    data[3] = [r, g, bv, if map.is_some() { 1. } else { 0. }];
                    data[4] = if let Some(v) = alternate {
                        alpha_params(
                            v.style.alpha_mode,
                            v.style.alpha_cutoff,
                            v.style.alpha_factor,
                        )
                    } else {
                        alpha_params(batch.alpha_mode, batch.alpha_cutoff, batch.alpha_factor)
                    };
                    let (wrap_s, wrap_t) = alternate.map_or((batch.wrap_s, batch.wrap_t), |v| {
                        (v.style.wrap_s, v.style.wrap_t)
                    });
                    let sampler = self.samplers[sampler_index(wrap_s, wrap_t)].clone();
                    ctx.PSSetSamplers(0, Some(&[Some(sampler)]));
                    ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
                    ctx.PSSetShaderResources(0, Some(&[map]));
                    ctx.IASetVertexBuffers(
                        0,
                        1,
                        Some(&Some(
                            alternate
                                .and_then(|v| v.buffer.as_ref())
                                .unwrap_or(&batch.buffer)
                                .clone(),
                        )),
                        Some(&(size_of::<Vertex>() as u32)),
                        Some(&0),
                    );
                    ctx.Draw(batch.count, 0);
                }
            }
            if let Some(skin_scene) = skin_scene {
                for batch in &skin_scene.batches {
                    if batch.count == 0 {
                        continue;
                    }
                    let alternate = selected_variant(&batch.variants, variant);
                    let map = if textured {
                        alternate.map_or_else(|| batch.map.clone(), |v| v.map.clone())
                    } else {
                        None
                    };
                    let [r, g, bv] = if textured {
                        alternate.map_or(batch.color, |v| v.style.color)
                    } else {
                        [0.88; 3]
                    };
                    data[3] = [r, g, bv, if map.is_some() { 1. } else { 0. }];
                    data[4] = if let Some(v) = alternate {
                        alpha_params(
                            v.style.alpha_mode,
                            v.style.alpha_cutoff,
                            v.style.alpha_factor,
                        )
                    } else {
                        alpha_params(batch.alpha_mode, batch.alpha_cutoff, batch.alpha_factor)
                    };
                    let (wrap_s, wrap_t) = alternate.map_or((batch.wrap_s, batch.wrap_t), |v| {
                        (v.style.wrap_s, v.style.wrap_t)
                    });
                    let sampler = self.samplers[sampler_index(wrap_s, wrap_t)].clone();
                    ctx.PSSetSamplers(0, Some(&[Some(sampler)]));
                    ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
                    ctx.PSSetShaderResources(0, Some(&[map]));
                    ctx.IASetVertexBuffers(
                        0,
                        1,
                        Some(&Some(batch.buffer.clone())),
                        Some(&(size_of::<Vertex>() as u32)),
                        Some(&0),
                    );
                    ctx.Draw(batch.count, 0);
                }
            }
            ctx.PSSetShaderResources(0, Some(&[None]));
            ctx.PSSetSamplers(0, Some(&[Some(self.samplers[0].clone())]));
            ctx.IASetVertexBuffers(0, 1, Some(&None), Some(&0), Some(&0));
            if let Some(lines) = lines.filter(|lines| lines.count > 0) {
                ctx.IASetInputLayout(Some(&self.line_layout));
                ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_LINELIST);
                ctx.VSSetShader(Some(&self.line_vs), None);
                ctx.PSSetShader(Some(&self.line_ps), None);
                ctx.OMSetDepthStencilState(Some(&self.line_depth), 0);
                ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
                ctx.IASetVertexBuffers(
                    0,
                    1,
                    Some(&Some(lines.buffer.clone())),
                    Some(&(size_of::<[f32; 3]>() as u32)),
                    Some(&0),
                );
                ctx.Draw(lines.count, 0);
                ctx.IASetInputLayout(Some(&self.layout));
                ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                ctx.VSSetShader(Some(&self.vertex), None);
                ctx.PSSetShader(Some(&self.pixel), None);
                ctx.OMSetDepthStencilState(None, 0);
                ctx.IASetVertexBuffers(0, 1, Some(&None), Some(&0), Some(&0));
            }
        }
        ctx.OMSetRenderTargets(None, None);
    }

    pub unsafe fn draw(
        &mut self,
        (w, h): (u32, u32),
        scene: Option<&Scene>,
        skin_scene: Option<&SkinScene>,
        variant: Option<usize>,
        cam: Camera,
        textured: bool,
        edges: bool,
        lines: Option<&LineBatch>,
        paint: impl FnOnce(HDC),
    ) -> Result<()> {
        if self.size != (w, h) || self.targets.is_none() {
            self.resize(w, h)?;
        }
        let Targets {
            rt,
            ds,
            color,
            back,
        } = self.targets.as_ref().unwrap();
        self.render_scene(
            (w, h),
            rt,
            ds,
            scene,
            skin_scene,
            variant,
            cam,
            textured,
            edges,
            lines,
        );
        let ctx = &self.ctx;
        ctx.CopyResource(back, color);
        {
            let surface: IDXGISurface1 = self.swap.GetBuffer(0)?;
            let dc = surface.GetDC(false)?;
            paint(dc);
            // Finish queued GDI text drawing before handing the back buffer to DXGI.
            let _ = GdiFlush();
            surface.ReleaseDC(None)?;
        }
        self.swap.Present(0, DXGI_PRESENT(0)).ok()
    }

    // Renders the current scene into an offscreen RGBA8 target of any size.
    // The image contains only the model viewport, without UI overlays.
    pub unsafe fn snapshot(
        &self,
        (w, h): (u32, u32),
        scene: &Scene,
        skin: Option<&SkinScene>,
        variant: Option<usize>,
        cam: Camera,
        textured: bool,
        edges: bool,
    ) -> Result<Vec<u8>> {
        let target = self.snapshot_target((w, h))?;
        self.snapshot_frame(&target, scene, skin, variant, cam, textured, edges)
    }

    pub unsafe fn snapshot_target(&self, size: (u32, u32)) -> Result<SnapshotTarget> {
        let pass = self.pass_target(size.0, size.1, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        Ok(SnapshotTarget { size, pass })
    }

    pub unsafe fn snapshot_frame(
        &self,
        target: &SnapshotTarget,
        scene: &Scene,
        skin: Option<&SkinScene>,
        variant: Option<usize>,
        cam: Camera,
        textured: bool,
        edges: bool,
    ) -> Result<Vec<u8>> {
        self.render_scene(
            target.size,
            &target.pass.rt,
            &target.pass.ds,
            Some(scene),
            skin,
            variant,
            cam,
            textured,
            edges,
            None,
        );
        self.read_rgba8(&target.pass, target.size.0, target.size.1)
    }

    unsafe fn pass_target(&self, w: u32, h: u32, fmt: DXGI_FORMAT) -> Result<PassTarget> {
        let mut color = None;
        self.device.CreateTexture2D(
            &tex_desc(w, h, fmt, D3D11_BIND_RENDER_TARGET),
            None,
            Some(&mut color),
        )?;
        let color = color.unwrap();
        let mut rt = None;
        self.device
            .CreateRenderTargetView(&color, None, Some(&mut rt))?;
        let mut depth = None;
        self.device.CreateTexture2D(
            &tex_desc(
                w,
                h,
                DXGI_FORMAT_D24_UNORM_S8_UINT,
                D3D11_BIND_DEPTH_STENCIL,
            ),
            None,
            Some(&mut depth),
        )?;
        let mut ds = None;
        self.device
            .CreateDepthStencilView(depth.as_ref().unwrap(), None, Some(&mut ds))?;
        let mut desc = tex_desc(w, h, fmt, D3D11_BIND_SHADER_RESOURCE);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as _;
        let mut staging = None;
        self.device
            .CreateTexture2D(&desc, None, Some(&mut staging))?;
        Ok(PassTarget {
            color,
            rt: rt.unwrap(),
            ds: ds.unwrap(),
            staging: staging.unwrap(),
        })
    }

    unsafe fn read_rgba8(&self, target: &PassTarget, w: u32, h: u32) -> Result<Vec<u8>> {
        self.ctx.CopyResource(&target.staging, &target.color);
        self.ctx.Flush();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&target.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row = w as usize * 4;
        let mut pixels = vec![0u8; row * h as usize];
        let src = mapped.pData.cast::<u8>();
        for y in 0..h as usize {
            std::ptr::copy_nonoverlapping(
                src.add(y * mapped.RowPitch as usize),
                pixels.as_mut_ptr().add(y * row),
                row,
            );
        }
        self.ctx.Unmap(&target.staging, 0);
        Ok(pixels)
    }

    unsafe fn read_depth(&self, target: &PassTarget, w: u32, h: u32) -> Result<Vec<f32>> {
        self.ctx.CopyResource(&target.staging, &target.color);
        self.ctx.Flush();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&target.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let row = w as usize;
        let mut depths = vec![0f32; row * h as usize];
        let src = mapped.pData.cast::<u8>();
        for y in 0..h as usize {
            let row_ptr = src.add(y * mapped.RowPitch as usize).cast::<f32>();
            let values = std::slice::from_raw_parts(row_ptr, row);
            depths[y * row..(y + 1) * row].copy_from_slice(values);
        }
        self.ctx.Unmap(&target.staging, 0);
        Ok(depths)
    }

    unsafe fn draw_pass(
        &self,
        scene: &Scene,
        frame: &CommonFrame,
        target: &PassTarget,
        ps: &ID3D11PixelShader,
        clear: [f32; 4],
        textured: bool,
    ) {
        let ctx = &self.ctx;
        let (w, h) = frame.viewport;
        ctx.OMSetRenderTargets(Some(&[Some(target.rt.clone())]), &target.ds);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            Width: w as _,
            Height: h as _,
            MaxDepth: 1.,
            ..Default::default()
        }]));
        ctx.ClearRenderTargetView(&target.rt, &clear);
        ctx.ClearDepthStencilView(&target.ds, D3D11_CLEAR_DEPTH.0 as _, 1., 0);
        ctx.PSSetShader(Some(ps), None);
        let mut data = [
            frame.matrices.ax,
            frame.matrices.ay,
            frame.matrices.az,
            [0.; 4],
            [0.; 4],
            [0.; 4],
        ];
        for b in &scene.batches {
            let sampler = self.samplers[sampler_index(b.wrap_s, b.wrap_t)].clone();
            ctx.PSSetSamplers(0, Some(&[Some(sampler)]));
            if textured {
                let map = b.map.clone();
                let [r, g, bv] = b.color;
                data[3] = [r, g, bv, if map.is_some() { 1. } else { 0. }];
                data[4] = alpha_params(b.alpha_mode, b.alpha_cutoff, b.alpha_factor);
                ctx.PSSetShaderResources(0, Some(&[map]));
            }
            ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
            ctx.IASetVertexBuffers(
                0,
                1,
                Some(&Some(b.buffer.clone())),
                Some(&(size_of::<Vertex>() as u32)),
                Some(&0),
            );
            ctx.Draw(b.count, 0);
        }
        ctx.PSSetShaderResources(0, Some(&[None]));
        ctx.PSSetSamplers(0, Some(&[Some(self.samplers[0].clone())]));
        ctx.IASetVertexBuffers(0, 1, Some(&None), Some(&0), Some(&0));
        ctx.OMSetRenderTargets(None, None);
        ctx.PSSetShader(Some(&self.pixel), None);
    }

    // Renders coverage, depth and base color for one scene already normalized
    // and uploaded in `frame` (see upload_in_frame). All passes use the frame's
    // viewport and matrices, so two scenes compare pixel-for-pixel. Empty
    // pixels carry the explicit background values documented on the constants.
    #[allow(dead_code)]
    pub unsafe fn render_passes(
        &self,
        scene: &Scene,
        frame: &CommonFrame,
    ) -> Result<ComparePasses> {
        validate_common_frame(frame).map_err(|_| Error::from(E_INVALIDARG))?;
        if scene.fit != frame.fit {
            return Err(Error::from(E_INVALIDARG));
        }
        let (w, h) = frame.viewport;
        let count = (w as usize)
            .checked_mul(h as usize)
            .ok_or_else(|| Error::from(E_OUTOFMEMORY))?;
        if count.checked_mul(4).is_none() {
            return Err(Error::from(E_OUTOFMEMORY));
        }
        checkpoint().map_err(|_| Error::from(E_ABORT))?;

        let coverage_target = self.pass_target(w, h, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        self.draw_pass(
            scene,
            frame,
            &coverage_target,
            &self.coverage_ps,
            [0.; 4],
            false,
        );
        checkpoint().map_err(|_| Error::from(E_ABORT))?;
        let coverage_rgba = self.read_rgba8(&coverage_target, w, h)?;
        if coverage_rgba.len() != count * 4 {
            return Err(Error::from(E_FAIL));
        }
        let coverage: Vec<u8> = coverage_rgba.chunks_exact(4).map(|px| px[0]).collect();
        drop(coverage_target);
        checkpoint().map_err(|_| Error::from(E_ABORT))?;

        let depth_target = self.pass_target(w, h, DXGI_FORMAT_R32_FLOAT)?;
        self.draw_pass(
            scene,
            frame,
            &depth_target,
            &self.depth_ps,
            [DEPTH_EMPTY, 0., 0., 0.],
            false,
        );
        checkpoint().map_err(|_| Error::from(E_ABORT))?;
        let depth = self.read_depth(&depth_target, w, h)?;
        if depth.len() != count {
            return Err(Error::from(E_FAIL));
        }
        drop(depth_target);
        checkpoint().map_err(|_| Error::from(E_ABORT))?;

        let base_target = self.pass_target(w, h, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        self.draw_pass(scene, frame, &base_target, &self.base_ps, [0.; 4], true);
        checkpoint().map_err(|_| Error::from(E_ABORT))?;
        let base_color = self.read_rgba8(&base_target, w, h)?;
        if base_color.len() != count * 4 {
            return Err(Error::from(E_FAIL));
        }
        drop(base_target);
        checkpoint().map_err(|_| Error::from(E_ABORT))?;

        let alpha_visible_target = self.pass_target(w, h, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        self.draw_pass(
            scene,
            frame,
            &alpha_visible_target,
            &self.alpha_visible_ps,
            [0.; 4],
            true,
        );
        checkpoint().map_err(|_| Error::from(E_ABORT))?;
        let alpha_visible_rgba = self.read_rgba8(&alpha_visible_target, w, h)?;
        if alpha_visible_rgba.len() != count * 4 {
            return Err(Error::from(E_FAIL));
        }
        let alpha_visible: Vec<u8> = alpha_visible_rgba.chunks_exact(4).map(|px| px[0]).collect();
        drop(alpha_visible_target);
        checkpoint().map_err(|_| Error::from(E_ABORT))?;

        let alpha_blend_target = self.pass_target(w, h, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        self.draw_pass(
            scene,
            frame,
            &alpha_blend_target,
            &self.alpha_blend_ps,
            [0.; 4],
            true,
        );
        checkpoint().map_err(|_| Error::from(E_ABORT))?;
        let alpha_blend_rgba = self.read_rgba8(&alpha_blend_target, w, h)?;
        if alpha_blend_rgba.len() != count * 4 {
            return Err(Error::from(E_FAIL));
        }
        let alpha_blend_coverage: Vec<u8> =
            alpha_blend_rgba.chunks_exact(4).map(|px| px[0]).collect();
        drop(alpha_blend_target);
        let has_blend = scene
            .batches
            .iter()
            .any(|b| b.alpha_mode == AlphaMode::Blend);
        Ok(ComparePasses {
            viewport: frame.viewport,
            coverage,
            depth,
            base_color,
            alpha_visible,
            alpha_blend_coverage,
            has_blend,
        })
    }
}
fn sample() -> DXGI_SAMPLE_DESC {
    DXGI_SAMPLE_DESC {
        Count: 1,
        Quality: 0,
    }
}
fn tex_desc(w: u32, h: u32, fmt: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        Format: fmt,
        ArraySize: 1,
        MipLevels: 1,
        SampleDesc: sample(),
        BindFlags: bind.0 as _,
        ..Default::default()
    }
}
unsafe fn decode(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(data))
            .map_err(|_| Error::from(E_INVALIDARG))?;
        decoder.set_memory_limit(256 << 20);
        let (w, h) = decoder.dimensions();
        check_size(w, h)?;
        let (format, bpp) = if decoder.has_alpha() {
            (GUID_WICPixelFormat32bppRGBA, 4)
        } else {
            (GUID_WICPixelFormat24bppRGB, 3)
        };
        let mut pixels = vec![0; (w * h * bpp) as usize];
        decoder
            .read_image(&mut pixels)
            .map_err(|_| Error::from(E_INVALIDARG))?;
        // Avoid a premultiply/unpremultiply round trip on already sized RGBA.
        if bpp == 4 && w.max(h) <= 2048 {
            return Ok((w, h, pixels));
        }
        let frame = factory.CreateBitmapFromMemory(w, h, &format, w * bpp, &pixels)?;
        return scale_rgba(&factory, &frame.cast()?, w, h);
    }
    let stream = factory.CreateStream()?;
    stream.InitializeFromMemory(data)?;
    let decoder =
        factory.CreateDecoderFromStream(&stream, null(), WICDecodeMetadataCacheOnDemand)?;
    let frame = decoder.GetFrame(0)?;
    let (mut w, mut h) = (0, 0);
    frame.GetSize(&mut w, &mut h)?;
    check_size(w, h)?;
    scale_rgba(&factory, &frame.cast()?, w, h)
}
fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w as u64 * h as u64 > 70_000_000 {
        return Err(E_INVALIDARG.into());
    }
    Ok(())
}
unsafe fn scale_rgba(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapSource,
    mut w: u32,
    mut h: u32,
) -> Result<(u32, u32, Vec<u8>)> {
    let scaler = factory.CreateBitmapScaler()?;
    let k = (2048. / w.max(h) as f64).min(1.);
    w = ((w as f64 * k) as u32).max(1);
    h = ((h as f64 * k) as u32).max(1);
    scaler.Initialize(frame, w, h, WICBitmapInterpolationModeLinear)?;
    let src = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &scaler)?;
    let mut rgba = vec![0; (w * h * 4) as usize];
    src.CopyPixels(null(), w * 4, &mut rgba)?;
    Ok((w, h, rgba))
}
unsafe fn texture(d: &ID3D11Device, data: &[u8]) -> Result<(ID3D11ShaderResourceView, usize)> {
    let (w, h, pix) = decode(data)?;
    checkpoint().map_err(|_| Error::from(E_ABORT))?;
    let mut tex = None;
    d.CreateTexture2D(
        &tex_desc(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_SHADER_RESOURCE),
        Some(&D3D11_SUBRESOURCE_DATA {
            pSysMem: pix.as_ptr().cast(),
            SysMemPitch: w * 4,
            ..Default::default()
        }),
        Some(&mut tex),
    )?;
    let mut view = None;
    d.CreateShaderResourceView(tex.as_ref().unwrap(), None, Some(&mut view))?;
    Ok((view.unwrap(), pix.len()))
}

fn scan_bounds(m: &Model) -> std::result::Result<([f32; 3], [f32; 3]), String> {
    let parts = m.parts.iter().filter(|p| !p.vertices.is_empty()).count();
    if parts == 0 || parts > 8192 {
        return Err(tr(
            "No geometry or too many materials",
            "Нет геометрии или слишком много материалов",
        )
        .into());
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    let mut seen = 0usize;
    for part in &m.parts {
        for v in &part.vertices {
            if seen % 16384 == 0 {
                checkpoint()?;
            }
            seen += 1;
            for i in 0..3 {
                let n = v.pos[i];
                if !n.is_finite() || n.abs() > 1e30 {
                    return Err(tr("Invalid coordinates", "Некорректные координаты").into());
                }
                lo[i] = lo[i].min(n);
                hi[i] = hi[i].max(n);
            }
        }
    }
    Ok((lo, hi))
}

pub fn normalize(m: &mut Model) -> std::result::Result<f32, String> {
    m.parts.retain(|p| !p.vertices.is_empty());
    let (lo, hi) = scan_bounds(m)?;
    let [x, y, _] = Camera::default().axes();
    let mut extent = 0f32;
    let span = (0..3).map(|i| hi[i] - lo[i]).fold(0f32, f32::max);
    if span < 1e-30 {
        return Err(tr("Empty geometry", "Пустая геометрия").into());
    }
    m.meta.bounds_min = lo;
    m.meta.bounds_max = hi;
    m.meta.dimensions = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
    m.meta.center = [
        (lo[0] + hi[0]) * 0.5,
        (lo[1] + hi[1]) * 0.5,
        (lo[2] + hi[2]) * 0.5,
    ];
    for (idx, v) in m.parts.iter_mut().flat_map(|p| &mut p.vertices).enumerate() {
        if idx % 16384 == 0 {
            checkpoint()?;
        }
        for i in 0..3 {
            v.pos[i] = (2. * v.pos[i] - lo[i] - hi[i]) / span;
        }
        extent = extent.max(dot(x, v.pos).abs()).max(dot(y, v.pos).abs());
    }
    Ok(0.86 / extent.max(0.2))
}

pub unsafe fn upload(
    d: &ID3D11Device,
    m: Model,
    fit: f32,
    stale: impl Fn() -> bool,
) -> std::result::Result<Scene, String> {
    let mut bytes = 0;
    let meta = m.meta;
    let mut maps = Vec::new();
    for img in m.images.into_iter().take(128) {
        if stale() {
            return Err(tr("Cancelled", "Отменено").into());
        }
        if bytes >= 128 * 1024 * 1024 {
            break;
        }
        let data = match img {
            Image::File(p) => read(&p, 64 << 20).ok(),
            Image::Bytes(data) => Some(data),
        };
        let view = data
            .filter(|v| !v.is_empty() && v.len() <= 64 << 20)
            .and_then(|v| texture(d, &v).ok())
            .map(|(view, n)| {
                bytes += n;
                view
            });
        maps.push(view);
    }
    let mut batches = Vec::new();
    let mut vertices = 0;
    for part in m.parts {
        vertices += part.vertices.len();
        let n = part.vertices.len() * size_of::<Vertex>();
        bytes += n;
        if stale() {
            return Err(tr("Cancelled", "Отменено").into());
        }
        let mut buffer = None;
        d.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: n as _,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as _,
                ..Default::default()
            },
            Some(&D3D11_SUBRESOURCE_DATA {
                pSysMem: part.vertices.as_ptr().cast(),
                ..Default::default()
            }),
            Some(&mut buffer),
        )
        .map_err(|e| e.to_string())?;
        let mut variants = Vec::new();
        for v in part.variants {
            if stale() {
                return Err(tr("Cancelled", "Отменено").into());
            }
            let map = v.style.texture.and_then(|i| maps.get(i)?.clone());
            let alternate_buffer = if let Some(uvs) = v.uvs {
                if uvs.len() != part.vertices.len() {
                    continue;
                }
                let mut vertices = part.vertices.clone();
                for (vertex, uv) in vertices.iter_mut().zip(uvs) {
                    vertex.uv = uv;
                }
                let mut b = None;
                d.CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: n as u32,
                        Usage: D3D11_USAGE_IMMUTABLE,
                        BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    Some(&D3D11_SUBRESOURCE_DATA {
                        pSysMem: vertices.as_ptr().cast(),
                        ..Default::default()
                    }),
                    Some(&mut b),
                )
                .map_err(|e| e.to_string())?;
                bytes += n;
                b
            } else {
                None
            };
            variants.push(GpuVariant {
                ids: v.ids,
                style: v.style,
                map,
                buffer: alternate_buffer,
                uvs: None,
            });
        }
        batches.push(Batch {
            buffer: buffer.unwrap(),
            count: part.vertices.len() as _,
            skinned: part.skinned,
            color: part.color,
            map: part.texture.and_then(|i| maps.get(i)?.clone()),
            alpha_mode: part.alpha_mode,
            alpha_cutoff: part.alpha_cutoff,
            alpha_factor: part.alpha_factor,
            wrap_s: part.wrap_s,
            wrap_t: part.wrap_t,
            variants,
        });
    }
    let mut variant_ids: Vec<_> = batches
        .iter()
        .flat_map(|b| b.variants.iter())
        .flat_map(|v| v.ids.iter().copied())
        .collect();
    variant_ids.sort_unstable();
    variant_ids.dedup();
    let textured_parts = batches.iter().filter(|b| b.map.is_some()).count();
    let parts = batches.len();
    Ok(Scene {
        batches,
        bytes,
        faces: m.faces,
        quads: m.quads,
        triangles: m.triangles,
        vertices,
        parts,
        textured_parts,
        fit,
        meta,
        variant_ids,
    })
}

unsafe fn upload_skin_maps(
    d: &ID3D11Device,
    images: Vec<Image>,
    stale: &impl Fn() -> bool,
) -> std::result::Result<(Vec<Option<ID3D11ShaderResourceView>>, usize), String> {
    let mut bytes = 0usize;
    let mut maps = Vec::new();
    for image in images.into_iter().take(128) {
        if stale() {
            return Err(tr("Cancelled", "Отменено").into());
        }
        if bytes >= 128 * 1024 * 1024 {
            break;
        }
        let data = match image {
            Image::File(path) => read(&path, 64 << 20).ok(),
            Image::Bytes(data) => Some(data),
        };
        let view = data
            .filter(|data| !data.is_empty() && data.len() <= 64 << 20)
            .and_then(|data| texture(d, &data).ok())
            .map(|(view, size)| {
                bytes += size;
                view
            });
        maps.push(view);
    }
    Ok((maps, bytes))
}

/// Builds the dynamic GPU batches for skinned primitives on the rig worker.
/// Materials follow the static glTF loader rules; textures are uploaded once.
pub unsafe fn build_skin_scene(
    device: &ID3D11Device,
    rig: &Rig,
    assets: SkinAssets,
) -> std::result::Result<SkinScene, String> {
    let stale = || checkpoint().is_err();
    let (maps, _image_bytes) = upload_skin_maps(device, assets.images, &stale)?;
    let mut mesh_variants = assets.mesh_variants.into_iter();
    let default_material = SkinMaterial {
        color: [0.8; 3],
        texture: None,
        alpha_mode: AlphaMode::Opaque,
        alpha_cutoff: DEFAULT_ALPHA_CUTOFF,
        alpha_factor: 1.0,
        wrap_s: WrapMode::Repeat,
        wrap_t: WrapMode::Repeat,
    };
    let mut batches = Vec::new();
    for (mesh_index, mesh) in rig.meshes.iter().enumerate() {
        let mesh_variant = mesh_variants.next().unwrap_or_default();
        if stale() {
            return Err(tr("Cancelled", "Отменено").into());
        }
        if mesh.indices.is_empty() {
            continue;
        }
        let material = mesh
            .material
            .and_then(|index| assets.materials.get(index))
            .unwrap_or(&default_material);
        let map = material
            .texture
            .and_then(|index| maps.get(index).cloned().flatten());
        let vertex_count = mesh.indices.len();
        let byte_width = vertex_count
            .checked_mul(size_of::<Vertex>())
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or_else(|| tr("Too many vertices", "Слишком много вершин").to_string())?;
        let mut buffer = None;
        device
            .CreateBuffer(
                &D3D11_BUFFER_DESC {
                    ByteWidth: byte_width,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as _,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as _,
                    ..Default::default()
                },
                None,
                Some(&mut buffer),
            )
            .map_err(|error| error.to_string())?;
        let variants = mesh_variant
            .into_iter()
            .map(|v| GpuVariant {
                ids: v.ids,
                style: v.style,
                map: v.style.texture.and_then(|i| maps.get(i)?.clone()),
                buffer: None,
                uvs: v.uvs,
            })
            .collect();
        batches.push(SkinBatch {
            buffer: buffer.unwrap(),
            capacity: vertex_count,
            count: 0,
            mesh: mesh_index,
            color: material.color,
            map,
            alpha_mode: material.alpha_mode,
            alpha_cutoff: material.alpha_cutoff,
            alpha_factor: material.alpha_factor,
            wrap_s: material.wrap_s,
            wrap_t: material.wrap_t,
            variants,
        });
    }
    Ok(SkinScene {
        batches,
        fit: 0.0,
        variant: None,
    })
}

// Render-facing entry point for paired comparison: normalizes a raw source model
// into the immutable common frame and uploads it with the pair's shared fit.
// Both models of a pair must pass through the same frame; the caller/SM-02 still
// renders both scenes with one camera and paired passes. No GPU validation happens
// here beyond the existing upload path.
#[allow(dead_code)]
pub unsafe fn upload_in_frame(
    d: &ID3D11Device,
    mut m: Model,
    frame: &CommonFrame,
    stale: impl Fn() -> bool,
) -> std::result::Result<Scene, String> {
    validate_common_frame(frame)?;
    normalize_in_frame(&mut m, frame)?;
    if stale() {
        return Err(tr("Cancelled", "Отменено").into());
    }
    upload(d, m, frame.fit, stale)
}

// Shared cancellation classification for paired rendering: either the caller's
// stale token or the thread-local model checkpoint counts as cancellation.
#[allow(dead_code)]
fn compare_cancelled(stale: bool) -> bool {
    stale || checkpoint().is_err()
}

// Compact paired passes for one source-anchored CommonFrame. The source GPU
// scene is dropped before the candidate is loaded/uploaded; only source passes
// and the immutable frame remain in RAM. Both renders use the same frame,
// camera and viewport. Candidate loading is a callback so the caller can parse
// the second model only after the first heavy scene is released.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
pub struct PairPasses {
    pub frame: CommonFrame,
    pub reference: ComparePasses,
    pub candidate: ComparePasses,
}

#[allow(dead_code)]
pub unsafe fn render_pair_passes(
    renderer: &Renderer,
    source: Model,
    camera: Camera,
    viewport: (u32, u32),
    options: &crate::compare::CompareOptions,
    limits: &crate::compare::CompareLimits,
    stale: impl Fn() -> bool,
    load_candidate: impl FnOnce() -> std::result::Result<Model, String>,
) -> std::result::Result<PairPasses, crate::compare::CompareError> {
    use crate::compare::{validate_view_request, CompareError, IncompleteReason};
    let cancelled = || compare_cancelled(stale());
    validate_view_request(viewport, options, limits)?;
    if cancelled() {
        return Err(CompareError::Cancelled);
    }
    validate_camera(camera).map_err(CompareError::InvalidInput)?;
    let frame = CommonFrame::source_anchored(&source, camera, viewport).map_err(|msg| {
        if cancelled() {
            CompareError::Cancelled
        } else {
            CompareError::Incomplete {
                reason: IncompleteReason::InvalidFrame,
                detail: Some(msg),
            }
        }
    })?;
    let reference = {
        let scene = upload_in_frame(&renderer.device, source, &frame, &stale).map_err(|msg| {
            if cancelled() {
                CompareError::Cancelled
            } else {
                CompareError::Incomplete {
                    reason: IncompleteReason::InvalidFrame,
                    detail: Some(msg),
                }
            }
        })?;
        let passes = renderer.render_passes(&scene, &frame).map_err(|err| {
            if cancelled() {
                CompareError::Cancelled
            } else {
                CompareError::RenderFailed(err.to_string())
            }
        })?;
        passes
    };
    if cancelled() {
        return Err(CompareError::Cancelled);
    }
    let candidate_model = load_candidate().map_err(|msg| {
        if cancelled() {
            CompareError::Cancelled
        } else {
            CompareError::RenderFailed(msg)
        }
    })?;
    if cancelled() {
        return Err(CompareError::Cancelled);
    }
    let candidate = {
        let scene =
            upload_in_frame(&renderer.device, candidate_model, &frame, &stale).map_err(|msg| {
                if cancelled() {
                    CompareError::Cancelled
                } else {
                    CompareError::Incomplete {
                        reason: IncompleteReason::InvalidFrame,
                        detail: Some(msg),
                    }
                }
            })?;
        let passes = renderer.render_passes(&scene, &frame).map_err(|err| {
            if cancelled() {
                CompareError::Cancelled
            } else {
                CompareError::RenderFailed(err.to_string())
            }
        })?;
        passes
    };
    if cancelled() {
        return Err(CompareError::Cancelled);
    }
    Ok(PairPasses {
        frame,
        reference,
        candidate,
    })
}

// Encodes top-down RGBA pixels as PNG through the built-in Windows WIC codec.
pub unsafe fn encode_png(w: u32, h: u32, pixels: &[u8]) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || pixels.len() != (w as usize * h as usize * 4) {
        return Err(E_INVALIDARG.into());
    }
    let factory: IWICImagingFactory =
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = factory.CreateStream()?;
    let memory = CreateStreamOnHGlobal(None, TRUE)?;
    stream.InitializeFromIStream(&memory)?;
    let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let (mut frame, mut bag) = (None, None);
    encoder.CreateNewFrame(&mut frame, &mut bag)?;
    let frame = frame.unwrap();
    frame.Initialize(None::<&windows::Win32::System::Com::StructuredStorage::IPropertyBag2>)?;
    frame.SetSize(w, h)?;
    let mut format = GUID_WICPixelFormat32bppRGBA;
    frame.SetPixelFormat(&mut format)?;
    // WIC's PNG encoder usually negotiates 32bpp BGRA or 24bpp BGR even when
    // asked for RGBA, so convert the pixels to the format it actually chose.
    let (converted, stride): (Option<Vec<u8>>, u32) = if format == GUID_WICPixelFormat32bppBGRA {
        let mut data = Vec::with_capacity(pixels.len());
        for px in pixels.chunks_exact(4) {
            data.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        (Some(data), w * 4)
    } else if format == GUID_WICPixelFormat24bppBGR || format == GUID_WICPixelFormat24bppRGB {
        let mut data = Vec::with_capacity(w as usize * h as usize * 3);
        let bgr = format == GUID_WICPixelFormat24bppBGR;
        for px in pixels.chunks_exact(4) {
            if bgr {
                data.extend_from_slice(&[px[2], px[1], px[0]]);
            } else {
                data.extend_from_slice(&[px[0], px[1], px[2]]);
            }
        }
        (Some(data), w * 3)
    } else {
        (None, w * 4)
    };
    let data = converted.as_deref().unwrap_or(pixels);
    frame.WritePixels(h, stride, data)?;
    frame.Commit()?;
    encoder.Commit()?;
    let mut end = 0u64;
    memory.Seek(0, STREAM_SEEK_END, Some(&mut end))?;
    memory.Seek(0, STREAM_SEEK_SET, None)?;
    if end > u32::MAX as u64 {
        return Err(E_OUTOFMEMORY.into());
    }
    let mut png = vec![0u8; end as usize];
    let mut read = 0u32;
    memory
        .Read(png.as_mut_ptr().cast(), end as u32, Some(&mut read))
        .ok()?;
    png.truncate(read as usize);
    Ok(png)
}

// Low resolution, depth-tested silhouette previews. No full-size textures or GPU readbacks.
pub const SIDE: usize = 112;
pub fn preview(m: &Model, fit: f32) -> Vec<u32> {
    let mut color = vec![0x101010; SIDE * SIDE];
    let mut zbuf = vec![10.; SIDE * SIDE];
    let [x, y, z] = Camera::default().axes();
    let k = SIDE as f32 * 0.5;
    // Bound the thumbnail cost even for huge triangles with extreme overdraw.
    let mut budget = 2_000_000usize;
    let stride = m
        .parts
        .iter()
        .map(|p| p.vertices.len())
        .sum::<usize>()
        .div_ceil(480_000)
        .max(1);
    for part in &m.parts {
        for tri in part.vertices.chunks_exact(3).step_by(stride) {
            let project = |v: Vertex| {
                [
                    k * (1. + dot(x, v.pos) * fit),
                    k * (1. - dot(y, v.pos) * fit),
                    dot(z, v.pos),
                ]
            };
            let [a, b, c] = [project(tri[0]), project(tri[1]), project(tri[2])];
            let diff = |p: [f32; 3]| [p[0] - a[0], p[1] - a[1], (p[2] - a[2]) * k * fit];
            let (u, v) = (diff(b), diff(c));
            let det = u[0] * v[1] - v[0] * u[1];
            if det.abs() < 0.00001 {
                continue;
            }
            let n = [u[1] * v[2] - v[1] * u[2], u[2] * v[0] - v[2] * u[0], det];
            let t = 120. + 110. * (dot(n, [0.25, 0.65, 0.7]) / dot(n, n).sqrt()).abs();
            let rgb = part.color.map(|c| (t * c.clamp(0.25, 1.)) as u32);
            let bounds = |i: usize| {
                (a[i].min(b[i]).min(c[i]) as usize)
                    ..((a[i].max(b[i]).max(c[i]) as usize + 1).min(SIDE))
            };
            let area = bounds(1).len() * bounds(0).len();
            if area > budget {
                return color;
            }
            budget -= area;
            for j in bounds(1) {
                for i in bounds(0) {
                    let (px, py) = (i as f32 + 0.5 - a[0], j as f32 + 0.5 - a[1]);
                    let r = (px * v[1] - py * v[0]) / det;
                    let s = (py * u[0] - px * u[1]) / det;
                    if r >= 0. && s >= 0. && r + s <= 1. {
                        let depth = a[2] + r * (b[2] - a[2]) + s * (c[2] - a[2]);
                        let idx = j * SIDE + i;
                        if depth < zbuf[idx] {
                            zbuf[idx] = depth;
                            color[idx] = rgb[0] << 16 | rgb[1] << 8 | rgb[2];
                        }
                    }
                }
            }
        }
    }
    color
}

#[cfg(test)]
#[test]
fn alpha_params_encode_mode_cutoff_and_factor() {
    assert_eq!(alpha_params(AlphaMode::Opaque, 0.5, 0.0), [0., 0.5, 0., 0.]);
    assert_eq!(
        alpha_params(AlphaMode::Mask, 0.25, 0.75),
        [1., 0.25, 0.75, 0.]
    );
    assert_eq!(alpha_params(AlphaMode::Blend, 0.5, 0.5), [2., 0.5, 0.5, 0.]);
    assert_eq!(
        alpha_params(AlphaMode::LegacyCutout, 0.18, 1.0),
        [3., 0.18, 1., 0.]
    );
    assert_eq!(sampler_index(WrapMode::Repeat, WrapMode::Repeat), 0);
    assert_eq!(sampler_index(WrapMode::ClampToEdge, WrapMode::Repeat), 3);
    assert_eq!(
        sampler_index(WrapMode::MirroredRepeat, WrapMode::ClampToEdge),
        7
    );
}

#[cfg(test)]
#[test]
fn normalize_records_source_bounds_in_meta() {
    let mut m = Model::default();
    m.parts.push(Part {
        vertices: vec![
            Vertex {
                pos: [0., 0., 0.],
                ..Default::default()
            },
            Vertex {
                pos: [2., 0., 0.],
                ..Default::default()
            },
            Vertex {
                pos: [0., 1., 0.],
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    normalize(&mut m).unwrap();
    assert_eq!(m.meta.bounds_min, [0., 0., 0.]);
    assert_eq!(m.meta.bounds_max, [2., 1., 0.]);
    assert_eq!(m.meta.dimensions, [2., 1., 0.]);
    assert_eq!(m.meta.center, [1., 0.5, 0.]);
}

#[cfg(test)]
fn test_model(points: &[[f32; 3]]) -> Model {
    let mut m = Model::default();
    m.parts.push(Part {
        vertices: points
            .iter()
            .map(|&pos| Vertex {
                pos,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    });
    m
}

#[cfg(test)]
fn cube_points() -> Vec<[f32; 3]> {
    let mut points = Vec::with_capacity(8);
    for x in [0., 1.] {
        for y in [0., 1.] {
            for z in [0., 1.] {
                points.push([x, y, z]);
            }
        }
    }
    points
}

#[cfg(test)]
fn protrusion_points() -> Vec<[f32; 3]> {
    let mut points = Vec::with_capacity(8);
    for x in [1., 2.] {
        for y in [0.25, 0.75] {
            for z in [0.25, 0.75] {
                points.push([x, y, z]);
            }
        }
    }
    points
}

#[cfg(test)]
fn assert_pixels_eq(a: [f32; 2], b: [f32; 2]) {
    assert!(
        (a[0] - b[0]).abs() <= 1e-4 && (a[1] - b[1]).abs() <= 1e-4,
        "{a:?} != {b:?}"
    );
}

#[cfg(test)]
#[test]
fn common_frame_projects_pair_cube_vertices_identically() {
    let cube = test_model(&cube_points());
    let mut with_protrusion = cube_points();
    with_protrusion.extend(protrusion_points());
    let protrusion = test_model(&with_protrusion);
    let frame = CommonFrame::new(&cube, &protrusion, Camera::default(), (640, 480)).unwrap();
    assert_eq!(frame.bounds_min, [0., 0., 0.]);
    assert_eq!(frame.bounds_max, [2., 1., 1.]);
    assert_eq!(frame.center, [1., 0.5, 0.5]);
    assert_eq!(frame.span, 2.);
    assert!(frame.fit.is_finite() && frame.fit > 0.);

    let mut a = cube;
    let mut b = protrusion;
    normalize_in_frame(&mut a, &frame).unwrap();
    normalize_in_frame(&mut b, &frame).unwrap();
    assert_eq!(a.meta.bounds_max, [1., 1., 1.]);
    assert_eq!(b.meta.bounds_max, [2., 1., 1.]);
    assert_eq!(a.meta.dimensions, [1., 1., 1.]);
    assert_eq!(b.meta.dimensions, [2., 1., 1.]);

    let source_points = cube_points();
    let first_pixel = frame
        .matrices
        .pixels(a.parts[0].vertices[0].pos, frame.viewport);
    let mut moved = false;
    for (idx, (va, vb)) in a.parts[0]
        .vertices
        .iter()
        .zip(&b.parts[0].vertices)
        .enumerate()
    {
        assert_eq!(va.pos, vb.pos);
        let pa = frame.matrices.pixels(va.pos, frame.viewport);
        let pb = frame.matrices.pixels(vb.pos, frame.viewport);
        assert_pixels_eq(pa, pb);
        let source = frame.normalized_to_source(va.pos);
        for i in 0..3 {
            assert!((source[i] - source_points[idx][i]).abs() < 1e-5);
        }
        moved |= (pa[0] - first_pixel[0]).abs() > 1e-3 || (pa[1] - first_pixel[1]).abs() > 1e-3;
    }
    assert!(moved);
}

#[cfg(test)]
#[test]
fn common_frame_preserves_pixels_when_protrusion_is_deleted() {
    let mut original_points = cube_points();
    original_points.extend(protrusion_points());
    let original = test_model(&original_points);
    let mut variant_points = original_points.clone();
    let variant = test_model(&variant_points);
    let mut copy = test_model(&original_points);
    let camera = Camera::default();
    let viewport = (512, 512);
    let before = CommonFrame::new(&original, &variant, camera, viewport).unwrap();

    let mut original_n = test_model(&original_points);
    let mut variant_n = test_model(&variant_points);
    normalize_in_frame(&mut original_n, &before).unwrap();
    normalize_in_frame(&mut variant_n, &before).unwrap();
    let before_pixels: Vec<_> = variant_n.parts[0]
        .vertices
        .iter()
        .map(|v| before.matrices.pixels(v.pos, viewport))
        .collect();
    for (vo, vv) in original_n.parts[0]
        .vertices
        .iter()
        .zip(&variant_n.parts[0].vertices)
    {
        assert_pixels_eq(
            before.matrices.pixels(vo.pos, viewport),
            before.matrices.pixels(vv.pos, viewport),
        );
    }

    // Copies project identically under the same common frame.
    normalize_in_frame(&mut copy, &before).unwrap();
    assert_eq!(copy.parts[0].vertices.len(), original_points.len());
    for (vc, vo) in copy.parts[0]
        .vertices
        .iter()
        .zip(&original_n.parts[0].vertices)
    {
        assert_eq!(vc.pos, vo.pos);
        assert_pixels_eq(
            before.matrices.pixels(vc.pos, viewport),
            before.matrices.pixels(vo.pos, viewport),
        );
    }

    // Delete the protrusion from the variant. The remaining cube vertices keep
    // their normalized positions and projected pixels in the original frame.
    variant_points.truncate(8);
    let mut deleted = test_model(&variant_points);
    normalize_in_frame(&mut deleted, &before).unwrap();
    assert_eq!(deleted.meta.bounds_max, [1., 1., 1.]);
    for (idx, v) in deleted.parts[0].vertices.iter().enumerate() {
        assert_eq!(v.pos, variant_n.parts[0].vertices[idx].pos);
        let after = before.matrices.pixels(v.pos, viewport);
        assert_pixels_eq(after, before_pixels[idx]);
    }

    // The original still defines the pair bounds, so recomputing the pair frame
    // for original + deleted variant keeps the same scale and pixels.
    let deleted_model = test_model(&variant_points);
    let after = CommonFrame::new(&original, &deleted_model, camera, viewport).unwrap();
    assert_eq!(after.bounds_min, before.bounds_min);
    assert_eq!(after.bounds_max, before.bounds_max);
    assert_eq!(after.center, before.center);
    assert_eq!(after.span, before.span);
    assert_eq!(after.fit, before.fit);
    let mut deleted_in_new = test_model(&variant_points);
    normalize_in_frame(&mut deleted_in_new, &after).unwrap();
    for (idx, v) in deleted_in_new.parts[0].vertices.iter().enumerate() {
        let px = after.matrices.pixels(v.pos, viewport);
        assert_pixels_eq(px, before_pixels[idx]);
    }
}

#[cfg(test)]
#[test]
fn source_anchored_frame_uses_only_source_bounds() {
    let cube = test_model(&cube_points());
    let mut extended_points = cube_points();
    extended_points.extend(protrusion_points());
    let extended = test_model(&extended_points);
    let camera = Camera::default();
    let viewport = (320, 240);
    let anchored = CommonFrame::source_anchored(&cube, camera, viewport).unwrap();
    let pair = CommonFrame::new(&cube, &extended, camera, viewport).unwrap();
    assert_eq!(anchored.bounds_min, [0., 0., 0.]);
    assert_eq!(anchored.bounds_max, [1., 1., 1.]);
    assert_eq!(anchored.center, [0.5, 0.5, 0.5]);
    assert_eq!(anchored.span, 1.);
    assert_eq!(pair.bounds_max, [2., 1., 1.]);
    assert_ne!(pair.span, anchored.span);

    let mut candidate = extended;
    normalize_in_frame(&mut candidate, &anchored).unwrap();
    assert_eq!(candidate.meta.bounds_max[0], 2.);
    // Geometry outside the source bounds is kept and normalized in the source frame.
    assert!(candidate.parts[0]
        .vertices
        .iter()
        .any(|v| v.pos[0] > anchored.source_to_normalized([1., 1., 1.])[0]));
}

#[cfg(test)]
#[test]
fn compare_cancellation_checks_stale_and_checkpoint() {
    use std::sync::{atomic::AtomicBool, Arc};
    assert!(!compare_cancelled(false));
    assert!(compare_cancelled(true));
    let cancelled = with_cancel(Arc::new(AtomicBool::new(true)), || compare_cancelled(false));
    assert!(cancelled);
    let cancelled = with_cancel(Arc::new(AtomicBool::new(false)), || {
        compare_cancelled(false)
    });
    assert!(!cancelled);
}

#[cfg(test)]
#[test]
fn single_model_auto_fit_still_uses_own_bounds() {
    let mut cube = test_model(&cube_points());
    let mut protruded_points = cube_points();
    protruded_points.extend(protrusion_points());
    let mut protruded = test_model(&protruded_points);
    let cube_fit = normalize(&mut cube).unwrap();
    let protruded_fit = normalize(&mut protruded).unwrap();
    assert!(cube_fit.is_finite() && cube_fit > 0.);
    assert!(protruded_fit.is_finite() && protruded_fit > 0.);
    assert_ne!(cube_fit, protruded_fit);
    assert_eq!(protruded.meta.dimensions, [2., 1., 1.]);
    assert_eq!(cube.meta.dimensions, [1., 1., 1.]);
}

#[cfg(test)]
#[test]
fn common_frame_rejects_bad_view_camera_fit_and_cancellation() {
    use std::sync::{atomic::AtomicBool, Arc};

    let cube = test_model(&cube_points());
    let camera = Camera::default();
    assert!(CommonFrame::new(&cube, &cube, camera, (0, 64)).is_err());
    assert!(CommonFrame::new(&cube, &cube, camera, (64, 0)).is_err());
    for bad in [
        Camera {
            yaw: f32::NAN,
            ..camera
        },
        Camera {
            pitch: f32::INFINITY,
            ..camera
        },
        Camera {
            zoom: f32::NAN,
            ..camera
        },
        Camera { zoom: 0., ..camera },
        Camera {
            zoom: -1.,
            ..camera
        },
        Camera {
            x: f32::NAN,
            ..camera
        },
        Camera {
            y: f32::INFINITY,
            ..camera
        },
    ] {
        assert!(CommonFrame::new(&cube, &cube, bad, (64, 64)).is_err());
    }
    for fit in [0., -1., f32::NAN, f32::INFINITY] {
        assert!(checked_frame_matrices(fit, camera, (64, 64)).is_err());
    }
    assert!(checked_frame_matrices(f32::MAX, camera, (64, 64)).is_err());

    let frame = CommonFrame::new(&cube, &cube, camera, (64, 64)).unwrap();
    assert!(frame.with_view(camera, (0, 64)).is_err());
    assert!(frame
        .with_view(
            Camera {
                yaw: f32::NAN,
                ..camera
            },
            (64, 64),
        )
        .is_err());
    let moved = frame
        .with_view(
            Camera {
                yaw: 1.,
                zoom: 2.,
                x: 0.1,
                ..camera
            },
            (128, 96),
        )
        .unwrap();
    assert_eq!(moved.center, frame.center);
    assert_eq!(moved.span, frame.span);
    assert_eq!(moved.fit, frame.fit);
    assert_eq!(moved.camera.yaw, 1.);
    assert_eq!(moved.viewport, (128, 96));
    assert_eq!(
        moved.matrices,
        checked_frame_matrices(moved.fit, moved.camera, moved.viewport).unwrap()
    );
    assert_ne!(moved.matrices, frame.matrices);
    assert_eq!(frame.camera, camera);
    assert_eq!(frame.viewport, (64, 64));

    let mut stale = frame;
    stale.viewport = (128, 96);
    assert!(validate_common_frame(&stale).is_err());

    let cancel = Arc::new(AtomicBool::new(true));
    let cancelled = with_cancel(cancel, || CommonFrame::new(&cube, &cube, camera, (64, 64)));
    assert!(cancelled.is_err());
    let cancel = Arc::new(AtomicBool::new(true));
    let mut model = test_model(&cube_points());
    let cancelled = with_cancel(cancel, || normalize_in_frame(&mut model, &frame));
    assert!(cancelled.is_err());
}

#[cfg(test)]
#[test]
fn png_encoder_round_trips_through_wic() {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255, 10, 20, 30, 255, 40,
            50, 60, 255,
        ];
        let png = encode_png(3, 2, &pixels).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (w, h, decoded) = decode(&png).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(decoded, pixels);
        assert!(encode_png(0, 2, &[]).is_err());
        CoUninitialize();
    }
}

#[cfg(test)]
#[test]
fn webp_decode_preserves_color_and_alpha() {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        for (color, bytes, expected) in [
            (
                image_webp::ColorType::Rgb8,
                &[34, 128, 210][..],
                [34, 128, 210, 255],
            ),
            (
                image_webp::ColorType::Rgba8,
                &[1, 50, 99, 123][..],
                [1, 50, 99, 123],
            ),
        ] {
            let mut webp = Vec::new();
            image_webp::WebPEncoder::new(&mut webp)
                .encode(bytes, 1, 1, color)
                .unwrap();
            let (w, h, pix) = decode(&webp).unwrap();
            assert_eq!((w, h), (1, 1));
            assert_eq!(pix, expected);
        }
        CoUninitialize();
    }
}
