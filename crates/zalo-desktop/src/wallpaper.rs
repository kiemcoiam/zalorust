//! Lightweight custom wallpaper processor & GPU renderer for Dashboard and Chat.
//!
//! Design goals:
//! - **Tiny disk footprint**: Any chosen photo (even 10-20 MB 4K PNG/JPG) is resized to max
//!   `1280px` on the longest edge and compressed into lossy WebP (`~40-120 KB`) stored locally
//!   as `{data_dir}/wallpaper.webp`.
//! - **Tiny RAM / VRAM & 0% idle CPU**: Soft blur (`image::imageops::fast_blur`) is baked ONCE
//!   on the background worker thread into a downscaled buffer (`640-840px` when blurred, ~1.5 MB
//!   GPU texture) with bilinear filtering. Each UI frame draws just 1 aspect-fill ("cover") quad
//!   plus 1 theme-tinted translucent veil so text and bubbles always stay crisp and eye-friendly.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, TextureHandle, Vec2};
use image::imageops::{fast_blur, FilterType};
use image::GenericImageView;

use crate::theme::Palette;

pub const WALLPAPER_FILENAME: &str = "wallpaper.webp";
pub const WALLPAPER_MAX_EDGE: u32 = 1280;
pub const WALLPAPER_WEBP_QUALITY: f32 = 78.0;
const MAX_SOURCE_BYTES: u64 = 35 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct WallpaperImportResult {
    pub filename: String,
    pub orig_bytes: u64,
    pub compressed_bytes: u64,
    pub orig_width: u32,
    pub orig_height: u32,
    pub saved_width: u32,
    pub saved_height: u32,
}

#[derive(Debug, Clone)]
pub struct DecodedWallpaper {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub disk_bytes: u64,
    pub saved_width: u32,
    pub saved_height: u32,
}

/// Ensure a stored wallpaper filename cannot escape `{data_dir}`.
pub fn sanitize_filename(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return None;
    }
    Some(trimmed)
}

/// Read an arbitrary user image, resize to max `1280px`, compress to lossy WebP,
/// and persist atomically to `{data_dir}/wallpaper.webp`.
pub fn import_and_compress_wallpaper(
    source_path: &Path,
    data_dir: &Path,
) -> Result<WallpaperImportResult> {
    let meta = fs::metadata(source_path)
        .map_err(|e| anyhow!("Không mở được ảnh nền '{}': {e}", source_path.display()))?;
    if !meta.is_file() {
        bail!("Đường dẫn đã chọn không phải là tệp ảnh hợp lệ.");
    }
    if meta.len() == 0 {
        bail!("Tệp ảnh rỗng.");
    }
    if meta.len() > MAX_SOURCE_BYTES {
        bail!(
            "Ảnh gốc quá lớn ({:.1} MB). Vui lòng chọn ảnh nhỏ hơn 35 MB.",
            meta.len() as f64 / (1024.0 * 1024.0)
        );
    }

    let raw = fs::read(source_path)
        .map_err(|e| anyhow!("Không đọc được dữ liệu ảnh '{}': {e}", source_path.display()))?;
    let thumb = zalo_store::generate_webp_thumbnail(&raw, WALLPAPER_MAX_EDGE, WALLPAPER_WEBP_QUALITY)
        .map_err(|e| anyhow!("Không xử lý/nén được ảnh nền (hỗ trợ JPG, PNG, WebP, GIF): {e}"))?;

    fs::create_dir_all(data_dir)?;
    let final_path = data_dir.join(WALLPAPER_FILENAME);
    let tmp_path = data_dir.join("wallpaper.webp.tmp");
    fs::write(&tmp_path, &thumb.webp_bytes)?;
    fs::rename(&tmp_path, &final_path)?;

    Ok(WallpaperImportResult {
        filename: WALLPAPER_FILENAME.to_string(),
        orig_bytes: meta.len(),
        compressed_bytes: thumb.webp_bytes.len() as u64,
        orig_width: thumb.orig_width,
        orig_height: thumb.orig_height,
        saved_width: thumb.thumb_width,
        saved_height: thumb.thumb_height,
    })
}

