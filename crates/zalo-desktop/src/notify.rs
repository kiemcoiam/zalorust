//! Native Windows Toast Notifications with burst anti-spam cooldown & privacy toggle.

use std::sync::Mutex;
use std::time::{Duration, Instant};

const TOAST_COOLDOWN: Duration = Duration::from_millis(1500);

pub struct DesktopNotifier {
    last_sent: Mutex<Option<Instant>>,
}

impl Default for DesktopNotifier {
    fn default() -> Self {
        Self {
            last_sent: Mutex::new(None),
        }
    }
}

impl DesktopNotifier {
    pub fn notify_incoming_message(
        &self,
        title: &str,
        body: &str,
        enabled: bool,
        hide_preview: bool,
    ) {
        if !enabled {
            return;
        }
        if let Ok(mut guard) = self.last_sent.lock() {
            let now = Instant::now();
            if guard.is_some_and(|prev| now.saturating_duration_since(prev) < TOAST_COOLDOWN) {
                return;
            }
            *guard = Some(now);
        }

        let effective_body = if hide_preview {
            "Bạn có tin nhắn Zalo mới".to_string()
        } else {
            truncate_chars(body, 110)
        };
        let effective_title = truncate_chars(title, 60);

        send_os_toast(&effective_title, &effective_body);
    }
}

#[cfg(target_os = "windows")]
fn send_os_toast(title: &str, body: &str) {
    use tauri_winrt_notification::{Duration as ToastDur, Sound, Toast};
    let _ = Toast::new(Toast::POWERSHELL_APP_ID)
        .title(&format!("ZaloRust — {title}"))
        .text1(body)
        .sound(Some(Sound::Default))
        .duration(ToastDur::Short)
        .show();
}

#[cfg(not(target_os = "windows"))]
fn send_os_toast(_title: &str, _body: &str) {}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}
