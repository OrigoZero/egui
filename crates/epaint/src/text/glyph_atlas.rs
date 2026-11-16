use core::sync::atomic::{AtomicU64, Ordering};

use emath::{NumExt as _, Vec2, vec2};
use nohash_hasher::IntMap;
use skrifa::GlyphId;

use ecolor::Color32;

use crate::{
    ColorImage, FontColorTransferFunction, ImageDelta, TextOptions, TextureAtlas,
    text::{
        FontFamily, FontPriority, GlyphBitmap, GlyphRasterizer, GlyphRasterizerRequest,
        RasterizedGlyph,
        face_store::FontFaceKey,
        font_face::{FontFace, ShapedGlyph},
        styled_metrics::StyledMetrics,
    },
};

/// Where a glyph ended up in the font atlas, in UV coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct UvRect {
    /// X/Y offset for nice rendering (unit: points).
    pub offset: Vec2,

    /// Screen size (in points) of this glyph.
    /// Note that the height is different from the font height.
    pub size: Vec2,

    /// Top left corner UV in texture.
    pub min: [u16; 2],

    /// Bottom right corner (exclusive).
    pub max: [u16; 2],
}

impl UvRect {
    pub fn is_nothing(&self) -> bool {
        self.min == self.max
    }
}

/// Where a glyph is in the font atlas.
///
/// The default value is the invisible, zero-size glyph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlyphAllocation {
    /// UV rectangle for drawing.
    pub uv_rect: UvRect,

    /// A color glyph (e.g. emoji), stored with its own colors in the atlas.
    /// Do not tint it with the text color.
    pub is_color: bool,
}

/// An outline glyph in the atlas, positioned for one [`ShapedGlyph`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OutlineGlyph {
    pub allocation: GlyphAllocation,

    /// Left edge of the glyph's pixel grid, in physical pixels.
    ///
    /// This is [`ShapedGlyph::h_pos`] rounded to the pixel (or sub-pixel bin)
    /// the bitmap was rendered for. Draw the bitmap here, not at the
    /// un-rounded `h_pos`, or it will be blurry.
    pub x_px: i32,
}

/// A glyph from a [`GlyphRasterizer`], allocated in the atlas.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RasterGlyphAllocation {
    pub allocation: GlyphAllocation,
    pub advance_px: f32,
}

// ----------------------------------------------------------------------------

// Subpixel binning, taken from cosmic-text:
// https://github.com/pop-os/cosmic-text/blob/974ddaed96b334f560b606ebe5d2ca2d2f9f23ef/src/glyph_cache.rs

/// Bin for subpixel positioning of glyphs.
///
/// For accurate glyph positioning, we want to render each glyph at a subpixel coordinate. However, we also want to
/// cache each glyph's bitmap. As a compromise, we bin each subpixel offset into one of four fractional values. This
/// means one glyph can have up to four subpixel-positioned bitmaps in the cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) enum SubpixelBin {
    #[default]
    Zero,
    One,
    Two,
    Three,
}

impl SubpixelBin {
    /// Bin the given position and return the new integral coordinate.
    fn new(pos: f32) -> (i32, Self) {
        let trunc = pos as i32;
        let fract = pos - trunc as f32;

        if pos.is_sign_negative() {
            if fract > -0.125 {
                (trunc, Self::Zero)
            } else if fract > -0.375 {
                (trunc - 1, Self::Three)
            } else if fract > -0.625 {
                (trunc - 1, Self::Two)
            } else if fract > -0.875 {
                (trunc - 1, Self::One)
            } else {
                (trunc - 1, Self::Zero)
            }
        } else {
            if fract < 0.125 {
                (trunc, Self::Zero)
            } else if fract < 0.375 {
                (trunc, Self::One)
            } else if fract < 0.625 {
                (trunc, Self::Two)
            } else if fract < 0.875 {
                (trunc, Self::Three)
            } else {
                (trunc + 1, Self::Zero)
            }
        }
    }

    pub fn as_float(&self) -> f32 {
        match self {
            Self::Zero => 0.0,
            Self::One => 0.25,
            Self::Two => 0.5,
            Self::Three => 0.75,
        }
    }
}

