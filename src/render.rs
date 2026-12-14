//! First-page rendering for image classifiers. This path does not run OCR.
#![forbid(unsafe_code)]

use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::{Pixmap, color::palette::css::WHITE};
use hayro::{RenderCache, RenderSettings, render};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

use crate::OutputError;

const LONG_EDGE: u16 = 1600;
const MAX_PIXELS: u32 = 2_000_000;
// Leave room for rounding both dimensions up to whole pixels.
const RESIZE_PIXELS: f64 = 1_995_000.0;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const JPEG_QUALITY: u8 = 92;

/// One encoded image of the first PDF page, including its rotation.
#[derive(Clone)]
pub struct RenderedPage {
    /// Encoded image data, ready to send or base64-encode.
    pub bytes: Vec<u8>,
    /// Either `image/png` or `image/jpeg`, depending on the encoded size.
    pub mime_type: &'static str,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
}

/// Render page one on white, preserving its aspect ratio. The long edge
/// is at most 1600 pixels and the image contains at most 2,000,000 pixels.
/// Prefer PNG and fall back to quality-92 JPEG above 4 MiB.
///
/// Returns an error if the PDF cannot be opened, there is no first page,
/// or neither encoding fits. Pass an owned byte vector to avoid a copy.
pub fn render_first_page(data: impl Into<Vec<u8>>) -> Result<RenderedPage, OutputError> {
    render_first_page_with_password(data, "")
}

/// Like [`render_first_page`], supplying a password when opening the PDF.
pub fn render_first_page_with_password(
    data: impl Into<Vec<u8>>,
    password: &str,
) -> Result<RenderedPage, OutputError> {
    let pdf = Pdf::new_with_password(data.into(), password)
        .map_err(|e| OutputError::Other(format!("Cannot open PDF for rendering: {e:?}")))?;
    let page = pdf
        .pages()
        .first()
        .ok_or_else(|| OutputError::Other("PDF has no pages".into()))?;
    let (width, height) = page.render_dimensions();
    let settings = render_settings(width, height)?;
    let pixmap = render(page, &RenderCache::new(), &Default::default(), &settings);
    encode(&pixmap, MAX_BYTES)
}

fn render_settings(width: f32, height: f32) -> Result<RenderSettings, OutputError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(OutputError::Other("Invalid PDF page dimensions".into()));
    }

    // Render directly at the final resolution. Test the rounded pixel count
    // because a fractional short edge needs one extra pixel to avoid clipping.
    let (w, h) = (f64::from(width), f64::from(height));
    let dimensions = |scale: f64| {
        let pixels = |length: f64| (length * scale).ceil().clamp(1.0, f64::from(LONG_EDGE)) as u16;
        (pixels(w), pixels(h))
    };
    let mut scale = f64::from(LONG_EDGE) / w.max(h);
    let (mut width, mut height) = dimensions(scale);
    if u32::from(width) * u32::from(height) > MAX_PIXELS {
        scale = (RESIZE_PIXELS / (w * h)).sqrt();
        (width, height) = dimensions(scale);
    }
    let scale = scale as f32;
    if !scale.is_finite() || u32::from(width) * u32::from(height) > MAX_PIXELS {
        return Err(OutputError::Other("Invalid PDF render size".into()));
    }

    Ok(RenderSettings {
        x_scale: scale,
        y_scale: scale,
        width: Some(width),
        height: Some(height),
        bg_color: WHITE,
    })
}

fn encode(pixmap: &Pixmap, max_bytes: usize) -> Result<RenderedPage, OutputError> {
    let width = u32::from(pixmap.width());
    let height = u32::from(pixmap.height());
    let mut bytes = Vec::new();
    // The white background makes the premultiplied RGBA pixels opaque.
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Default, FilterType::Adaptive)
        .write_image(
            pixmap.data_as_u8_slice(),
            width,
            height,
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| OutputError::Other(format!("Cannot encode PNG: {e}")))?;

    let mime_type = if bytes.len() <= max_bytes {
        "image/png"
    } else {
        // Reuse the PNG allocation and encode the original pixels directly.
        bytes.clear();
        let mut rgb = Vec::with_capacity(pixmap.data().len() * 3);
        for pixel in pixmap.data() {
            rgb.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
        }
        JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|e| OutputError::Other(format!("Cannot encode JPEG: {e}")))?;
        if bytes.len() > max_bytes {
            return Err(OutputError::Other(format!(
                "JPEG exceeds {max_bytes} bytes"
            )));
        }
        "image/jpeg"
    };
    Ok(RenderedPage {
        bytes,
        mime_type,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_only_when_the_rounded_page_exceeds_two_megapixels() {
        let exact = render_settings(1600.0, 1250.0).unwrap();
        assert_eq!((exact.width, exact.height), (Some(1600), Some(1250)));
        let smaller = render_settings(1250.1, 1600.0).unwrap();
        let (w, h) = (smaller.width.unwrap(), smaller.height.unwrap());
        assert!(h < 1600);
        assert!(u32::from(w) * u32::from(h) <= MAX_PIXELS);
        assert_eq!(smaller.x_scale, smaller.y_scale);
    }

    #[test]
    fn invalid_dimensions_are_rejected() {
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::from_bits(1)] {
            assert!(render_settings(bad, bad).is_err());
        }
    }

    #[test]
    fn png_at_the_byte_limit_is_kept_and_oversized_jpeg_is_rejected() {
        let mut pixels = Pixmap::new(8, 8);
        pixels.data_as_u8_slice_mut().fill(255);
        let size = encode(&pixels, MAX_BYTES).unwrap().bytes.len();
        assert_eq!(encode(&pixels, size).unwrap().mime_type, "image/png");
        assert!(matches!(encode(&pixels, 1), Err(e) if e.to_string().contains("JPEG exceeds")));
    }
}