/// Remove the cached compressed wallpaper file inside `{data_dir}`.
pub fn remove_wallpaper_file(data_dir: &Path, filename: &str) {
    if let Some(safe) = sanitize_filename(filename) {
        let _ = fs::remove_file(data_dir.join(safe));
    }
}

/// Decode `{data_dir}/{filename}` and bake the requested Gaussian-like soft blur once
/// into an RGBA8 buffer optimized for minimal GPU VRAM.
pub fn load_and_bake_wallpaper(
    data_dir: &Path,
    filename: &str,
    blur_sigma: f32,
) -> Result<DecodedWallpaper> {
    let safe = sanitize_filename(filename)
        .ok_or_else(|| anyhow!("Tên tệp ảnh nền không hợp lệ."))?;
    let path = data_dir.join(safe);
    let bytes = fs::read(&path)
        .map_err(|e| anyhow!("Không đọc được ảnh nền đã lưu ({}): {e}", path.display()))?;
    let disk_bytes = bytes.len() as u64;

    let img = image::load_from_memory(&bytes)
        .map_err(|e| anyhow!("Không giải mã được ảnh nền WebP: {e}"))?;
    let (saved_width, saved_height) = img.dimensions();
    let blur = blur_sigma.clamp(0.0, 16.0);

    let rgba = if blur >= 0.4 {
        // Blurred wallpapers carry no sharp high-frequency edges: baking at 640-840px
        // slashes GPU VRAM by ~60% and finishes fast_blur in <5 ms while bilinear
        // GPU filtering keeps the rendered backdrop silky-smooth at any monitor size.
        let max_work = if blur >= 5.0 { 640 } else { 840 };
        let work_img = if saved_width > max_work || saved_height > max_work {
            img.resize(max_work, max_work, FilterType::Triangle)
        } else {
            img
        };
        let (ww, _wh) = work_img.dimensions();
        let scale_ratio = (ww as f32 / saved_width.max(1) as f32).clamp(0.25, 1.0);
        let effective_sigma = (blur * scale_ratio).max(0.5);
        let buf = work_img.to_rgba8();
        fast_blur(&buf, effective_sigma)
    } else {
        img.to_rgba8()
    };

    let (width, height) = rgba.dimensions();
    Ok(DecodedWallpaper {
        width,
        height,
        rgba: rgba.into_raw(),
        disk_bytes,
        saved_width,
        saved_height,
    })
}

/// Compute aspect-fill (`object-fit: cover`) UV coordinates in `[0, 1]` so the wallpaper
/// always fills `panel_size` cleanly without stretching or black bars.
pub fn cover_uv(panel_size: Vec2, tex_size: Vec2) -> Rect {
    if panel_size.x <= 1.0 || panel_size.y <= 1.0 || tex_size.x <= 1.0 || tex_size.y <= 1.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let panel_aspect = panel_size.x / panel_size.y;
    let tex_aspect = tex_size.x / tex_size.y;

    if tex_aspect > panel_aspect {
        // Texture is wider than panel -> crop left & right evenly.
        let visible_w = (panel_aspect / tex_aspect).clamp(0.01, 1.0);
        let pad_x = (1.0 - visible_w) * 0.5;
        Rect::from_min_max(Pos2::new(pad_x, 0.0), Pos2::new(1.0 - pad_x, 1.0))
    } else {
        // Texture is taller than panel -> crop top & bottom evenly.
        let visible_h = (tex_aspect / panel_aspect).clamp(0.01, 1.0);
        let pad_y = (1.0 - visible_h) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, pad_y), Pos2::new(1.0, 1.0 - pad_y))
    }
}

