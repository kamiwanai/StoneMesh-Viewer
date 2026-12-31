#![allow(dead_code)]
// CPU comparison metrics for SM-02/SM-03 passes rendered through one CommonFrame.
// This module is intentionally independent from D3D11 so the contract can be
// exercised by a standalone Rust harness. GPU pairing lives in graphics.rs.
//
// Result contract (SM-04 -> SM-05/SM-07):
// - compare_view() only returns Ok(ViewComparison) when both render passes are
//   structurally complete and non-empty. Every failure (cancelled, invalid input,
//   limit exceeded, missing/incomplete render, empty geometry) is an Err and is
//   never a successful comparison. Complete means "metrics calculated"; it is
//   not an acceptance verdict and no pass/fail threshold is applied.
// - Coordinates are zero-based pixels from the top-left corner. Viewport and
//   every PixelRect width/height are explicit. Bitmap rows are tightly packed.
// - coverage is the untextured binary geometry mask. geometry missing/extra
//   pixels are split topologically: a missing component that touches the
//   reference exterior background or the viewport border is an exterior shape
//   loss, otherwise it is an internal hole. Extra pixels are external or fill an
//   enclosed reference hole according to the reference background flood fill.
// - depth is compared on geometry overlap (coverage intersection). Missing and
//   extra geometry are reported by coverage, not as depth errors.
// - base_color RGB is compared on pixels visible in BOTH alpha_visible masks.
//   alpha_visible is the real OPAQUE/MASK/LEGACY_CUTOUT visibility result.
// - alpha_blend_coverage and has_blend are diagnostic only. Any has_blend or
//   non-zero blend coverage marks the result blend_dependent and
//   visibility_verified=false; alpha_blend_coverage is never treated as verified
//   translucent compositing.
// - depth_tolerance/color_tolerance only decide whether a pixel contributes to
//   mismatch/changed counts and tile reasons. They are explicit calibration
//   inputs (defaults are exact 0), not final acceptance thresholds.
use crate::{
    graphics::{ComparePasses, DEPTH_EMPTY},
    i18n::tr,
    model::checkpoint,
};

