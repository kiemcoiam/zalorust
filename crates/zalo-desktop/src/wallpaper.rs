//! Lightweight custom wallpaper processor & GPU renderer for Dashboard and Chat.
//!
//! Design goals:
//! - **Tiny disk footprint**: Any chosen photo (even 10-20 MB 4K PNG/JPG) is resized to max
//!   `1280px` on the longest edge and compressed into lossy WebP (`~40-120 KB`) stored locally
//!   as `{data_dir}/wallpaper.webp`.
//! - **Tiny RAM / VRAM & 0% idle CPU**: Soft blur (`image::imageops::fast_blur`) is baked ONCE
//!   on the background worker thread into a downscaled buffer (`640-840px` when blurred, ~1.5 MB
//!   GPU texture) plus a tiny `160px` ambient backdrop (`~60 KB`) used by `Contain` mode so
//!   portrait photos are shown 100% uncropped with seamless color-matched blurred sides.
//! - **Theme-harmonized & readable**: A translucent veil tinted by `palette.chat_bg` blends the
//!   backdrop into any Light/Dark/Sepia/Matcha theme, and Dashboard cards adopt a frosted-glass
//!   fill (`frosted_surface`) so the wallpaper shines softly through the whole Dashboard.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, TextureHandle, Vec2};
use image::imageops::{fast_blur, FilterType};
use image::GenericImageView;

use crate::config::WallpaperFit;
use crate::theme::Palette;

pub const WALLPAPER_FILENAME: &str = "wallpaper.webp";
pub const WALLPAPER_MAX_EDGE: u32 = 1280;
pub const WALLPAPER_WEBP_QUALITY: f32 = 78.0;
const AMBIENT_MAX_EDGE: u32 = 160;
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
    pub ambient_width: u32,
    pub ambient_height: u32,
    pub ambient_rgba: Vec<u8>,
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

/// Decode `{data_dir}/{filename}` and bake both the main wallpaper texture (with optional
/// soft blur) and a tiny `160px` dreamy ambient backdrop (`~60 KB` VRAM) for `Contain` mode.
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

    // Tiny heavily-blurred ambient backdrop for `Contain` mode (<0.5 ms, ~60 KB VRAM)
    let amb_small = if saved_width > AMBIENT_MAX_EDGE || saved_height > AMBIENT_MAX_EDGE {
        img.resize(AMBIENT_MAX_EDGE, AMBIENT_MAX_EDGE, FilterType::Triangle)
    } else {
        img.clone()
    };
    let amb_rgba = fast_blur(&amb_small.to_rgba8(), 10.0);
    let (ambient_width, ambient_height) = amb_rgba.dimensions();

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
        ambient_width,
        ambient_height,
        ambient_rgba: amb_rgba.into_raw(),
        disk_bytes,
        saved_width,
        saved_height,
    })
}

/// Compute aspect-fill (`object-fit: cover`) UV coordinates in `[0, 1]` with configurable
/// focus position (`0.0` = top/left edge, `0.5` = center, `1.0` = bottom/right edge).
pub fn cover_uv(panel_size: Vec2, tex_size: Vec2, align: f32) -> Rect {
    if panel_size.x <= 1.0 || panel_size.y <= 1.0 || tex_size.x <= 1.0 || tex_size.y <= 1.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let a = align.clamp(0.0, 1.0);
    let panel_aspect = panel_size.x / panel_size.y;
    let tex_aspect = tex_size.x / tex_size.y;

    if tex_aspect > panel_aspect {
        // Texture is wider than panel -> pan horizontally along the cropped width.
        let visible_w = (panel_aspect / tex_aspect).clamp(0.01, 1.0);
        let start_x = (1.0 - visible_w) * a;
        Rect::from_min_max(Pos2::new(start_x, 0.0), Pos2::new(start_x + visible_w, 1.0))
    } else {
        // Texture is taller than panel -> pan vertically (0.0 = keep faces at top, 0.5 = center).
        let visible_h = (tex_aspect / panel_aspect).clamp(0.01, 1.0);
        let start_y = (1.0 - visible_h) * a;
        Rect::from_min_max(Pos2::new(0.0, start_y), Pos2::new(1.0, start_y + visible_h))
    }
}

/// Compute aspect-fit (`object-fit: contain`) destination rect inside `panel` so 100% of
/// the photo is visible without cropping, aligned along the spare axis by `align` (`0.0..=1.0`).
pub fn contain_rect(panel: Rect, tex_size: Vec2, align: f32) -> Rect {
    let panel_size = panel.size();
    if panel_size.x <= 1.0 || panel_size.y <= 1.0 || tex_size.x <= 1.0 || tex_size.y <= 1.0 {
        return panel;
    }
    let a = align.clamp(0.0, 1.0);
    let scale = (panel_size.x / tex_size.x).min(panel_size.y / tex_size.y);
    let draw_w = (tex_size.x * scale).min(panel_size.x);
    let draw_h = (tex_size.y * scale).min(panel_size.y);
    let x = panel.min.x + (panel_size.x - draw_w) * a;
    let y = panel.min.y + (panel_size.y - draw_h) * a;
    Rect::from_min_size(Pos2::new(x, y), Vec2::new(draw_w, draw_h))
}

