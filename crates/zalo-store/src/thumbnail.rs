//! Lightweight WebP thumbnail generator & image RGBA helpers.
//!
//! With feature `lossy-webp` enabled (Desktop/VPS), encodes crisp lossy WebP
//! thumbnails (~12–25 KB at 320px). Without `lossy-webp` (e.g. pure-Rust iOS
//! builds), transparently falls back to pure-Rust lossless WebP encoding.

use std::io::Cursor;

use anyhow::{anyhow, Result};
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageBuffer, ImageFormat, Rgba};

#[derive(Debug, Clone)]
pub struct GeneratedThumb {
    pub webp_bytes: Vec<u8>,
    pub orig_width: u32,
    pub orig_height: u32,
    pub thumb_width: u32,
    pub thumb_height: u32,
}

/// Decode any supported image (`JPEG`/`PNG`/`GIF`/`WebP`) and produce a compact
/// WebP thumbnail bounded by `max_dim` pixels on the longest edge.
pub fn generate_webp_thumbnail(
    raw_image: &[u8],
    max_dim: u32,
    quality: f32,
) -> Result<GeneratedThumb> {
    let img = image::load_from_memory(raw_image)
        .map_err(|e| anyhow!("Không giải mã được ảnh để tạo thumbnail: {e}"))?;
    let (orig_width, orig_height) = img.dimensions();
    let max_edge = max_dim.max(32);

    let resized = if orig_width > max_edge || orig_height > max_edge {
        img.resize(max_edge, max_edge, FilterType::Triangle)
    } else {
        img
    };
    let (thumb_width, thumb_height) = resized.dimensions();
    let webp_bytes = encode_webp_bytes(&resized, quality)?;

    Ok(GeneratedThumb {
        webp_bytes,
        orig_width,
        orig_height,
        thumb_width,
        thumb_height,
    })
}

/// Decode any supported image (`JPEG`/`PNG`/`GIF`/`WebP`) and re-encode at full resolution
/// as WebP (lossy when `lossy-webp` feature is enabled, lossless pure-Rust fallback otherwise).
pub fn convert_image_to_webp(raw_image: &[u8], quality: f32) -> Result<Vec<u8>> {
    let img = image::load_from_memory(raw_image)
        .map_err(|e| anyhow!("Không giải mã được ảnh để nén WebP: {e}"))?;
    encode_webp_bytes(&img, quality)
}

/// Decode encoded image bytes into `(width, height, rgba8_pixels)`.
pub fn decode_rgba(raw_image: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(raw_image)
        .map_err(|e| anyhow!("Không giải mã được ảnh: {e}"))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba.into_raw()))
}

/// Encode raw RGBA8 pixels (e.g. from Windows Clipboard `arboard`) into PNG bytes.
pub fn encode_png_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let buf: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| anyhow!("Kích thước buffer RGBA không khớp {width}x{height}"))?;
    let dyn_img = DynamicImage::ImageRgba8(buf);
    let mut out = Cursor::new(Vec::new());
    dyn_img.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(feature = "lossy-webp")]
fn encode_webp_bytes(img: &DynamicImage, quality: f32) -> Result<Vec<u8>> {
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let encoder = webp::Encoder::from_rgba(&rgba, w, h);
    let mem = encoder.encode(quality.clamp(10.0, 95.0));
    Ok(mem.to_vec())
}

#[cfg(not(feature = "lossy-webp"))]
fn encode_webp_bytes(img: &DynamicImage, _quality: f32) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::WebP)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_webp_thumbnail_preserving_aspect_ratio() {
        let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(640, 320);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([(x % 255) as u8, (y % 255) as u8, ((x + y) % 255) as u8, 255]);
        }
        let png = encode_png_from_rgba(640, 320, img.as_raw()).expect("encode png");
        let thumb = generate_webp_thumbnail(&png, 320, 78.0).expect("thumb");

        assert_eq!((thumb.orig_width, thumb.orig_height), (640, 320));
        assert_eq!((thumb.thumb_width, thumb.thumb_height), (320, 160));
        assert!(thumb.webp_bytes.len() > 12);
        assert_eq!(&thumb.webp_bytes[0..4], b"RIFF");
        assert_eq!(&thumb.webp_bytes[8..12], b"WEBP");

        let (dw, dh, pixels) = decode_rgba(&thumb.webp_bytes).expect("decode webp");
        assert_eq!((dw, dh), (320, 160));
        assert_eq!(pixels.len(), (320 * 160 * 4) as usize);
    }
}