// Compact pass buffers per scene: coverage (1) + depth (4) + base_color (4) +
// alpha_visible (1) + alpha_blend_coverage (1) bytes per pixel.
pub const PASS_BYTES_PER_PIXEL: usize = 11;
pub const HARD_MAX_VIEWPORT_SIDE: u32 = 2048;
pub const HARD_MAX_VIEWPORT_PIXELS: usize = 4_194_304;
pub const HARD_MAX_TILES: usize = 16_384;
pub const HARD_MAX_WORST_TILES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompareLimits {
    pub max_viewport_side: u32,
    pub max_viewport_pixels: usize,
    pub max_tiles: usize,
    pub max_worst_tiles: usize,
}
impl Default for CompareLimits {
    fn default() -> Self {
        Self {
            max_viewport_side: HARD_MAX_VIEWPORT_SIDE,
            max_viewport_pixels: HARD_MAX_VIEWPORT_PIXELS,
            max_tiles: HARD_MAX_TILES,
            max_worst_tiles: 16,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompareOptions {
    pub tile_size: u32,
    pub depth_tolerance: f32,
    pub color_tolerance: u8,
}
impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            tile_size: 32,
            depth_tolerance: 0.0,
            color_tolerance: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareStatus {
    Complete,
    Incomplete,
    Cancelled,
    Error,
}
impl CompareStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Incomplete => "incomplete",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
        }
    }
    pub fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncompleteReason {
    MissingRender,
    InvalidFrame,
    ViewportMismatch,
    BufferLengthMismatch,
    InvalidMask,
    InvalidDepth,
    InvalidBaseColor,
    EmptyGeometry,
}
impl IncompleteReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::MissingRender => "missing_render",
            Self::InvalidFrame => "invalid_frame",
            Self::ViewportMismatch => "viewport_mismatch",
            Self::BufferLengthMismatch => "buffer_length_mismatch",
            Self::InvalidMask => "invalid_mask",
            Self::InvalidDepth => "invalid_depth",
            Self::InvalidBaseColor => "invalid_base_color",
            Self::EmptyGeometry => "empty_geometry",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CompareError {
    Cancelled,
    InvalidInput(String),
    LimitExceeded(String),
    Incomplete {
        reason: IncompleteReason,
        detail: Option<String>,
    },
    RenderFailed(String),
}
impl CompareError {
    pub fn status(&self) -> CompareStatus {
        match self {
            Self::Cancelled => CompareStatus::Cancelled,
            Self::Incomplete { .. } => CompareStatus::Incomplete,
            Self::InvalidInput(_) | Self::LimitExceeded(_) | Self::RenderFailed(_) => {
                CompareStatus::Error
            }
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::InvalidInput(_) => "invalid_input",
            Self::LimitExceeded(_) => "limit_exceeded",
            Self::Incomplete { reason, .. } => reason.code(),
            Self::RenderFailed(_) => "render_failed",
        }
    }
    fn incomplete(reason: IncompleteReason, detail: impl Into<String>) -> Self {
        Self::Incomplete {
            reason,
            detail: Some(detail.into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MaskDiff {
    pub reference_pixels: usize,
    pub candidate_pixels: usize,
    pub intersection_pixels: usize,
    pub union_pixels: usize,
    pub iou: Option<f64>,
    pub missing_pixels: usize,
    pub extra_pixels: usize,
    pub exterior_missing_pixels: usize,
    pub interior_hole_pixels: usize,
    pub exterior_extra_pixels: usize,
    pub interior_extra_pixels: usize,
    pub exterior_loss_components: usize,
    pub interior_hole_components: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DepthComparison {
    pub overlap_pixels: usize,
    pub mismatch_pixels: usize,
    pub max_abs_error: f32,
    pub sum_abs_error: f64,
    pub mean_abs_error: f64,
    pub tolerance: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColorComparison {
    pub overlap_pixels: usize,
    pub changed_pixels: usize,
    pub max_channel_diff: u8,
    pub sum_channel_diff: u64,
    pub mean_channel_diff: f64,
    pub tolerance: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlendDiagnostics {
    pub reference_has_blend: bool,
    pub candidate_has_blend: bool,
    pub reference_blend_pixels: usize,
    pub candidate_blend_pixels: usize,
    pub blend_diff_pixels: usize,
    // The fields below are explicit so downstream API/UI cannot present BLEND
    // coverage as verified translucent visibility or an OPAQUE/MASK result.
    pub diagnostic_only: bool,
    pub blend_dependent: bool,
    pub visibility_verified: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlphaComparison {
    pub visible: MaskDiff,
    pub blend: BlendDiagnostics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TileReason {
    MissingGeometry,
    InteriorHole,
    ExteriorShape,
    ExtraGeometry,
    DepthDifference,
    BaseColorDifference,
    AlphaVisibleDifference,
    BlendDiagnostic,
}
impl TileReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::MissingGeometry => "missing_geometry",
            Self::InteriorHole => "interior_hole",
            Self::ExteriorShape => "exterior_shape",
            Self::ExtraGeometry => "extra_geometry",
            Self::DepthDifference => "depth_difference",
            Self::BaseColorDifference => "base_color_difference",
            Self::AlphaVisibleDifference => "alpha_visible_difference",
            Self::BlendDiagnostic => "blend_diagnostic",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TileReport {
    pub rect: PixelRect,
    pub column: u32,
    pub row: u32,
    pub reference_covered_pixels: usize,
    pub candidate_covered_pixels: usize,
    pub geometry_missing_exterior_pixels: usize,
    pub geometry_missing_interior_pixels: usize,
    pub geometry_extra_exterior_pixels: usize,
    pub geometry_extra_interior_pixels: usize,
    pub depth_overlap_pixels: usize,
    pub depth_mismatch_pixels: usize,
    pub depth_max_abs_error: f32,
    pub depth_sum_abs_error: f64,
    pub depth_mean_abs_error: f64,
    pub color_overlap_pixels: usize,
    pub color_changed_pixels: usize,
    pub color_max_channel_diff: u8,
    pub color_sum_channel_diff: u64,
    pub color_mean_channel_diff: f64,
    pub alpha_visible_mismatch_pixels: usize,
    pub blend_present_pixels: usize,
    pub blend_diff_pixels: usize,
    pub affected_pixels: usize,
    pub reasons: Vec<TileReason>,
}
impl TileReport {
    fn empty(rect: PixelRect, column: u32, row: u32) -> Self {
        Self {
            rect,
            column,
            row,
            reference_covered_pixels: 0,
            candidate_covered_pixels: 0,
            geometry_missing_exterior_pixels: 0,
            geometry_missing_interior_pixels: 0,
            geometry_extra_exterior_pixels: 0,
            geometry_extra_interior_pixels: 0,
            depth_overlap_pixels: 0,
            depth_mismatch_pixels: 0,
            depth_max_abs_error: 0.0,
            depth_sum_abs_error: 0.0,
            depth_mean_abs_error: 0.0,
            color_overlap_pixels: 0,
            color_changed_pixels: 0,
            color_max_channel_diff: 0,
            color_sum_channel_diff: 0,
            color_mean_channel_diff: 0.0,
            alpha_visible_mismatch_pixels: 0,
            blend_present_pixels: 0,
            blend_diff_pixels: 0,
            affected_pixels: 0,
            reasons: Vec::new(),
        }
    }
    fn finalize(&mut self) {
        self.depth_mean_abs_error = if self.depth_overlap_pixels > 0 {
            self.depth_sum_abs_error / self.depth_overlap_pixels as f64
        } else {
            0.0
        };
        self.color_mean_channel_diff = if self.color_overlap_pixels > 0 {
            self.color_sum_channel_diff as f64 / (self.color_overlap_pixels as f64 * 3.0)
        } else {
            0.0
        };
        let missing = self.geometry_missing_exterior_pixels + self.geometry_missing_interior_pixels;
        let extra = self.geometry_extra_exterior_pixels + self.geometry_extra_interior_pixels;
        self.affected_pixels = missing
            + extra
            + self.depth_mismatch_pixels
            + self.color_changed_pixels
            + self.alpha_visible_mismatch_pixels
            + self.blend_diff_pixels;
        self.reasons.clear();
        if missing > 0 {
            self.reasons.push(TileReason::MissingGeometry);
        }
        if self.geometry_missing_interior_pixels > 0 {
            self.reasons.push(TileReason::InteriorHole);
        }
        if self.geometry_missing_exterior_pixels > 0 || self.geometry_extra_exterior_pixels > 0 {
            self.reasons.push(TileReason::ExteriorShape);
        }
        if extra > 0 {
            self.reasons.push(TileReason::ExtraGeometry);
        }
        if self.depth_mismatch_pixels > 0 {
            self.reasons.push(TileReason::DepthDifference);
        }
        if self.color_changed_pixels > 0 {
            self.reasons.push(TileReason::BaseColorDifference);
        }
        if self.alpha_visible_mismatch_pixels > 0 {
            self.reasons.push(TileReason::AlphaVisibleDifference);
        }
        if self.blend_diff_pixels > 0 {
            self.reasons.push(TileReason::BlendDiagnostic);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewComparison {
    // Coordinates in this report are zero-based pixels from the top-left corner.
    pub coordinate_origin: &'static str,
    pub viewport: (u32, u32),
    pub tile_size: u32,
    pub tile_columns: u32,
    pub tile_rows: u32,
    pub tile_count: usize,
    pub pass_bytes_per_scene: usize,
    pub tiles_with_differences: usize,
    pub coverage: MaskDiff,
    pub depth: DepthComparison,
    pub base_color: ColorComparison,
    pub alpha: AlphaComparison,
    pub worst_tiles: Vec<TileReport>,
}

pub fn validate_view_request(
    viewport: (u32, u32),
    options: &CompareOptions,
    limits: &CompareLimits,
) -> Result<(), CompareError> {
    checkpoint().map_err(|_| CompareError::Cancelled)?;
    if limits.max_viewport_side == 0
        || limits.max_viewport_side > HARD_MAX_VIEWPORT_SIDE
        || limits.max_viewport_pixels == 0
        || limits.max_viewport_pixels > HARD_MAX_VIEWPORT_PIXELS
        || limits.max_tiles == 0
        || limits.max_tiles > HARD_MAX_TILES
        || limits.max_worst_tiles == 0
        || limits.max_worst_tiles > HARD_MAX_WORST_TILES
    {
        return Err(CompareError::InvalidInput(
            tr(
                "Invalid compare limits",
                "Некорректные ограничения сравнения",
            )
            .into(),
        ));
    }
    let (w, h) = viewport;
    if w == 0 || h == 0 {
        return Err(CompareError::InvalidInput(
            tr("Invalid viewport", "Некорректная область просмотра").into(),
        ));
    }
    if w > limits.max_viewport_side || h > limits.max_viewport_side {
        return Err(CompareError::LimitExceeded(format!(
            "viewport {w}x{h} exceeds max side {}",
            limits.max_viewport_side
        )));
    }
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| CompareError::LimitExceeded("viewport pixel overflow".into()))?;
    if pixels > limits.max_viewport_pixels
        || pixels.checked_mul(PASS_BYTES_PER_PIXEL).is_none()
        || pixels.checked_mul(4).is_none()
    {
        return Err(CompareError::LimitExceeded(format!(
            "viewport {w}x{h} exceeds max pixels {}",
            limits.max_viewport_pixels
        )));
    }
    if options.tile_size == 0 {
        return Err(CompareError::InvalidInput(
            tr("Invalid tile size", "Некорректный размер тайла").into(),
        ));
    }
    if !options.depth_tolerance.is_finite() || options.depth_tolerance < 0.0 {
        return Err(CompareError::InvalidInput(
            tr("Invalid depth tolerance", "Некорректный допуск глубины").into(),
        ));
    }
    let columns = w.div_ceil(options.tile_size);
    let rows = h.div_ceil(options.tile_size);
    let tiles = (columns as usize)
        .checked_mul(rows as usize)
        .ok_or_else(|| CompareError::LimitExceeded("tile count overflow".into()))?;
    if tiles > limits.max_tiles {
        return Err(CompareError::LimitExceeded(format!(
            "tile count {tiles} exceeds max tiles {}",
            limits.max_tiles
        )));
    }
    Ok(())
}

fn validate_passes(
    passes: &ComparePasses,
    expected: (u32, u32),
    pixels: usize,
) -> Result<(), CompareError> {
    if passes.viewport != expected {
        return Err(CompareError::incomplete(
            IncompleteReason::ViewportMismatch,
            format!(
                "pass viewport {:?} does not match {:?}",
                passes.viewport, expected
            ),
        ));
    }
    let color_len = pixels
        .checked_mul(4)
        .ok_or_else(|| CompareError::LimitExceeded("base color length overflow".into()))?;
    if passes.coverage.len() != pixels
        || passes.depth.len() != pixels
        || passes.base_color.len() != color_len
        || passes.alpha_visible.len() != pixels
        || passes.alpha_blend_coverage.len() != pixels
    {
        return Err(CompareError::incomplete(
            IncompleteReason::BufferLengthMismatch,
            "pass buffer length does not match viewport".to_owned(),
        ));
    }
    for i in 0..pixels {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        let covered = passes.coverage[i];
        if covered != 0 && covered != 255 {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidMask,
                "coverage is not 0 or 255".to_owned(),
            ));
        }
        let visible = passes.alpha_visible[i];
        if visible != 0 && visible != 255 {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidMask,
                "alpha_visible is not 0 or 255".to_owned(),
            ));
        }
        let blend = passes.alpha_blend_coverage[i];
        if blend != 0 && blend != 255 {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidMask,
                "alpha_blend_coverage is not 0 or 255".to_owned(),
            ));
        }
        if covered == 0 && visible != 0 {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidMask,
                "alpha_visible is set where coverage is empty".to_owned(),
            ));
        }
        if covered == 0 && blend != 0 {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidMask,
                "alpha_blend_coverage is set where coverage is empty".to_owned(),
            ));
        }
        let depth = passes.depth[i];
        if !depth.is_finite() {
            return Err(CompareError::incomplete(
                IncompleteReason::InvalidDepth,
                "depth is not finite".to_owned(),
            ));
        }
        if covered == 255 {
            if depth == DEPTH_EMPTY || !(0.0..=1.0).contains(&depth) {
                return Err(CompareError::incomplete(
                    IncompleteReason::InvalidDepth,
                    "covered pixel has invalid depth".to_owned(),
                ));
            }
            if passes.base_color[i * 4 + 3] != 255 {
                return Err(CompareError::incomplete(
                    IncompleteReason::InvalidBaseColor,
                    "covered pixel has non-opaque base color".to_owned(),
                ));
            }
        } else {
            if depth != DEPTH_EMPTY {
                return Err(CompareError::incomplete(
                    IncompleteReason::InvalidDepth,
                    "uncovered pixel does not carry the empty depth".to_owned(),
                ));
            }
            if passes.base_color[i * 4..i * 4 + 4]
                .iter()
                .any(|&channel| channel != 0)
            {
                return Err(CompareError::incomplete(
                    IncompleteReason::InvalidBaseColor,
                    "uncovered pixel has non-zero base color".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn push_if(mask: &mut [u8], stack: &mut Vec<u32>, idx: usize, from: u8, to: u8) {
    if mask[idx] == from {
        mask[idx] = to;
        stack.push(idx as u32);
    }
}

// Splits missing/extra mask pixels into topological classes. For coverage the
// returned class vector is reused by the tile pass:
// 0 no geometry difference, 1 missing exterior, 2 missing interior hole,
// 3 extra exterior, 4 extra interior (inside an enclosed reference hole).
fn analyze_mask(
    reference: &[u8],
    candidate: &[u8],
    width: usize,
    height: usize,
) -> Result<(MaskDiff, Vec<u8>), CompareError> {
    let pixels = width * height;
    checkpoint().map_err(|_| CompareError::Cancelled)?;
    let mut bg = vec![0u8; pixels];
    let (mut reference_pixels, mut candidate_pixels, mut intersection) = (0usize, 0usize, 0usize);
    for i in 0..pixels {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        let r = reference[i] != 0;
        let c = candidate[i] != 0;
        if r {
            reference_pixels += 1;
        } else {
            bg[i] = 1;
        }
        if c {
            candidate_pixels += 1;
            if r {
                intersection += 1;
            }
        }
    }
    let missing = reference_pixels - intersection;
    let extra = candidate_pixels - intersection;
    let union = reference_pixels + candidate_pixels - intersection;

    let mut stack: Vec<u32> = Vec::new();
    let mut popped = 0usize;
    for x in 0..width {
        push_if(&mut bg, &mut stack, x, 1, 2);
        push_if(&mut bg, &mut stack, (height - 1) * width + x, 1, 2);
    }
    for y in 0..height {
        push_if(&mut bg, &mut stack, y * width, 1, 2);
        push_if(&mut bg, &mut stack, y * width + width - 1, 1, 2);
    }
    while let Some(idx) = stack.pop() {
        popped += 1;
        if popped & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        let p = idx as usize;
        let x = p % width;
        let y = p / width;
        if x > 0 {
            push_if(&mut bg, &mut stack, p - 1, 1, 2);
        }
        if x + 1 < width {
            push_if(&mut bg, &mut stack, p + 1, 1, 2);
        }
        if y > 0 {
            push_if(&mut bg, &mut stack, p - width, 1, 2);
        }
        if y + 1 < height {
            push_if(&mut bg, &mut stack, p + width, 1, 2);
        }
    }

    let mut class = vec![0u8; pixels];
    for i in 0..pixels {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        let r = reference[i] != 0;
        let c = candidate[i] != 0;
        if r && !c {
            class[i] = 5;
        } else if !r && c {
            class[i] = if bg[i] == 2 { 3 } else { 4 };
        }
    }

    let mut exterior_loss_components = 0usize;
    for i in 0..pixels {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        if class[i] != 5 {
            continue;
        }
        let x = i % width;
        let y = i / width;
        let touches_exterior = x == 0
            || y == 0
            || x + 1 == width
            || y + 1 == height
            || (x > 0 && bg[i - 1] == 2)
            || (x + 1 < width && bg[i + 1] == 2)
            || (y > 0 && bg[i - width] == 2)
            || (y + 1 < height && bg[i + width] == 2);
        if !touches_exterior {
            continue;
        }
        exterior_loss_components += 1;
        class[i] = 1;
        stack.push(i as u32);
        while let Some(idx) = stack.pop() {
            popped += 1;
            if popped & 0x3FFF == 0 {
                checkpoint().map_err(|_| CompareError::Cancelled)?;
            }
            let q = idx as usize;
            let x = q % width;
            let y = q / width;
            if x > 0 {
                push_if(&mut class, &mut stack, q - 1, 5, 1);
            }
            if x + 1 < width {
                push_if(&mut class, &mut stack, q + 1, 5, 1);
            }
            if y > 0 {
                push_if(&mut class, &mut stack, q - width, 5, 1);
            }
            if y + 1 < height {
                push_if(&mut class, &mut stack, q + width, 5, 1);
            }
        }
    }

    let mut interior_hole_components = 0usize;
    for i in 0..pixels {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        if class[i] != 5 {
            continue;
        }
        interior_hole_components += 1;
        class[i] = 2;
        stack.push(i as u32);
        while let Some(idx) = stack.pop() {
            popped += 1;
            if popped & 0x3FFF == 0 {
                checkpoint().map_err(|_| CompareError::Cancelled)?;
            }
            let q = idx as usize;
            let x = q % width;
            let y = q / width;
            if x > 0 {
                push_if(&mut class, &mut stack, q - 1, 5, 2);
            }
            if x + 1 < width {
                push_if(&mut class, &mut stack, q + 1, 5, 2);
            }
            if y > 0 {
                push_if(&mut class, &mut stack, q - width, 5, 2);
            }
            if y + 1 < height {
                push_if(&mut class, &mut stack, q + width, 5, 2);
            }
        }
    }

    let mut exterior_missing_pixels = 0usize;
    let mut interior_hole_pixels = 0usize;
    let mut exterior_extra_pixels = 0usize;
    let mut interior_extra_pixels = 0usize;
    for (i, &kind) in class.iter().enumerate() {
        if i & 0x3FFF == 0 {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
        }
        match kind {
            1 => exterior_missing_pixels += 1,
            2 => interior_hole_pixels += 1,
            3 => exterior_extra_pixels += 1,
            4 => interior_extra_pixels += 1,
            _ => {}
        }
    }
    debug_assert_eq!(exterior_missing_pixels + interior_hole_pixels, missing);
    debug_assert_eq!(exterior_extra_pixels + interior_extra_pixels, extra);

    let diff = MaskDiff {
        reference_pixels,
        candidate_pixels,
        intersection_pixels: intersection,
        union_pixels: union,
        iou: if union > 0 {
            Some(intersection as f64 / union as f64)
        } else {
            None
        },
        missing_pixels: missing,
        extra_pixels: extra,
        exterior_missing_pixels,
        interior_hole_pixels,
        exterior_extra_pixels,
        interior_extra_pixels,
        exterior_loss_components,
        interior_hole_components,
    };
    Ok((diff, class))
}

fn tile_precedes(a: &TileReport, b: &TileReport) -> bool {
    if a.affected_pixels != b.affected_pixels {
        return a.affected_pixels > b.affected_pixels;
    }
    match a.depth_max_abs_error.total_cmp(&b.depth_max_abs_error) {
        std::cmp::Ordering::Greater => return true,
        std::cmp::Ordering::Less => return false,
        std::cmp::Ordering::Equal => {}
    }
    if a.color_max_channel_diff != b.color_max_channel_diff {
        return a.color_max_channel_diff > b.color_max_channel_diff;
    }
    if a.rect.y != b.rect.y {
        return a.rect.y < b.rect.y;
    }
    a.rect.x < b.rect.x
}

fn insert_worst(list: &mut Vec<TileReport>, tile: TileReport, limit: usize) {
    if list.len() >= limit && !tile_precedes(&tile, list.last().unwrap()) {
        return;
    }
    let position = list
        .iter()
        .position(|existing| tile_precedes(&tile, existing))
        .unwrap_or(list.len());
    if position < limit {
        list.insert(position, tile);
        if list.len() > limit {
            list.pop();
        }
    }
}

pub fn compare_rendered_pair(
    reference: Option<&ComparePasses>,
    candidate: Option<&ComparePasses>,
    options: &CompareOptions,
    limits: &CompareLimits,
) -> Result<ViewComparison, CompareError> {
    checkpoint().map_err(|_| CompareError::Cancelled)?;
    let (Some(reference), Some(candidate)) = (reference, candidate) else {
        return Err(CompareError::Incomplete {
            reason: IncompleteReason::MissingRender,
            detail: None,
        });
    };
    compare_view(reference, candidate, options, limits)
}

pub fn compare_view(
    reference: &ComparePasses,
    candidate: &ComparePasses,
    options: &CompareOptions,
    limits: &CompareLimits,
) -> Result<ViewComparison, CompareError> {
    checkpoint().map_err(|_| CompareError::Cancelled)?;
    let viewport = reference.viewport;
    validate_view_request(viewport, options, limits)?;
    if candidate.viewport != viewport {
        return Err(CompareError::incomplete(
            IncompleteReason::ViewportMismatch,
            format!(
                "reference viewport {:?} does not match candidate {:?}",
                viewport, candidate.viewport
            ),
        ));
    }
    let (w, h) = viewport;
    let (width, height) = (w as usize, h as usize);
    let pixels = width
        .checked_mul(height)
        .ok_or_else(|| CompareError::LimitExceeded("viewport pixel overflow".into()))?;
    validate_passes(reference, viewport, pixels)?;
    validate_passes(candidate, viewport, pixels)?;
    checkpoint().map_err(|_| CompareError::Cancelled)?;

    let (coverage, coverage_class) =
        analyze_mask(&reference.coverage, &candidate.coverage, width, height)?;
    if coverage.union_pixels == 0 {
        return Err(CompareError::incomplete(
            IncompleteReason::EmptyGeometry,
            "both coverage masks are empty".to_owned(),
        ));
    }
    checkpoint().map_err(|_| CompareError::Cancelled)?;
    let (alpha_visible, _) = analyze_mask(
        &reference.alpha_visible,
        &candidate.alpha_visible,
        width,
        height,
    )?;
    checkpoint().map_err(|_| CompareError::Cancelled)?;

    let columns = w.div_ceil(options.tile_size);
    let rows = h.div_ceil(options.tile_size);
    let tile_count = (columns as usize)
        .checked_mul(rows as usize)
        .ok_or_else(|| CompareError::LimitExceeded("tile count overflow".into()))?;
    let max_worst = limits.max_worst_tiles.min(tile_count);
    let mut worst_tiles = Vec::with_capacity(max_worst);
    let mut tiles_with_differences = 0usize;

    let mut depth = DepthComparison {
        overlap_pixels: 0,
        mismatch_pixels: 0,
        max_abs_error: 0.0,
        sum_abs_error: 0.0,
        mean_abs_error: 0.0,
        tolerance: options.depth_tolerance,
    };
    let mut color = ColorComparison {
        overlap_pixels: 0,
        changed_pixels: 0,
        max_channel_diff: 0,
        sum_channel_diff: 0,
        mean_channel_diff: 0.0,
        tolerance: options.color_tolerance,
    };
    let mut reference_blend_pixels = 0usize;
    let mut candidate_blend_pixels = 0usize;
    let mut blend_diff_pixels = 0usize;

    for row in 0..rows {
        for column in 0..columns {
            checkpoint().map_err(|_| CompareError::Cancelled)?;
            let x0 = column.saturating_mul(options.tile_size).min(w) as usize;
            let y0 = row.saturating_mul(options.tile_size).min(h) as usize;
            let x1 = column
                .saturating_add(1)
                .saturating_mul(options.tile_size)
                .min(w) as usize;
            let y1 = row
                .saturating_add(1)
                .saturating_mul(options.tile_size)
                .min(h) as usize;
            let rect = PixelRect {
                x: x0 as u32,
                y: y0 as u32,
                width: (x1 - x0) as u32,
                height: (y1 - y0) as u32,
            };
            let mut tile = TileReport::empty(rect, column, row);
            for y in y0..y1 {
                if (y - y0) & 0x3F == 0 {
                    checkpoint().map_err(|_| CompareError::Cancelled)?;
                }
                let base_index = y * width;
                for x in x0..x1 {
                    let i = base_index + x;
                    let reference_covered = reference.coverage[i] != 0;
                    let candidate_covered = candidate.coverage[i] != 0;
                    if reference_covered {
                        tile.reference_covered_pixels += 1;
                    }
                    if candidate_covered {
                        tile.candidate_covered_pixels += 1;
                    }
                    match coverage_class[i] {
                        1 => tile.geometry_missing_exterior_pixels += 1,
                        2 => tile.geometry_missing_interior_pixels += 1,
                        3 => tile.geometry_extra_exterior_pixels += 1,
                        4 => tile.geometry_extra_interior_pixels += 1,
                        _ => {}
                    }
                    if reference_covered && candidate_covered {
                        let error = (reference.depth[i] - candidate.depth[i]).abs();
                        tile.depth_overlap_pixels += 1;
                        depth.overlap_pixels += 1;
                        if error > tile.depth_max_abs_error {
                            tile.depth_max_abs_error = error;
                        }
                        if error > depth.max_abs_error {
                            depth.max_abs_error = error;
                        }
                        tile.depth_sum_abs_error += error as f64;
                        depth.sum_abs_error += error as f64;
                        if error > depth.tolerance {
                            tile.depth_mismatch_pixels += 1;
                            depth.mismatch_pixels += 1;
                        }
                    }
                    let reference_visible = reference.alpha_visible[i] != 0;
                    let candidate_visible = candidate.alpha_visible[i] != 0;
                    if reference_visible != candidate_visible {
                        tile.alpha_visible_mismatch_pixels += 1;
                    }
                    if reference_visible && candidate_visible {
                        let base = i * 4;
                        let dr = reference.base_color[base].abs_diff(candidate.base_color[base]);
                        let dg =
                            reference.base_color[base + 1].abs_diff(candidate.base_color[base + 1]);
                        let db =
                            reference.base_color[base + 2].abs_diff(candidate.base_color[base + 2]);
                        let max_channel = dr.max(dg).max(db);
                        let sum_channel = dr as u64 + dg as u64 + db as u64;
                        tile.color_overlap_pixels += 1;
                        color.overlap_pixels += 1;
                        if max_channel > tile.color_max_channel_diff {
                            tile.color_max_channel_diff = max_channel;
                        }
                        if max_channel > color.max_channel_diff {
                            color.max_channel_diff = max_channel;
                        }
                        tile.color_sum_channel_diff += sum_channel;
                        color.sum_channel_diff += sum_channel;
                        if max_channel > color.tolerance {
                            tile.color_changed_pixels += 1;
                            color.changed_pixels += 1;
                        }
                    }
                    let reference_blend = reference.alpha_blend_coverage[i] != 0;
                    let candidate_blend = candidate.alpha_blend_coverage[i] != 0;
                    if reference_blend {
                        reference_blend_pixels += 1;
                    }
                    if candidate_blend {
                        candidate_blend_pixels += 1;
                    }
                    if reference_blend || candidate_blend {
                        tile.blend_present_pixels += 1;
                    }
                    if reference_blend != candidate_blend {
                        blend_diff_pixels += 1;
                        tile.blend_diff_pixels += 1;
                    }
                }
            }
            tile.finalize();
            if tile.affected_pixels > 0 {
                tiles_with_differences += 1;
                insert_worst(&mut worst_tiles, tile, max_worst);
            }
        }
    }
    depth.mean_abs_error = if depth.overlap_pixels > 0 {
        depth.sum_abs_error / depth.overlap_pixels as f64
    } else {
        0.0
    };
    color.mean_channel_diff = if color.overlap_pixels > 0 {
        color.sum_channel_diff as f64 / (color.overlap_pixels as f64 * 3.0)
    } else {
        0.0
    };
    let blend_dependent = reference.has_blend
        || candidate.has_blend
        || reference_blend_pixels > 0
        || candidate_blend_pixels > 0
        || blend_diff_pixels > 0;
    let alpha = AlphaComparison {
        visible: alpha_visible,
        blend: BlendDiagnostics {
            reference_has_blend: reference.has_blend,
            candidate_has_blend: candidate.has_blend,
            reference_blend_pixels,
            candidate_blend_pixels,
            blend_diff_pixels,
            diagnostic_only: true,
            blend_dependent,
            visibility_verified: !blend_dependent,
        },
    };
    Ok(ViewComparison {
        coordinate_origin: "top_left",
        viewport,
        tile_size: options.tile_size,
        tile_columns: columns,
        tile_rows: rows,
        tile_count,
        pass_bytes_per_scene: pixels * PASS_BYTES_PER_PIXEL,
        tiles_with_differences,
        coverage,
        depth,
        base_color: color,
        alpha,
        worst_tiles,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    fn empty_passes(width: u32, height: u32) -> ComparePasses {
        let pixels = (width as usize) * (height as usize);
        ComparePasses {
            viewport: (width, height),
            coverage: vec![0; pixels],
            depth: vec![DEPTH_EMPTY; pixels],
            base_color: vec![0; pixels * 4],
            alpha_visible: vec![0; pixels],
            alpha_blend_coverage: vec![0; pixels],
            has_blend: false,
        }
    }

    fn set_pixel(passes: &mut ComparePasses, x: u32, y: u32, depth: f32, rgb: [u8; 3]) {
        let i = (y * passes.viewport.0 + x) as usize;
        passes.coverage[i] = 255;
        passes.depth[i] = depth;
        passes.alpha_visible[i] = 255;
        let base = i * 4;
        passes.base_color[base] = rgb[0];
        passes.base_color[base + 1] = rgb[1];
        passes.base_color[base + 2] = rgb[2];
        passes.base_color[base + 3] = 255;
    }

    fn clear_pixel(passes: &mut ComparePasses, x: u32, y: u32) {
        let i = (y * passes.viewport.0 + x) as usize;
        passes.coverage[i] = 0;
        passes.depth[i] = DEPTH_EMPTY;
        passes.alpha_visible[i] = 0;
        let base = i * 4;
        passes.base_color[base..base + 4].fill(0);
    }

    fn set_color(passes: &mut ComparePasses, x: u32, y: u32, rgb: [u8; 3]) {
        let i = (y * passes.viewport.0 + x) as usize;
        let base = i * 4;
        passes.base_color[base] = rgb[0];
        passes.base_color[base + 1] = rgb[1];
        passes.base_color[base + 2] = rgb[2];
    }

    fn fill_rect(
        passes: &mut ComparePasses,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        depth: f32,
        rgb: [u8; 3],
    ) {
        for py in y..y + height {
            for px in x..x + width {
                set_pixel(passes, px, py, depth, rgb);
            }
        }
    }

    fn options(tile_size: u32) -> CompareOptions {
        CompareOptions {
            tile_size,
            ..CompareOptions::default()
        }
    }

    fn has_reason(tile: &TileReport, reason: TileReason) -> bool {
        tile.reasons.contains(&reason)
    }

    fn assert_incomplete_reason(
        result: Result<ViewComparison, CompareError>,
        expected: IncompleteReason,
    ) {
        let err = result.unwrap_err();
        assert_eq!(err.status(), CompareStatus::Incomplete);
        match err {
            CompareError::Incomplete { reason, .. } => assert_eq!(reason, expected),
            other => panic!("expected incomplete {expected:?}, got {other:?}"),
        }
    }

    #[test]
    fn identical_copies_have_zero_signal() {
        let mut reference = empty_passes(8, 8);
        fill_rect(&mut reference, 1, 1, 6, 6, 0.5, [10, 20, 30]);
        let candidate = reference.clone();
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coordinate_origin, "top_left");
        assert_eq!(result.viewport, (8, 8));
        assert_eq!(result.tile_columns, 2);
        assert_eq!(result.tile_rows, 2);
        assert_eq!(result.tile_count, 4);
        assert_eq!(result.coverage.iou, Some(1.0));
        assert_eq!(result.coverage.missing_pixels, 0);
        assert_eq!(result.coverage.extra_pixels, 0);
        assert_eq!(result.alpha.visible.iou, Some(1.0));
        assert_eq!(result.depth.overlap_pixels, 36);
        assert_eq!(result.depth.mismatch_pixels, 0);
        assert_eq!(result.depth.max_abs_error, 0.0);
        assert_eq!(result.base_color.overlap_pixels, 36);
        assert_eq!(result.base_color.changed_pixels, 0);
        assert_eq!(result.base_color.max_channel_diff, 0);
        assert!(!result.alpha.blend.blend_dependent);
        assert!(result.alpha.blend.visibility_verified);
        assert!(result.alpha.blend.diagnostic_only);
        assert_eq!(result.tiles_with_differences, 0);
        assert!(result.worst_tiles.is_empty());
        assert_eq!(result.pass_bytes_per_scene, 64 * PASS_BYTES_PER_PIXEL);
    }

    #[test]
    fn lost_isolated_interior_pixel_is_internal_hole() {
        let mut reference = empty_passes(9, 9);
        fill_rect(&mut reference, 1, 1, 7, 7, 0.5, [40, 50, 60]);
        let mut candidate = reference.clone();
        clear_pixel(&mut candidate, 4, 4);
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.reference_pixels, 49);
        assert_eq!(result.coverage.candidate_pixels, 48);
        assert_eq!(result.coverage.intersection_pixels, 48);
        assert_eq!(result.coverage.union_pixels, 49);
        assert!((result.coverage.iou.unwrap() - 48.0 / 49.0).abs() < 1e-12);
        assert_eq!(result.coverage.missing_pixels, 1);
        assert_eq!(result.coverage.extra_pixels, 0);
        assert_eq!(result.coverage.exterior_missing_pixels, 0);
        assert_eq!(result.coverage.interior_hole_pixels, 1);
        assert_eq!(result.coverage.exterior_loss_components, 0);
        assert_eq!(result.coverage.interior_hole_components, 1);
        assert_eq!(result.alpha.visible.interior_hole_pixels, 1);
        assert_eq!(result.worst_tiles.len(), 1);
        let tile = &result.worst_tiles[0];
        assert_eq!(
            tile.rect,
            PixelRect {
                x: 4,
                y: 4,
                width: 4,
                height: 4
            }
        );
        assert_eq!(tile.geometry_missing_interior_pixels, 1);
        assert_eq!(tile.geometry_missing_exterior_pixels, 0);
        // Geometry and actual alpha_visible both lose the same pixel.
        assert_eq!(tile.affected_pixels, 2);
        assert!(has_reason(tile, TileReason::MissingGeometry));
        assert!(has_reason(tile, TileReason::InteriorHole));
        assert!(has_reason(tile, TileReason::AlphaVisibleDifference));
        assert!(!has_reason(tile, TileReason::ExteriorShape));
    }

    #[test]
    fn lost_exterior_column_is_exterior_shape_loss() {
        let mut reference = empty_passes(7, 7);
        fill_rect(&mut reference, 1, 1, 5, 5, 0.5, [40, 50, 60]);
        let mut candidate = reference.clone();
        for y in 1..6 {
            clear_pixel(&mut candidate, 5, y);
        }
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.reference_pixels, 25);
        assert_eq!(result.coverage.candidate_pixels, 20);
        assert_eq!(result.coverage.missing_pixels, 5);
        assert_eq!(result.coverage.exterior_missing_pixels, 5);
        assert_eq!(result.coverage.interior_hole_pixels, 0);
        assert_eq!(result.coverage.exterior_loss_components, 1);
        assert_eq!(result.coverage.interior_hole_components, 0);
        assert_eq!(result.alpha.visible.exterior_missing_pixels, 5);
        let tile = &result.worst_tiles[0];
        assert_eq!(tile.rect.y, 0);
        assert_eq!(tile.rect.height, 4);
        assert!(has_reason(tile, TileReason::MissingGeometry));
        assert!(has_reason(tile, TileReason::ExteriorShape));
        assert!(!has_reason(tile, TileReason::InteriorHole));
    }

    #[test]
    fn localized_color_error_selects_worst_tile() {
        let mut reference = empty_passes(16, 16);
        fill_rect(&mut reference, 0, 0, 16, 16, 0.5, [10, 20, 30]);
        let mut candidate = reference.clone();
        set_color(&mut candidate, 13, 5, [12, 20, 30]);
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.missing_pixels, 0);
        assert_eq!(result.coverage.extra_pixels, 0);
        assert_eq!(result.base_color.overlap_pixels, 256);
        assert_eq!(result.base_color.changed_pixels, 1);
        assert_eq!(result.base_color.max_channel_diff, 2);
        assert_eq!(result.base_color.sum_channel_diff, 2);
        assert_eq!(result.depth.mismatch_pixels, 0);
        assert_eq!(result.tiles_with_differences, 1);
        assert_eq!(result.worst_tiles.len(), 1);
        let tile = &result.worst_tiles[0];
        assert_eq!(
            tile.rect,
            PixelRect {
                x: 12,
                y: 4,
                width: 4,
                height: 4
            }
        );
        assert_eq!(tile.column, 3);
        assert_eq!(tile.row, 1);
        assert_eq!(tile.color_changed_pixels, 1);
        assert_eq!(tile.color_max_channel_diff, 2);
        assert_eq!(tile.color_overlap_pixels, 16);
        assert_eq!(tile.affected_pixels, 1);
        assert_eq!(tile.reasons, vec![TileReason::BaseColorDifference]);
    }

    #[test]
    fn localized_depth_error_selects_worst_tile() {
        let mut reference = empty_passes(16, 16);
        fill_rect(&mut reference, 0, 0, 16, 16, 0.5, [10, 20, 30]);
        let mut candidate = reference.clone();
        let i = (10 * 16 + 6) as usize;
        candidate.depth[i] = 0.7;
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.depth.overlap_pixels, 256);
        assert_eq!(result.depth.mismatch_pixels, 1);
        assert!((result.depth.max_abs_error - 0.2).abs() < 0.001);
        assert_eq!(result.base_color.changed_pixels, 0);
        assert_eq!(result.tiles_with_differences, 1);
        assert_eq!(result.worst_tiles.len(), 1);
        let tile = &result.worst_tiles[0];
        assert_eq!(
            tile.rect,
            PixelRect {
                x: 4,
                y: 8,
                width: 4,
                height: 4
            }
        );
        assert_eq!(tile.column, 1);
        assert_eq!(tile.row, 2);
        assert_eq!(tile.depth_mismatch_pixels, 1);
        assert!((tile.depth_max_abs_error - 0.2).abs() < 0.001);
        assert_eq!(tile.depth_overlap_pixels, 16);
        assert_eq!(tile.affected_pixels, 1);
        assert_eq!(tile.reasons, vec![TileReason::DepthDifference]);
    }

    #[test]
    fn no_overlap_reports_zero_iou_without_panicking() {
        let mut reference = empty_passes(8, 8);
        fill_rect(&mut reference, 0, 0, 4, 8, 0.5, [10, 20, 30]);
        let mut candidate = empty_passes(8, 8);
        fill_rect(&mut candidate, 4, 0, 4, 8, 0.5, [10, 20, 30]);
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.iou, Some(0.0));
        assert_eq!(result.coverage.reference_pixels, 32);
        assert_eq!(result.coverage.candidate_pixels, 32);
        assert_eq!(result.coverage.intersection_pixels, 0);
        assert_eq!(result.coverage.union_pixels, 64);
        assert_eq!(result.coverage.missing_pixels, 32);
        assert_eq!(result.coverage.extra_pixels, 32);
        assert_eq!(result.coverage.exterior_missing_pixels, 32);
        assert_eq!(result.coverage.exterior_extra_pixels, 32);
        assert_eq!(result.alpha.visible.iou, Some(0.0));
        assert_eq!(result.depth.overlap_pixels, 0);
        assert_eq!(result.depth.mismatch_pixels, 0);
        assert_eq!(result.base_color.overlap_pixels, 0);
        assert_eq!(result.base_color.changed_pixels, 0);
        assert_eq!(result.tiles_with_differences, 4);
        assert_eq!(result.worst_tiles.len(), 4);
    }

    #[test]
    fn alpha_visible_difference_is_separate_from_geometry_coverage() {
        let mut reference = empty_passes(6, 6);
        fill_rect(&mut reference, 1, 1, 4, 4, 0.5, [10, 20, 30]);
        let mut candidate = reference.clone();
        let i = (2 * 6 + 2) as usize;
        reference.alpha_visible[i] = 0;
        reference.alpha_blend_coverage[i] = 0;
        candidate.alpha_visible[i] = 255;
        let result = compare_view(
            &reference,
            &candidate,
            &options(3),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.iou, Some(1.0));
        assert_eq!(result.alpha.visible.reference_pixels, 15);
        assert_eq!(result.alpha.visible.candidate_pixels, 16);
        assert_eq!(result.alpha.visible.extra_pixels, 1);
        assert_eq!(result.alpha.visible.missing_pixels, 0);
        assert!(!result.alpha.blend.blend_dependent);
        assert!(result.alpha.blend.visibility_verified);
        assert_eq!(result.tiles_with_differences, 1);
        assert!(has_reason(
            &result.worst_tiles[0],
            TileReason::AlphaVisibleDifference
        ));
    }

    #[test]
    fn malformed_alpha_subsets_and_uncovered_base_color_are_rejected() {
        let mut reference = empty_passes(4, 4);
        fill_rect(&mut reference, 0, 0, 2, 2, 0.5, [10, 20, 30]);
        let mut valid_blend = reference.clone();
        valid_blend.alpha_blend_coverage[0] = 255;
        valid_blend.has_blend = true;
        assert!(compare_view(
            &reference,
            &valid_blend,
            &options(2),
            &CompareLimits::default()
        )
        .is_ok());

        let uncovered = 3 * 4 + 3;
        for mutate_reference in [false, true] {
            let mut bad = reference.clone();
            bad.alpha_visible[uncovered] = 255;
            let (r, c) = if mutate_reference {
                (&bad, &reference)
            } else {
                (&reference, &bad)
            };
            assert_incomplete_reason(
                compare_view(r, c, &options(2), &CompareLimits::default()),
                IncompleteReason::InvalidMask,
            );

            let mut bad = reference.clone();
            bad.alpha_blend_coverage[uncovered] = 255;
            let (r, c) = if mutate_reference {
                (&bad, &reference)
            } else {
                (&reference, &bad)
            };
            assert_incomplete_reason(
                compare_view(r, c, &options(2), &CompareLimits::default()),
                IncompleteReason::InvalidMask,
            );

            for channel in 0..4 {
                let mut bad = reference.clone();
                let value = if channel == 3 { 1 } else { 7 };
                bad.base_color[uncovered * 4 + channel] = value;
                let (r, c) = if mutate_reference {
                    (&bad, &reference)
                } else {
                    (&reference, &bad)
                };
                assert_incomplete_reason(
                    compare_view(r, c, &options(2), &CompareLimits::default()),
                    IncompleteReason::InvalidBaseColor,
                );
            }
        }
    }

    #[test]
    fn empty_and_incomplete_renders_are_never_success() {
        let empty = empty_passes(4, 4);
        let err = compare_view(
            &empty,
            &empty,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::EmptyGeometry,
                detail: Some("both coverage masks are empty".to_owned())
            }
        );
        assert_eq!(err.status(), CompareStatus::Incomplete);
        assert!(!err.status().is_complete());

        let missing = compare_rendered_pair(
            None,
            Some(&empty),
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            missing,
            CompareError::Incomplete {
                reason: IncompleteReason::MissingRender,
                ..
            }
        ));
        let missing = compare_rendered_pair(
            Some(&empty),
            None,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert_eq!(missing.status(), CompareStatus::Incomplete);

        let mut reference = empty_passes(4, 4);
        fill_rect(&mut reference, 0, 0, 4, 4, 0.5, [1, 2, 3]);
        let mut candidate = reference.clone();
        candidate.viewport = (4, 3);
        let err = compare_view(
            &reference,
            &candidate,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::ViewportMismatch,
                ..
            }
        ));

        let mut bad = reference.clone();
        bad.depth.pop();
        let err = compare_view(
            &reference,
            &bad,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::BufferLengthMismatch,
                ..
            }
        ));