/// Paint the custom wallpaper in either `Contain` (full uncropped photo over seamless
/// blurred ambient fill) or `Cover` (edge-to-edge with focus alignment), followed by a
/// harmonious theme-colored veil so text and bubbles remain effortlessly readable.
#[allow(clippy::too_many_arguments)]
pub fn paint_wallpaper(
    painter: &Painter,
    rect: Rect,
    tex: &TextureHandle,
    ambient_tex: Option<&TextureHandle>,
    palette: &Palette,
    fit: WallpaperFit,
    position: f32,
    opacity: f32,
) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }

    match fit {
        WallpaperFit::Cover => {
            let uv = cover_uv(rect.size(), tex.size_vec2(), position);
            painter.image(tex.id(), rect, uv, Color32::WHITE);
        }
        WallpaperFit::Contain => {
            // 1. Dreamy color-matched ambient fill across the whole panel (eliminates harsh side bars)
            if let Some(amb) = ambient_tex {
                let amb_uv = cover_uv(rect.size(), amb.size_vec2(), 0.5);
                painter.image(amb.id(), rect, amb_uv, Color32::WHITE);
                painter.rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(
                        palette.chat_bg.r(),
                        palette.chat_bg.g(),
                        palette.chat_bg.b(),
                        88,
                    ),
                );
            }
            // 2. Full uncropped photo centered/aligned cleanly inside the panel
            let dst = contain_rect(rect, tex.size_vec2(), position);
            painter.image(
                tex.id(),
                dst,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }

    // 3. Harmonious theme-matched translucent veil
    let clamped_opacity = opacity.clamp(0.10, 0.90);
    let veil_alpha = ((1.0 - clamped_opacity) * 255.0).round().clamp(24.0, 235.0) as u8;
    let veil = Color32::from_rgba_unmultiplied(
        palette.chat_bg.r(),
        palette.chat_bg.g(),
        palette.chat_bg.b(),
        veil_alpha,
    );
    painter.rect_filled(rect, CornerRadius::ZERO, veil);
}

/// Frosted-glass surface fill for Dashboard cards when a wallpaper is active.
/// `alpha_frac` in `0.25..=0.95` lets the user tune how clearly the wallpaper shines through cards.
pub fn frosted_surface(base: Color32, wallpaper_active: bool, alpha_frac: f32) -> Color32 {
    if wallpaper_active {
        let a = (alpha_frac.clamp(0.25, 0.95) * 255.0).round() as u8;
        Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a)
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
    fn cover_uv_and_contain_rect_respect_alignment() {
        // 16:9 texture inside 1:1 panel -> centered horizontal crop
        let uv_wide = cover_uv(Vec2::new(500.0, 500.0), Vec2::new(1600.0, 900.0), 0.5);
        assert!((uv_wide.min.y - 0.0).abs() < 1e-5);
        assert!((uv_wide.max.y - 1.0).abs() < 1e-5);
        assert!((uv_wide.width() - (9.0 / 16.0)).abs() < 1e-4);
        assert!((uv_wide.center().x - 0.5).abs() < 1e-5);

        // Portrait 1:2 texture inside 2:1 panel -> align=0.0 keeps top edge (faces!)
        let uv_top = cover_uv(Vec2::new(800.0, 400.0), Vec2::new(400.0, 800.0), 0.0);
        assert!((uv_top.min.y - 0.0).abs() < 1e-5);
        assert!((uv_top.max.y - 0.25).abs() < 1e-4);

        // Contain portrait 400x800 inside 1000x400 panel -> height=400, width=200, centered at x=400..600
        let panel = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 400.0));
        let dst_mid = contain_rect(panel, Vec2::new(400.0, 800.0), 0.5);
        assert!((dst_mid.width() - 200.0).abs() < 1e-3);
        assert!((dst_mid.height() - 400.0).abs() < 1e-3);
        assert!((dst_mid.min.x - 400.0).abs() < 1e-3);

        // Align left -> x=0..200
        let dst_left = contain_rect(panel, Vec2::new(400.0, 800.0), 0.0);
        assert!((dst_left.min.x - 0.0).abs() < 1e-3);
    }

    #[test]
    fn import_compresses_and_bakes_main_and_ambient_textures() {
        let dir = std::env::temp_dir().join(format!("zalorust_wp_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // Create a synthetic 1080x1920 portrait gradient PNG
        let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(1080, 1920);
        for (x, y, px) in img.enumerate_pixels_mut() {
            *px = Rgba([
                ((x * 255) / 1080) as u8,
                ((y * 255) / 1920) as u8,
                160,
                255,
            ]);
        }
        let src_png = zalo_store::encode_png_from_rgba(1080, 1920, img.as_raw()).expect("png");
        let src_path = dir.join("portrait.png");
        fs::write(&src_path, &src_png).expect("write src");

        let imported = import_and_compress_wallpaper(&src_path, &dir).expect("import");
        assert_eq!(imported.filename, WALLPAPER_FILENAME);
        assert_eq!((imported.orig_width, imported.orig_height), (1080, 1920));
        assert_eq!((imported.saved_width, imported.saved_height), (720, 1280));
        assert!(imported.compressed_bytes > 100);

        let baked_blur = load_and_bake_wallpaper(&dir, &imported.filename, 3.0).expect("bake blur");
        assert_eq!((baked_blur.saved_width, baked_blur.saved_height), (720, 1280));
        assert!(baked_blur.width <= 840 && baked_blur.height <= 840);
        assert!(baked_blur.ambient_width <= AMBIENT_MAX_EDGE && baked_blur.ambient_height <= AMBIENT_MAX_EDGE);
        assert_eq!(
            baked_blur.ambient_rgba.len(),
            (baked_blur.ambient_width * baked_blur.ambient_height * 4) as usize
        );

        let baked_sharp = load_and_bake_wallpaper(&dir, &imported.filename, 0.0).expect("bake sharp");
        assert_eq!((baked_sharp.width, baked_sharp.height), (720, 1280));

        assert!(sanitize_filename("../evil.webp").is_none());
        assert!(sanitize_filename("a/b.webp").is_none());

        remove_wallpaper_file(&dir, &imported.filename);
        assert!(!dir.join(WALLPAPER_FILENAME).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
