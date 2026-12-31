use crate::{i18n::tr, model::*};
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
pub struct Renderer {
    pub device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap: IDXGISwapChain,
    size: (u32, u32),
    targets: Option<Targets>,
    params: ID3D11Buffer,
}
pub struct Batch {
    buffer: ID3D11Buffer,
    count: u32,
    color: [f32; 3],
    map: Option<ID3D11ShaderResourceView>,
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
}
#[derive(Clone, Copy)]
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
        let ps = compile(s!("ps"), s!("ps_5_0"))?;
        let (mut vertex, mut pixel, mut layout) = (None, None, None);
        device.CreateVertexShader(&vs, None, Some(&mut vertex))?;
        device.CreatePixelShader(&ps, None, Some(&mut pixel))?;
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
        let mut sampler = None;
        device.CreateSamplerState(
            &D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressV: D3D11_TEXTURE_ADDRESS_WRAP,
                AddressW: D3D11_TEXTURE_ADDRESS_WRAP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            },
            Some(&mut sampler),
        )?;
        ctx.PSSetSamplers(0, Some(&[sampler]));
        let mut buf = None;
        device.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: 80,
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
            size: (0, 0),
            targets: None,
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
    unsafe fn render_scene(
        &self,
        (w, h): (u32, u32),
        rt: &ID3D11RenderTargetView,
        ds: &ID3D11DepthStencilView,
        scene: Option<&Scene>,
        cam: Camera,
        textured: bool,
        edges: bool,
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
        if let Some(scene) = scene {
            let scale = scene.fit * cam.zoom * w.min(h) as f32;
            let [x, y, z] = cam.axes();
            let row = |a: [f32; 3], k: f32, b: f32| [a[0] * k, a[1] * k, a[2] * k, b];
            let mut data = [
                row(x, scale / w as f32, cam.x),
                row(y, scale / h as f32, cam.y),
                row(z, 0.27, 0.5),
                [0.; 4],
                [if edges { 1. } else { 0. }, 0., 0., 0.],
            ];
            for b in &scene.batches {
                let map = if textured { b.map.clone() } else { None };
                let [r, g, bv] = if textured { b.color } else { [0.88; 3] };
                data[3] = [r, g, bv, if map.is_some() { 1. } else { 0. }];
                ctx.UpdateSubresource(&self.params, 0, None, data.as_ptr().cast(), 0, 0);
                ctx.PSSetShaderResources(0, Some(&[map]));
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
            ctx.IASetVertexBuffers(0, 1, Some(&None), Some(&0), Some(&0));
        }
        ctx.OMSetRenderTargets(None, None);
    }

    pub unsafe fn draw(
        &mut self,
        (w, h): (u32, u32),
        scene: Option<&Scene>,
        cam: Camera,
        textured: bool,
        edges: bool,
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
        self.render_scene((w, h), rt, ds, scene, cam, textured, edges);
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
        cam: Camera,
        textured: bool,
        edges: bool,
    ) -> Result<Vec<u8>> {
        let mut color = None;
        self.device.CreateTexture2D(
            &tex_desc(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_RENDER_TARGET),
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
        let mut desc = tex_desc(w, h, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_SHADER_RESOURCE);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as _;
        let mut staging = None;
        self.device
            .CreateTexture2D(&desc, None, Some(&mut staging))?;
        let staging = staging.unwrap();
        self.render_scene(
            (w, h),
            rt.as_ref().unwrap(),
            ds.as_ref().unwrap(),
            Some(scene),
            cam,
            textured,
            edges,
        );
        self.ctx.CopyResource(&staging, &color);
        self.ctx.Flush();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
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
        self.ctx.Unmap(&staging, 0);
        Ok(pixels)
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

pub fn normalize(m: &mut Model) -> std::result::Result<f32, String> {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    m.parts.retain(|p| !p.vertices.is_empty());
    if m.parts.is_empty() || m.parts.len() > 8192 {
        return Err(tr(
            "No geometry or too many materials",
            "Нет геометрии или слишком много материалов",
        )
        .into());
    }
    for (idx, v) in m.parts.iter().flat_map(|p| &p.vertices).enumerate() {
        if idx % 16384 == 0 {
            checkpoint()?;
        }
        for i in 0..3 {
            let n = v.pos[i];
            if !n.is_finite() || n.abs() > 1e30 {
                return Err(tr("Invalid coordinates", "Некорректные координаты").into());
            }
            lo[i] = lo[i].min(n);
            hi[i] = hi[i].max(n);
        }
    }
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
        batches.push(Batch {
            buffer: buffer.unwrap(),
            count: part.vertices.len() as _,
            color: part.color,
            map: part.texture.and_then(|i| maps.get(i)?.clone()),
        });
    }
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