/// Paint the custom wallpaper with aspect-fill cropping + a harmonious theme-colored veil
/// so dark/light/sepia themes stay cohesive and text/bubbles remain effortlessly legible.
pub fn paint_wallpaper(
    painter: &Painter,
    rect: Rect,
    tex: &TextureHandle,
    palette: &Palette,
    opacity: f32,
) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    let uv = cover_uv(rect.size(), tex.size_vec2());
    painter.image(tex.id(), rect, uv, Color32::WHITE);

    let clamped_opacity = opacity.clamp(0.08, 0.80);
    let veil_alpha = ((1.0 - clamped_opacity) * 255.0).round().clamp(35.0, 240.0) as u8;
    let veil = Color32::from_rgba_unmultiplied(
        palette.chat_bg.r(),
        palette.chat_bg.g(),
        palette.chat_bg.b(),
        veil_alpha,
    );
    painter.rect_filled(rect, CornerRadius::ZERO, veil);
}

/// Gently translucent card fill when a wallpaper is active behind Dashboard cards,
/// preserving high text contrast while letting subtle ambient tones breathe through.
pub fn frosted_surface(base: Color32, wallpaper_active: bool) -> Color32 {
    if wallpaper_active {
        Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 232)
    } else {
        base
    }
}

pub fn format_compact_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes as f64 / 1024.0).round() as u64)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn cover_uv_crops_wider_and_taller_textures_symmetrically() {
        // 16:9 texture inside 1:1 panel -> crop horizontally
        let uv_wide = cover_uv(Vec2::new(500.0, 500.0), Vec2::new(1600.0, 900.0));
        assert!((uv_wide.min.y - 0.0).abs() < 1e-5);
        assert!((uv_wide.max.y - 1.0).abs() < 1e-5);
        assert!((uv_wide.width() - (9.0 / 16.0)).abs() < 1e-4);
        assert!((uv_wide.center().x - 0.5).abs() < 1e-5);

        // 1:2 texture inside 2:1 panel -> crop vertically
        let uv_tall = cover_uv(Vec2::new(800.0, 400.0), Vec2::new(400.0, 800.0));
        assert!((uv_tall.min.x - 0.0).abs() < 1e-5);
        assert!((uv_tall.max.x - 1.0).abs() < 1e-5);
        assert!((uv_tall.height() - 0.25).abs() < 1e-4);
        assert!((uv_tall.center().y - 0.5).abs() < 1e-5);
    }

    #[test]
    fn import_compresses_and_bakes_blurred_wallpaper() {
        let dir = std::env::temp_dir().join(format!("zalorust_wp_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // Create a synthetic 1920x1080 gradient PNG
        let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(1920, 1080);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([
                ((x * 255) / 1920) as u8,
                ((y * 255) / 1080) as u8,
                160,
                255,
            ]);
        }
        let src_png = zalo_store::encode_png_from_rgba(1920, 1080, img.as_raw()).expect("png");
        let src_path = dir.join("source.png");
        fs::write(&src_path, &src_png).expect("write src");

        let imported = import_and_compress_wallpaper(&src_path, &dir).expect("import");
        assert_eq!(imported.filename, WALLPAPER_FILENAME);
        assert_eq!((imported.orig_width, imported.orig_height), (1920, 1080));
        assert_eq!((imported.saved_width, imported.saved_height), (1280, 720));
        assert!(imported.compressed_bytes > 100);

        // Baked with soft blur -> downscaled working texture (max 840px)
        let baked_blur = load_and_bake_wallpaper(&dir, &imported.filename, 4.0).expect("bake blur");
        assert_eq!((baked_blur.saved_width, baked_blur.saved_height), (1280, 720));
        assert!(baked_blur.width <= 840 && baked_blur.height <= 840);
        assert_eq!(
            baked_blur.rgba.len(),
            (baked_blur.width * baked_blur.height * 4) as usize
        );

        // Baked sharp -> full cached 1280x720
        let baked_sharp = load_and_bake_wallpaper(&dir, &imported.filename, 0.0).expect("bake sharp");
        assert_eq!((baked_sharp.width, baked_sharp.height), (1280, 720));

        // Path traversal rejected
        assert!(sanitize_filename("../evil.webp").is_none());
        assert!(sanitize_filename("a/b.webp").is_none());

        remove_wallpaper_file(&dir, &imported.filename);
        assert!(!dir.join(WALLPAPER_FILENAME).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