        let mut bad = reference.clone();
        bad.coverage[0] = 7;
        let err = compare_view(
            &reference,
            &bad,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::InvalidMask,
                ..
            }
        ));

        let mut bad = reference.clone();
        bad.depth[0] = DEPTH_EMPTY;
        let err = compare_view(
            &reference,
            &bad,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::InvalidDepth,
                ..
            }
        ));

        let mut bad = reference.clone();
        bad.depth[0] = f32::NAN;
        let err = compare_view(
            &reference,
            &bad,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::InvalidDepth,
                ..
            }
        ));

        let mut bad = reference.clone();
        bad.base_color[3] = 0;
        let err = compare_view(
            &reference,
            &bad,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            CompareError::Incomplete {
                reason: IncompleteReason::InvalidBaseColor,
                ..
            }
        ));

        let zero = empty_passes(0, 0);
        let err = compare_view(
            &zero,
            &zero,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CompareError::InvalidInput(_)));

        let huge_viewport = ComparePasses {
            viewport: (2049, 1),
            ..empty_passes(1, 1)
        };
        let err = compare_view(
            &huge_viewport,
            &huge_viewport,
            &CompareOptions::default(),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CompareError::LimitExceeded(_)));

        let err = compare_view(
            &reference,
            &reference,
            &options(0),
            &CompareLimits::default(),
        )
        .unwrap_err();
        assert!(matches!(err, CompareError::InvalidInput(_)));
    }

    #[test]
    fn blend_is_diagnostic_and_never_verified_visibility() {
        let mut reference = empty_passes(6, 6);
        fill_rect(&mut reference, 1, 1, 4, 4, 0.5, [10, 20, 30]);
        let mut candidate = reference.clone();
        candidate.has_blend = true;
        let i = (2 * 6 + 2) as usize;
        candidate.alpha_blend_coverage[i] = 255;
        let result = compare_view(
            &reference,
            &candidate,
            &options(3),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.coverage.iou, Some(1.0));
        assert_eq!(result.alpha.visible.iou, Some(1.0));
        let blend = &result.alpha.blend;
        assert!(!blend.reference_has_blend);
        assert!(blend.candidate_has_blend);
        assert_eq!(blend.reference_blend_pixels, 0);
        assert_eq!(blend.candidate_blend_pixels, 1);
        assert_eq!(blend.blend_diff_pixels, 1);
        assert!(blend.diagnostic_only);
        assert!(blend.blend_dependent);
        assert!(!blend.visibility_verified);
        assert_eq!(result.worst_tiles.len(), 1);
        assert!(has_reason(
            &result.worst_tiles[0],
            TileReason::BlendDiagnostic
        ));

        let mut flagged_only = reference.clone();
        flagged_only.has_blend = true;
        let result = compare_view(
            &reference,
            &flagged_only,
            &options(3),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.alpha.blend.blend_diff_pixels, 0);
        assert!(result.alpha.blend.blend_dependent);
        assert!(!result.alpha.blend.visibility_verified);
        assert!(result.worst_tiles.is_empty());
    }

    #[test]
    fn cancellation_is_never_success() {
        let mut reference = empty_passes(4, 4);
        fill_rect(&mut reference, 0, 0, 4, 4, 0.5, [1, 2, 3]);
        let candidate = reference.clone();
        let cancelled = crate::model::with_cancel(Arc::new(AtomicBool::new(true)), || {
            compare_view(
                &reference,
                &candidate,
                &CompareOptions::default(),
                &CompareLimits::default(),
            )
        });
        let err = cancelled.unwrap_err();
        assert_eq!(err, CompareError::Cancelled);
        assert_eq!(err.status(), CompareStatus::Cancelled);
        assert!(!err.status().is_complete());

        let token = Arc::new(AtomicBool::new(false));
        token.store(true, Ordering::Relaxed);
        let err = crate::model::with_cancel(token, || {
            compare_rendered_pair(
                Some(&reference),
                Some(&candidate),
                &CompareOptions::default(),
                &CompareLimits::default(),
            )
        })
        .unwrap_err();
        assert!(matches!(err, CompareError::Cancelled));
    }

    #[test]
    fn edge_tiles_are_bounded_and_normalized_by_actual_pixels() {
        let mut reference = empty_passes(10, 7);
        fill_rect(&mut reference, 0, 0, 10, 7, 0.5, [10, 10, 10]);
        let mut candidate = reference.clone();
        set_color(&mut candidate, 9, 6, [20, 20, 20]);
        let result = compare_view(
            &reference,
            &candidate,
            &options(4),
            &CompareLimits::default(),
        )
        .unwrap();
        assert_eq!(result.tile_columns, 3);
        assert_eq!(result.tile_rows, 2);
        assert_eq!(result.tile_count, 6);
        assert_eq!(result.tiles_with_differences, 1);
        assert_eq!(result.worst_tiles.len(), 1);
        let tile = &result.worst_tiles[0];
        assert_eq!(
            tile.rect,
            PixelRect {
                x: 8,
                y: 4,
                width: 2,
                height: 3
            }
        );
        assert_eq!(tile.column, 2);
        assert_eq!(tile.row, 1);
        assert_eq!(tile.color_overlap_pixels, 6);
        assert_eq!(tile.color_changed_pixels, 1);
        assert_eq!(tile.color_sum_channel_diff, 30);
        assert!((tile.color_mean_channel_diff - 30.0 / 18.0).abs() < 1e-12);
        assert_eq!(tile.affected_pixels, 1);
        assert_eq!(tile.reasons, vec![TileReason::BaseColorDifference]);
        assert_eq!(
            result
                .worst_tiles
                .iter()
                .map(|t| t.rect.width * t.rect.height)
                .sum::<u32>(),
            6
        );

        let tight = CompareLimits {
            max_tiles: 5,
            ..CompareLimits::default()
        };
        let err = compare_view(&reference, &candidate, &options(4), &tight).unwrap_err();
        assert!(matches!(err, CompareError::LimitExceeded(_)));
    }
}
