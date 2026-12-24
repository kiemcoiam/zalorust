//! Lightweight System Tray icon with unread badge overlay, tooltip, and Win32 HWND show/hide.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

pub struct TrayController {
    tray: TrayIcon,
    hwnd: isize,
    visible: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
    last_unread: AtomicI64,
    ctx: egui::Context,
}

impl TrayController {
    pub fn try_init(cc: &eframe::CreationContext<'_>, ctx: egui::Context) -> Option<Self> {
        let hwnd = extract_hwnd(cc);
        let menu = Menu::new();
        let show_item = MenuItem::new("Mở ZaloBT", true, None);
        let hide_item = MenuItem::new("Ẩn xuống khay hệ thống", true, None);
        let quit_item = MenuItem::new("Thoát hoàn toàn", true, None);

        let _ = menu.append(&show_item);
        let _ = menu.append(&hide_item);
        let _ = menu.append(&quit_item);

        let icon = build_tray_icon(false)?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("ZaloBT")
            .with_icon(icon)
            .build()
            .ok()?;

        let visible = Arc::new(AtomicBool::new(true));
        let quit_requested = Arc::new(AtomicBool::new(false));

        let show_id = show_item.id().clone();
        let hide_id = hide_item.id().clone();
        let quit_id = quit_item.id().clone();
        let vis_clone = Arc::clone(&visible);
        let quit_clone = Arc::clone(&quit_requested);
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let tray_rx = TrayIconEvent::receiver();
            let menu_rx = MenuEvent::receiver();
            loop {
                if quit_clone.load(Ordering::Relaxed) {
                    break;
                }
                while let Ok(ev) = tray_rx.try_recv() {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        if vis_clone.load(Ordering::Relaxed) {
                            set_window_visible(hwnd, false, &vis_clone, &ctx_clone);
                        } else {
                            set_window_visible(hwnd, true, &vis_clone, &ctx_clone);
                        }
                    }
                }
                while let Ok(ev) = menu_rx.try_recv() {
                    if ev.id == show_id {
                        set_window_visible(hwnd, true, &vis_clone, &ctx_clone);
                    } else if ev.id == hide_id {
                        set_window_visible(hwnd, false, &vis_clone, &ctx_clone);
                    } else if ev.id == quit_id {
                        quit_clone.store(true, Ordering::SeqCst);
                        set_window_visible(hwnd, true, &vis_clone, &ctx_clone);
                        ctx_clone.send_viewport_cmd(egui::ViewportCommand::Close);
                        ctx_clone.request_repaint();
                        return;
                    }
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        });

        Some(Self {
            tray,
            hwnd,
            visible,
            quit_requested,
            last_unread: AtomicI64::new(-1),
            ctx,
        })
    }

    pub fn hide_window(&self) {
        set_window_visible(self.hwnd, false, &self.visible, &self.ctx);
    }

    pub fn is_window_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    pub fn is_quit_requested(&self) -> bool {
        self.quit_requested.load(Ordering::Relaxed)
    }

    /// Update system tray tooltip and red unread dot badge only when count changes.
    pub fn update_unread(&self, total_unread: i64) {
        let prev = self.last_unread.swap(total_unread, Ordering::Relaxed);
        if prev == total_unread {
            return;
        }
        let tooltip = if total_unread > 0 {
            format!("ZaloBT — {total_unread} tin chưa đọc")
        } else {
            "ZaloBT — Trực tuyến".into()
        };
        let _ = self.tray.set_tooltip(Some(tooltip));
        if let Some(icon) = build_tray_icon(total_unread > 0) {
            let _ = self.tray.set_icon(Some(icon));
        }
    }
}

#[cfg(target_os = "windows")]
fn extract_hwnd(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = cc.window_handle() {
        if let RawWindowHandle::Win32(win32) = handle.as_raw() {
            return win32.hwnd.get();
        }
    }
    0
}

#[cfg(not(target_os = "windows"))]
fn extract_hwnd(_cc: &eframe::CreationContext<'_>) -> isize {
    0
}

#[cfg(target_os = "windows")]
fn set_window_visible(hwnd: isize, show: bool, visible: &AtomicBool, ctx: &egui::Context) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW,
    };
    visible.store(show, Ordering::SeqCst);
    if hwnd != 0 {
        // SAFETY: Valid Win32 HWND obtained from eframe window creation context.
        unsafe {
            let h = hwnd as *mut std::ffi::c_void;
            if show {
                ShowWindow(h, SW_SHOW);
                ShowWindow(h, SW_RESTORE);
                SetForegroundWindow(h);
            } else {
                ShowWindow(h, SW_HIDE);
            }
        }
    } else {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(show));
    }
    if show {
        ctx.request_repaint();
    }
}

#[cfg(not(target_os = "windows"))]
fn set_window_visible(_hwnd: isize, show: bool, visible: &AtomicBool, ctx: &egui::Context) {
    visible.store(show, Ordering::SeqCst);
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(show));
    if show {
        ctx.request_repaint();
    }
}

/// Render the crisp 32x32 ZaloBT tray icon from assets/zalorust.ico with optional red unread dot.
fn build_tray_icon(has_unread: bool) -> Option<Icon> {
    const ICO_BYTES: &[u8] = include_bytes!("../../../assets/zalorust.ico");
    let (w, h, mut rgba) = crate::decode_ico_png_entry(ICO_BYTES, 32)?;

    // Bright red notification badge in top-right corner when unread > 0
    if has_unread && w >= 16 && h >= 16 {
        let cx = (w as f32) * 0.77;
        let cy = (h as f32) * 0.23;
        let outer_r = (w as f32) * 0.20;
        let inner_r = (w as f32) * 0.16;
        for y in 0..h {
            for x in 0..w {
                let bdx = (x as f32) - cx;
                let bdy = (y as f32) - cy;
                let dist2 = bdx * bdx + bdy * bdy;
                let idx = ((y * w + x) * 4) as usize;
                if dist2 <= outer_r * outer_r {
                    rgba[idx] = 255;
                    rgba[idx + 1] = 255;
                    rgba[idx + 2] = 255;
                    rgba[idx + 3] = 255;
                }
                if dist2 <= inner_r * inner_r {
                    rgba[idx] = 235;
                    rgba[idx + 1] = 52;
                    rgba[idx + 2] = 52;
                    rgba[idx + 3] = 255;
                }
            }
        }
    }

    Icon::from_rgba(rgba, w, h).ok()
}