// ----------------------------------------------------------------------------

/// Hash of everything that decides what an outline glyph looks like in the atlas.
#[derive(Hash, PartialEq, Eq)]
struct OutlineGlyphKey(u64);

impl nohash_hasher::IsEnabled for OutlineGlyphKey {}

impl OutlineGlyphKey {
    #[inline]
    fn new(
        face_key: FontFaceKey,
        glyph_id: GlyphId,
        metrics: &StyledMetrics,
        bin: SubpixelBin,
    ) -> Self {
        let StyledMetrics {
            pixels_per_point,
            px_scale_factor,
            location_hash,
            ..
        } = *metrics;
        debug_assert!(
            0.0 < pixels_per_point && pixels_per_point.is_finite(),
            "Bad pixels_per_point {pixels_per_point}"
        );
        debug_assert!(
            0.0 < px_scale_factor && px_scale_factor.is_finite(),
            "Bad px_scale_factor: {px_scale_factor}"
        );
        Self(crate::util::hash((
            face_key,
            glyph_id,
            pixels_per_point.to_bits(),
            px_scale_factor.to_bits(),
            bin,
            location_hash,
        )))
    }
}

/// Hash of `(priority, cluster, family, pixels_per_point, font_size)`,
/// so that cache lookups do not allocate.
#[derive(Hash, PartialEq, Eq)]
struct RasterGlyphKey(u64);

impl nohash_hasher::IsEnabled for RasterGlyphKey {}

impl RasterGlyphKey {
    fn new(
        priority: FontPriority,
        cluster: &str,
        family: &FontFamily,
        pixels_per_point: f32,
        font_size: f32,
    ) -> Self {
        Self(crate::util::hash((
            priority,
            cluster,
            family,
            pixels_per_point.to_bits(),
            font_size.to_bits(),
        )))
    }
}

// ----------------------------------------------------------------------------

/// The font atlas, plus every cache that points into it.
///
/// Cleared as a unit when the atlas is getting full.
/// Knows nothing about families or fallback chains.
pub(crate) struct GlyphAtlas {
    atlas: TextureAtlas,

    /// A value no other [`GlyphAtlas`] of this process has had. See [`Self::generation`].
    generation: u64,

    /// Glyphs rendered from font outlines.
    outline_glyphs: IntMap<OutlineGlyphKey, GlyphAllocation>,

    /// Glyphs from the [`GlyphRasterizer`]s.
    ///
    /// `None` means no rasterizer of that priority could handle the cluster.
    raster_glyphs: IntMap<RasterGlyphKey, Option<RasterGlyphAllocation>>,
}

impl GlyphAtlas {
    pub fn new(options: TextOptions) -> Self {
        let texture_width = options.max_texture_side.at_most(16 * 1024);
        let initial_height = 32; // Keep initial font atlas small, so it is fast to upload to GPU. This will expand as needed anyways.
        static GENERATION: AtomicU64 = AtomicU64::new(1);
        Self {
            atlas: TextureAtlas::new([texture_width, initial_height], options),
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            outline_glyphs: Default::default(),
            raster_glyphs: Default::default(),
        }
    }

    #[inline]
    pub fn options(&self) -> &TextOptions {
        self.atlas.options()
    }

    #[inline]
    pub fn atlas(&self) -> &TextureAtlas {
        &self.atlas
    }

    /// Which atlas this is: a value no other atlas of this process has had.
    ///
    /// The atlas is made again when the fonts or the text options change and when it fills
    /// up ([`Self::clear`]), and glyphs placed in an earlier atlas are not in the new one.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn take_delta(&mut self) -> Option<ImageDelta> {
        self.atlas.take_delta()
    }

    /// How full is the atlas?
    #[inline]
    pub fn fill_ratio(&self) -> f32 {
        self.atlas.fill_ratio()
    }

    /// Forget every glyph and start over with an empty atlas.
    ///
    /// Anything holding a [`UvRect`] into the old atlas (e.g. a cached galley) is now stale.
    pub fn clear(&mut self) {
        *self = Self::new(*self.atlas.options());
    }

    /// Forget what the [`GlyphRasterizer`]s produced, e.g. because they were replaced.
    pub fn clear_raster_glyphs(&mut self) {
        self.raster_glyphs.clear();
    }

    /// Get or render the glyph of `face` for `shaped`.
    ///
    /// [`GlyphId::NOTDEF`] renders the face's `.notdef` glyph ("tofu"),
    /// which is what we show for characters no font has.
    ///
    /// The bitmap is rendered at the sub-pixel bin of [`ShapedGlyph::h_pos`]
    /// (if the face has sub-pixel binning on, and the glyph is not CJK),
    /// so the same glyph can occupy up to four slots in the atlas.
    ///
    /// Never fails: see [`Self::allocate_bitmap`] for what happens when the atlas is full.
    pub fn allocate_outline(
        &mut self,
        face_key: FontFaceKey,
        face: &mut FontFace,
        metrics: &StyledMetrics,
        shaped: &ShapedGlyph,
    ) -> OutlineGlyph {
        let ShapedGlyph {
            glyph_id,
            h_pos,
            is_cjk,
        } = *shaped;

        let subpixel_binning =
            face.subpixel_binning() && !is_cjk && !face.is_color_glyph(metrics, glyph_id);
        let (x_px, bin) = if subpixel_binning {
            SubpixelBin::new(h_pos)
        } else {
            // CJK scripts contain a lot of characters and could hog the glyph atlas
            // if we stored 4 subpixel offsets per glyph.
            // Color glyphs (emoji) are big, and gain nothing from subpixel positioning.
            (h_pos.round() as i32, SubpixelBin::Zero)
        };

        let key = OutlineGlyphKey::new(face_key, glyph_id, metrics, bin);

        let Self {
            atlas,
            outline_glyphs,
            ..
        } = self;
        let allocation = *outline_glyphs.entry(key).or_insert_with(|| {
            face.rasterize_glyph(metrics, glyph_id, bin, atlas.max_glyph_extent())
                .and_then(|(bitmap, texels_per_px)| {
                    let transfer = Self::transfer_function(atlas, bitmap.is_color);
                    let mut uv_rect = Self::allocate_bitmap(
                        atlas,
                        &bitmap,
                        texels_per_px,
                        metrics.pixels_per_point,
                        transfer,
                    )?;
                    uv_rect.offset.y += metrics.y_offset_in_points;
                    Some(GlyphAllocation {
                        uv_rect,
                        is_color: bitmap.is_color,
                    })
                })
                .unwrap_or_default()
        });

        OutlineGlyph { allocation, x_px }
    }

    /// Get or rasterize `cluster` using the [`GlyphRasterizer`]s of the given `priority`.
    ///
    /// The rasterizers are asked in order, and the first to return `Some` wins.
    ///
    /// Failures are cached too, so the (potentially slow) rasterizers
    /// are asked at most once per cluster and size.
    ///
    /// See [`Self::allocate_bitmap`] for what happens when the atlas is full.
    pub fn allocate_raster<'r>(
        &mut self,
        rasterizers: impl IntoIterator<Item = &'r GlyphRasterizer>,
        priority: FontPriority,
        cluster: &str,
        family: &FontFamily,
        pixels_per_point: f32,
        font_size: f32,
    ) -> Option<RasterGlyphAllocation> {
        let key = RasterGlyphKey::new(priority, cluster, family, pixels_per_point, font_size);
        if let Some(allocation) = self.raster_glyphs.get(&key) {
            return *allocation;
        }
        let request = GlyphRasterizerRequest {
            cluster,
            family,
            font_size_px: font_size * pixels_per_point,
            subpixel_offset_px: 0.0,
        };
        let allocation = rasterizers
            .into_iter()
            .filter(|rasterizer| rasterizer.priority == priority)
            .find_map(|rasterizer| (rasterizer.rasterize)(&request))
            .and_then(|RasterizedGlyph { bitmap, advance_px }| {
                let is_color = bitmap.is_color;
                let transfer = Self::transfer_function(&self.atlas, is_color);
                let uv_rect = Self::allocate_bitmap(
                    &mut self.atlas,
                    &bitmap,
                    1.0,
                    pixels_per_point,
                    transfer,
                )?;
                Some(RasterGlyphAllocation {
                    allocation: GlyphAllocation { uv_rect, is_color },
                    advance_px,
                })
            });
        self.raster_glyphs.insert(key, allocation);
        allocation
    }

    /// The transfer function assumes white coverage glyphs and discards color,
    /// so color glyphs (e.g. emoji) must skip it.
    fn transfer_function(atlas: &TextureAtlas, is_color: bool) -> FontColorTransferFunction {
        if is_color {
            FontColorTransferFunction::Off
        } else {
            atlas.options().color_transfer_function
        }
    }

    /// Copy a bitmap into the atlas.
    ///
    /// `texels_per_px` is how many texels of the bitmap's image cover a physical pixel of the
    /// glyph's box. An image larger than [`TextureAtlas::max_glyph_extent`] on its longer side is
    /// scaled down evenly to that extent first. Either way the glyph keeps its box in points and
    /// draws magnified from the texels it holds.
    ///
    /// Returns `None` for empty bitmaps.
    ///
    /// Never fails for lack of space: the [`TextureAtlas`] grows in height as needed,
    /// and once it hits its maximum it logs a warning and starts overwriting old glyphs
    /// (see [`TextureAtlas::allocate`]). We avoid getting there because `Fonts::begin_pass`
    /// calls [`Self::clear`] as soon as [`Self::fill_ratio`] passes 80%.
    fn allocate_bitmap(
        atlas: &mut TextureAtlas,
        bitmap: &GlyphBitmap,
        texels_per_px: f32,
        pixels_per_point: f32,
        transfer: FontColorTransferFunction,
    ) -> Option<UvRect> {
        let [source_width, source_height] = bitmap.image.resolution();
        if source_width == 0 || source_height == 0 {
            return None;
        }
        let box_px = vec2(source_width as f32, source_height as f32) / texels_per_px;
        let max_extent = atlas.max_glyph_extent();
        let fitted;
        let image = if source_width.max(source_height) > max_extent {
            fitted = scale_down_to_extent(&bitmap.image, max_extent);
            &fitted
        } else {
            &bitmap.image
        };
        let [width, height] = image.resolution();
        let (glyph_pos, atlas_image) = atlas.allocate((width, height));
        for y in 0..height {
            for x in 0..width {
                atlas_image[(glyph_pos.0 + x, glyph_pos.1 + y)] =
                    transfer.to_atlas_color(image[(x, y)]);
            }
        }
        Some(UvRect {
            offset: bitmap.offset_px / pixels_per_point,
            size: box_px / pixels_per_point,
            min: [glyph_pos.0 as u16, glyph_pos.1 as u16],
            max: [(glyph_pos.0 + width) as u16, (glyph_pos.1 + height) as u16],
        })
    }
}

/// `image` scaled down evenly so its longer side is `max_extent` texels, each texel the
/// average of the (premultiplied) texels it covers.
fn scale_down_to_extent(image: &ColorImage, max_extent: usize) -> ColorImage {
    let [source_width, source_height] = image.resolution();
    let scale = max_extent as f64 / source_width.max(source_height) as f64;
    let side = |source: usize| ((source as f64 * scale).ceil() as usize).clamp(1, max_extent);
    let (width, height) = (side(source_width), side(source_height));
    let span = |i: usize, size: usize, source: usize| {
        let start = i * source / size;
        let end = ((i + 1) * source).div_ceil(size).max(start + 1);
        start..end.min(source)
    };
    let mut pixels = Vec::with_capacity(width * height);
    for y in 0..height {
        let rows = span(y, height, source_height);
        for x in 0..width {
            let columns = span(x, width, source_width);
            let mut sum = [0_u32; 4];
            let mut count = 0_u32;
            for sy in rows.clone() {
                for sx in columns.clone() {
                    let texel = image[(sx, sy)].to_array();
                    for (total, channel) in sum.iter_mut().zip(texel) {
                        *total += u32::from(channel);
                    }
                    count += 1;
                }
            }
            let [r, g, b, a] = sum.map(|total| ((total + count / 2) / count) as u8);
            pixels.push(Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }
    ColorImage::new([width, height], pixels)
}
